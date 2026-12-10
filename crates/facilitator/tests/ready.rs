//! Readiness aggregation and startup rules.

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use facilitator_core::ready::{Check, NetworkProbe, NetworkStatus, SignerStatus};
    use facilitator_core::ready::{
        Readiness, ReadyStatus, Snapshot, StartupError, startup_check, status,
    };
    use r402::core::ledger::MemoryLedger;
    use r402::core::settlement::{
        Broadcast, Completion, Lease, LedgerError, Reservation, SettledOutcome, SettlementKey,
        SettlementLedger,
    };
    use r402::facilitator::{Facilitator, FacilitatorBuilder};
    use r402::http::runtime::{SystemClock, TokioRuntime};
    use r402_testkit::fake::{ChainScript, FakeMechanism};

    struct FakeProbe {
        network: r402::core::network::Network,
        status: NetworkStatus,
    }

    impl NetworkProbe for FakeProbe {
        fn network(&self) -> &r402::core::network::Network {
            &self.network
        }

        fn probe(&self) -> r402::core::BoxFuture<'_, NetworkStatus> {
            Box::pin(async move { self.status.clone() })
        }
    }

    fn probe(
        reference: &str,
        chain: Check,
        balance: Option<u128>,
        minimum: u128,
    ) -> Arc<dyn NetworkProbe> {
        Arc::new(FakeProbe {
            network: reference.parse().unwrap(),
            status: NetworkStatus {
                endpoints: vec![chain],
                signers: vec![SignerStatus {
                    address: "signer".to_owned(),
                    balance,
                    minimum,
                }],
            },
        })
    }

    fn memory_ledger() -> Arc<dyn SettlementLedger> {
        Arc::new(MemoryLedger::new(10, Arc::new(SystemClock)))
    }

    fn engine() -> Facilitator {
        let clock: Arc<dyn r402::core::time::Clock> = Arc::new(SystemClock);
        FacilitatorBuilder::new(
            r402::facilitator::Runtime {
                clock,
                sleeper: Arc::new(TokioRuntime),
                spawn: Arc::new(TokioRuntime),
            },
            memory_ledger(),
        )
        .register(
            ["eip155:1".parse().unwrap()],
            Arc::new(FakeMechanism::scripted(&[ChainScript::confirmed()]).unwrap()),
        )
        .build()
        .unwrap()
    }

    fn ready_snapshot() -> Snapshot {
        Snapshot {
            ledger: true,
            networks: vec![facilitator_core::ready::NetworkSnapshot {
                id: "eip155:1".to_owned(),
                ready: true,
                chain: Check::Ok,
                endpoints: vec![Check::Ok],
                signers: vec![SignerStatus {
                    address: "signer".to_owned(),
                    balance: Some(10),
                    minimum: 1,
                }],
            }],
        }
    }

    struct FailingLedger;

    impl SettlementLedger for FailingLedger {
        fn reserve<'a>(
            &'a self,
            _key: &'a SettlementKey,
            _claimant: Option<&'a r402::core::settlement::ClaimantKey>,
            _ttl: Duration,
        ) -> r402::core::BoxFuture<'a, Result<Reservation, LedgerError>> {
            Box::pin(async { Err(LedgerError::Full) })
        }

        fn record_broadcast<'a>(
            &'a self,
            _lease: &'a Lease,
            _broadcast: &'a Broadcast,
        ) -> r402::core::BoxFuture<'a, Result<(), LedgerError>> {
            Box::pin(async { Err(LedgerError::Full) })
        }

        fn complete<'a>(
            &'a self,
            _lease: &'a Lease,
            _outcome: &'a SettledOutcome,
        ) -> r402::core::BoxFuture<'a, Result<Completion, LedgerError>> {
            Box::pin(async { Err(LedgerError::Full) })
        }

        fn release<'a>(
            &'a self,
            _lease: &'a Lease,
        ) -> r402::core::BoxFuture<'a, Result<(), LedgerError>> {
            Box::pin(async { Err(LedgerError::Full) })
        }

        fn stats(
            &self,
        ) -> r402::core::BoxFuture<'_, Result<r402::core::settlement::LedgerStats, LedgerError>>
        {
            Box::pin(async { Err(LedgerError::Full) })
        }
    }

    #[tokio::test]
    async fn start_publishes_the_startup_snapshot_before_refreshing() {
        let readiness = Arc::new(Readiness::new(
            memory_ledger(),
            vec![probe("eip155:1", Check::Mismatch, None, 1)],
            "test".to_owned(),
        ));
        let initial = ready_snapshot();
        let (receiver, refresher) = facilitator::ready::start(readiness, engine(), initial.clone());
        assert_eq!(receiver.borrow().as_ref(), &initial);
        refresher.abort();
    }

    #[tokio::test]
    async fn all_ready_networks_yield_http_200() {
        let readiness = Readiness::new(
            memory_ledger(),
            vec![probe("eip155:1", Check::Ok, Some(10), 1)],
            "test".to_owned(),
        );
        let snapshot = readiness.snapshot().await;
        let (code, body) = status(&snapshot, false, true);
        assert_eq!(code, ReadyStatus::Ok);
        assert_eq!(body.get("ready").unwrap(), &serde_json::json!(true));
    }

    #[tokio::test]
    async fn one_ready_network_keeps_overall_readiness_up() {
        let readiness = Readiness::new(
            memory_ledger(),
            vec![
                probe("eip155:1", Check::Mismatch, None, 1),
                probe("eip155:31337", Check::Ok, Some(10), 1),
            ],
            "test".to_owned(),
        );
        let snapshot = readiness.snapshot().await;
        let (code, body) = status(&snapshot, false, true);
        assert_eq!(code, ReadyStatus::Ok);
        assert!(!snapshot.networks.first().unwrap().ready);
        assert!(snapshot.networks.get(1).unwrap().ready);
        assert_eq!(body.get("ready").unwrap(), &serde_json::json!(true));
    }

    #[tokio::test]
    async fn all_networks_down_or_ledger_down_or_draining_yield_503() {
        let readiness = Readiness::new(
            memory_ledger(),
            vec![probe("eip155:1", Check::Unreachable, None, 1)],
            "test".to_owned(),
        );
        let snapshot = readiness.snapshot().await;
        assert_eq!(
            status(&snapshot, false, true).0,
            ReadyStatus::ServiceUnavailable
        );

        let failing = Readiness::new(
            Arc::new(FailingLedger),
            vec![probe("eip155:1", Check::Ok, Some(10), 1)],
            "test".to_owned(),
        );
        let failing_snapshot = failing.snapshot().await;
        assert!(!failing_snapshot.ledger);
        assert_eq!(
            status(&failing_snapshot, false, true).0,
            ReadyStatus::ServiceUnavailable
        );
        let ready = ready_snapshot();
        assert_eq!(status(&ready, false, true).0, ReadyStatus::Ok);
        assert_eq!(
            status(&ready, true, true).0,
            ReadyStatus::ServiceUnavailable
        );
        assert_eq!(
            status(&ready, false, false).0,
            ReadyStatus::ServiceUnavailable
        );
    }

    #[tokio::test]
    async fn low_balance_makes_network_unready_but_not_startup_fatal() {
        let readiness = Readiness::new(
            memory_ledger(),
            vec![probe("eip155:1", Check::Ok, Some(0), 1)],
            "test".to_owned(),
        );
        let snapshot = readiness.snapshot().await;
        assert!(!snapshot.networks.first().unwrap().ready);
        assert_eq!(startup_check(&snapshot), Ok(()));
    }

    #[test]
    fn readiness_json_preserves_balances_above_u64_max() {
        let mut snapshot = ready_snapshot();
        let signer = snapshot
            .networks
            .get_mut(0)
            .and_then(|network| network.signers.get_mut(0))
            .expect("ready fixture has one signer");
        signer.balance = Some(u128::MAX);
        signer.minimum = u128::MAX;
        let (_, body) = status(&snapshot, false, true);
        let expected = u128::MAX.to_string();
        assert_eq!(
            body.pointer("/networks/0/signers/0/balance"),
            Some(&serde_json::Value::String(expected.clone()))
        );
        assert_eq!(
            body.pointer("/networks/0/signers/0/minimum"),
            Some(&serde_json::Value::String(expected))
        );
    }

    #[test]
    fn startup_is_fatal_on_mismatch_and_unavailable_chain_identity() {
        let mismatch = Snapshot {
            ledger: true,
            networks: vec![facilitator_core::ready::NetworkSnapshot {
                id: "eip155:1".to_owned(),
                ready: false,
                chain: Check::Mismatch,
                endpoints: vec![Check::Mismatch],
                signers: Vec::new(),
            }],
        };
        assert!(matches!(
            startup_check(&mismatch),
            Err(StartupError::ChainIdentity { .. })
        ));
        for chain in [Check::Unreachable, Check::Timeout] {
            let snapshot = Snapshot {
                ledger: true,
                networks: vec![facilitator_core::ready::NetworkSnapshot {
                    id: "eip155:1".to_owned(),
                    ready: false,
                    chain,
                    endpoints: vec![chain],
                    signers: Vec::new(),
                }],
            };
            assert!(matches!(
                startup_check(&snapshot),
                Err(StartupError::RpcUnavailable { .. })
            ));
        }
    }
}
