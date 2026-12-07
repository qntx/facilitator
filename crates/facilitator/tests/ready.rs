//! Readiness aggregation and startup rules.

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Duration;

    use facilitator::probe::{Check, NetworkProbe, NetworkStatus, SignerStatus};
    use facilitator::ready::{
        Readiness, ReadyStatus, Snapshot, StartupError, startup_check, status,
    };
    use r402::core::ledger::MemoryLedger;
    use r402::core::settlement::{
        Broadcast, Completion, Lease, LedgerError, Reservation, SettledOutcome, SettlementKey,
        SettlementLedger,
    };
    use r402::http::runtime::SystemClock;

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
                chain,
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

    fn ready_snapshot() -> Snapshot {
        Snapshot {
            ledger: true,
            networks: vec![facilitator::ready::NetworkSnapshot {
                id: "eip155:1".to_owned(),
                ready: true,
                chain: Check::Ok,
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
    }

    #[tokio::test]
    async fn all_ready_networks_yield_http_200() {
        let readiness = Readiness::new(
            memory_ledger(),
            vec![probe("eip155:1", Check::Ok, Some(10), 1)],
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
        );
        let snapshot = readiness.snapshot().await;
        assert_eq!(
            status(&snapshot, false, true).0,
            ReadyStatus::ServiceUnavailable
        );

        let failing = Readiness::new(
            Arc::new(FailingLedger),
            vec![probe("eip155:1", Check::Ok, Some(10), 1)],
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
        );
        let snapshot = readiness.snapshot().await;
        assert!(!snapshot.networks.first().unwrap().ready);
        assert_eq!(startup_check(&snapshot), Ok(()));
    }

    #[test]
    fn startup_is_fatal_on_mismatch_and_unavailable_chain_identity() {
        let mismatch = Snapshot {
            ledger: true,
            networks: vec![facilitator::ready::NetworkSnapshot {
                id: "eip155:1".to_owned(),
                ready: false,
                chain: Check::Mismatch,
                signers: Vec::new(),
            }],
        };
        assert!(matches!(
            startup_check(&mismatch),
            Err(StartupError::ChainIdentity { .. })
        ));
        for chain in [Check::Unreachable, Check::Timeout, Check::Malformed] {
            let snapshot = Snapshot {
                ledger: true,
                networks: vec![facilitator::ready::NetworkSnapshot {
                    id: "eip155:1".to_owned(),
                    ready: false,
                    chain,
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
