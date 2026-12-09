//! Prometheus metric naming and closed-label tests.

#[cfg(test)]
mod tests {
    #![allow(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::missing_assert_message,
        clippy::too_many_lines,
        clippy::assert_is_empty,
        reason = "tests use concise panic-driven assertions and fixtures"
    )]
    use std::collections::BTreeMap;
    use std::sync::Arc;
    use std::time::Duration;

    use facilitator_core::metrics::{
        self as fm, ATA_SPONSORSHIPS_TOTAL, FAULTS_TOTAL, IN_FLIGHT, LEDGER_ERRORS_TOTAL,
        LEDGER_OLDEST_PENDING_SECONDS, LEDGER_RECORDS, LedgerErrorSource, MetricsObserver,
        OPERATION_DURATION_SECONDS, PROBE_FAILURES_TOTAL, ProbeKind, READY, REFUSALS_TOTAL,
        REQUESTS_TOTAL, RefusalReason, SIGNER_NATIVE_BALANCE, SponsorMetrics, fault_kind_label,
        operation_label, outcome_label,
    };
    use metrics_exporter_prometheus::{Matcher, PrometheusBuilder};
    use r402::core::error::FaultKind;
    use r402::core::network::NetworkPattern;
    use r402::core::settlement::LedgerStats;
    use r402::facilitator::{FacilitatorBuilder, Finished, Observer as _, Operation, Outcome};
    use r402::svm::sponsor::{SponsorObserver as _, Sponsorship};
    use r402_testkit::fake::{ChainScript, FakeMechanism, ObserveStep, request as fake_request};
    use tower::ServiceExt as _;

    #[test]
    fn renders_the_complete_series_set_with_closed_labels() {
        let recorder = PrometheusBuilder::new()
            .set_buckets_for_metric(
                Matcher::Full(OPERATION_DURATION_SECONDS.to_owned()),
                &[0.1, 1.0],
            )
            .unwrap()
            .build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            fm::describe();
            let network: NetworkPattern = "eip155:31337".parse().unwrap();
            let scheme = "exact".parse().unwrap();
            let observer = MetricsObserver;
            for outcome in [
                Outcome::Accepted,
                Outcome::Rejected,
                Outcome::Pending,
                Outcome::Malformed,
                Outcome::Unavailable,
                Outcome::Denied,
                Outcome::Abandoned,
                Outcome::Fault(FaultKind::Network),
            ] {
                observer.finished(&Finished {
                    operation: Operation::Settle,
                    scheme: Some(&scheme),
                    network: Some(&network),
                    outcome,
                    duration: Duration::from_millis(20),
                });
            }
            observer.finished(&Finished {
                operation: Operation::Verify,
                scheme: None,
                network: None,
                outcome: Outcome::Malformed,
                duration: Duration::ZERO,
            });
            for kind in [
                FaultKind::Network,
                FaultKind::Ledger,
                FaultKind::LedgerFull,
                FaultKind::Timeout,
                FaultKind::Task,
                FaultKind::Randomness,
                FaultKind::ChainIdentity,
            ] {
                observer.finished(&Finished {
                    operation: Operation::Settle,
                    scheme: Some(&scheme),
                    network: Some(&network),
                    outcome: Outcome::Fault(kind),
                    duration: Duration::from_millis(1),
                });
                assert!(!fault_kind_label(kind).is_empty());
            }
            assert_eq!(operation_label(Operation::Supported), "supported");
            assert_eq!(outcome_label(Outcome::Denied), "denied");
            for reason in [
                RefusalReason::Unauthorized,
                RefusalReason::ForbiddenNetwork,
                RefusalReason::RateLimitedKey,
                RefusalReason::RateLimitedIp,
                RefusalReason::ClientsFull,
            ] {
                fm::record_refusal(reason);
            }
            fm::record_ledger_error(LedgerErrorSource::Probe);
            fm::record_ledger_error(LedgerErrorSource::Sweep);
            fm::record_ledger_error(LedgerErrorSource::Stats);
            fm::record_probe_failure("eip155:31337", ProbeKind::ChainIdentity);
            fm::record_probe_failure("eip155:31337", ProbeKind::Balance);
            fm::set_signer_balance("eip155:31337", "0xabc", 42);
            fm::set_ready("ledger", true);
            fm::set_ready("engine", true);
            fm::set_ready("eip155:31337", false);
            fm::set_in_flight(Operation::Settle, 0);
            fm::set_ledger_stats(&LedgerStats {
                reserved: 1,
                pending: 2,
                settled: 3,
                oldest_pending: Some(Duration::from_secs(4)),
            });
            let svm = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp".parse().unwrap();
            SponsorMetrics.sponsorship(&svm, 2, Sponsorship::Granted);
            SponsorMetrics.sponsorship(&svm, 1, Sponsorship::Refused);
        });
        let rendered = handle.render();
        for series in [
            REQUESTS_TOTAL,
            OPERATION_DURATION_SECONDS,
            FAULTS_TOTAL,
            IN_FLIGHT,
            LEDGER_RECORDS,
            LEDGER_OLDEST_PENDING_SECONDS,
            LEDGER_ERRORS_TOTAL,
            PROBE_FAILURES_TOTAL,
            SIGNER_NATIVE_BALANCE,
            READY,
            REFUSALS_TOTAL,
            ATA_SPONSORSHIPS_TOTAL,
        ] {
            assert!(rendered.contains(series), "missing {series}\n{rendered}");
        }
        for fragment in [
            "operation=\"verify\"",
            "operation=\"settle\"",
            "network=\"none\"",
            "scheme=\"none\"",
            "outcome=\"accepted\"",
            "outcome=\"rejected\"",
            "outcome=\"pending\"",
            "outcome=\"malformed\"",
            "outcome=\"unavailable\"",
            "outcome=\"denied\"",
            "outcome=\"abandoned\"",
            "outcome=\"fault\"",
            "kind=\"network\"",
            "kind=\"chain_identity\"",
            "kind=\"randomness\"",
            "kind=\"task\"",
            "kind=\"timeout\"",
            "kind=\"ledger_full\"",
            "kind=\"ledger\"",
            "source=\"probe\"",
            "source=\"sweep\"",
            "source=\"stats\"",
            "probe=\"chain_identity\"",
            "probe=\"balance\"",
            "component=\"ledger\"",
            "component=\"engine\"",
            "component=\"eip155:31337\"",
            "reason=\"unauthorized\"",
            "reason=\"forbidden_network\"",
            "reason=\"rate_limited_key\"",
            "reason=\"rate_limited_ip\"",
            "reason=\"clients_full\"",
            "decision=\"granted\"",
            "decision=\"refused\"",
        ] {
            assert!(
                rendered.contains(fragment),
                "missing {fragment}\n{rendered}"
            );
        }
        assert!(!rendered.contains("payload_too_large"), "{rendered}");
        assert!(!rendered.contains("status=\"200\""), "{rendered}");
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn real_engine_settle_renders_observer_and_in_flight_series() {
        let handle = PrometheusBuilder::new()
            .set_buckets_for_metric(
                Matcher::Full(OPERATION_DURATION_SECONDS.to_owned()),
                &[0.1, 1.0],
            )
            .unwrap()
            .install_recorder()
            .unwrap();
        fm::describe();
        let clock: Arc<dyn r402::core::time::Clock> = Arc::new(r402::http::runtime::SystemClock);
        let ledger = Arc::new(r402::core::ledger::MemoryLedger::new(8, Arc::clone(&clock)));
        let mechanism = FakeMechanism::new(BTreeMap::from([(
            "metrics-life".to_owned(),
            ChainScript::send(&[ObserveStep::Confirmed]),
        )]))
        .unwrap();
        let engine = FacilitatorBuilder::new(
            r402::facilitator::Runtime {
                clock,
                sleeper: Arc::new(r402::http::runtime::TokioRuntime),
                spawn: Arc::new(r402::http::runtime::TokioRuntime),
            },
            ledger,
        )
        .config(r402::facilitator::Config {
            settle_timeout: Duration::from_secs(2),
            verify_timeout: Duration::from_secs(2),
            backoff: r402::core::settle::Backoff {
                initial: Duration::from_millis(1),
                max: Duration::from_millis(2),
            },
            max_in_flight: 4,
        })
        .register(
            [NetworkPattern::Exact("fake:1".parse().unwrap())],
            Arc::new(mechanism),
        )
        .observer(Arc::new(MetricsObserver))
        .build()
        .unwrap();
        let request = fake_request(
            "metrics-life",
            r402::core::time::UnixTime::from_secs(4_000_000_000),
        )
        .unwrap();
        let reply = engine.settle(request, None).await;
        assert!(reply.body.success, "{reply:?}");
        let response = facilitator::metrics::router(handle, engine)
            .oneshot(
                axum::http::Request::get("/metrics")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let body = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let rendered = String::from_utf8(body.to_vec()).unwrap();
        assert!(
            rendered.contains(
                "facilitator_requests_total{operation=\"settle\",network=\"fake:1\",scheme=\"fake\",outcome=\"accepted\"} 1"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains(
                "facilitator_operation_duration_seconds_count{operation=\"settle\",network=\"fake:1\"} 1"
            ),
            "{rendered}"
        );
        assert!(
            rendered.contains("facilitator_in_flight{operation=\"settle\"} 0"),
            "{rendered}"
        );
    }
}
