//! Prometheus metric naming and closed-label tests.

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::time::Duration;

    use facilitator::metrics::{
        self as fm, FAULTS_TOTAL, LEDGER_ERRORS_TOTAL, LedgerErrorSource, MetricsObserver,
        OPERATION_DURATION_SECONDS, OPERATIONS_IN_FLIGHT, OUTCOMES_TOTAL, PROBE_FAILURES_TOTAL,
        ProbeKind, READY, REFUSALS_TOTAL, REQUEST_DURATION_SECONDS, REQUESTS_TOTAL, RefusalReason,
        SIGNER_NATIVE_BALANCE, fault_kind_label, network_label, operation_label, outcome_label,
        scheme_label, status_label,
    };
    use metrics_exporter_prometheus::{Matcher, PrometheusBuilder};
    use r402::core::error::FaultKind;
    use r402::facilitator::{Observer, Operation, Outcome};

    #[test]
    fn renders_the_complete_series_set_with_closed_labels() {
        let recorder = PrometheusBuilder::new()
            .set_buckets_for_metric(
                Matcher::Full(REQUEST_DURATION_SECONDS.to_owned()),
                &[0.1, 1.0],
            )
            .unwrap()
            .set_buckets_for_metric(
                Matcher::Full(OPERATION_DURATION_SECONDS.to_owned()),
                &[0.1, 1.0],
            )
            .unwrap()
            .build_recorder();
        let handle = recorder.handle();
        metrics::with_local_recorder(&recorder, || {
            fm::describe();
            metrics::counter!(
                REQUESTS_TOTAL,
                "operation" => operation_label(Operation::Verify),
                "network" => "eip155:31337",
                "scheme" => "exact",
                "status" => status_label(200)
            )
            .increment(1);
            metrics::histogram!(
                REQUEST_DURATION_SECONDS,
                "operation" => operation_label(Operation::Verify)
            )
            .record(0.01);
            for reason in [
                RefusalReason::Unauthorized,
                RefusalReason::ForbiddenNetwork,
                RefusalReason::PayloadTooLarge,
                RefusalReason::RateLimitedKey,
                RefusalReason::RateLimitedIp,
                RefusalReason::ClientsFull,
            ] {
                metrics::counter!(REFUSALS_TOTAL, "reason" => reason.as_str()).increment(1);
            }
            let observer = MetricsObserver;
            for operation in [Operation::Verify, Operation::Settle, Operation::Supported] {
                observer.started(operation);
                observer.finished(operation, Outcome::Accepted, Duration::from_millis(1));
            }
            observer.finished(
                Operation::Verify,
                Outcome::Fault(FaultKind::Network),
                Duration::ZERO,
            );
            fm::record_ledger_error(LedgerErrorSource::Probe);
            fm::record_ledger_error(LedgerErrorSource::Sweep);
            fm::record_probe_failure("eip155:31337", ProbeKind::ChainIdentity);
            fm::record_probe_failure("eip155:31337", ProbeKind::Balance);
            fm::set_signer_balance("eip155:31337", "0xabc", 42);
            fm::set_ready("ledger", true);
            fm::set_ready("engine", true);
            fm::set_ready("eip155:31337", false);
        });
        let rendered = handle.render();
        for series in [
            REQUESTS_TOTAL,
            REQUEST_DURATION_SECONDS,
            REFUSALS_TOTAL,
            OUTCOMES_TOTAL,
            FAULTS_TOTAL,
            OPERATION_DURATION_SECONDS,
            OPERATIONS_IN_FLIGHT,
            LEDGER_ERRORS_TOTAL,
            PROBE_FAILURES_TOTAL,
            SIGNER_NATIVE_BALANCE,
            READY,
        ] {
            assert!(rendered.contains(series), "missing {series}\n{rendered}");
        }
        for fragment in [
            "operation=\"verify\"",
            "operation=\"settle\"",
            "operation=\"supported\"",
            "outcome=\"accepted\"",
            "kind=\"network\"",
            "source=\"probe\"",
            "source=\"sweep\"",
            "probe=\"chain_identity\"",
            "probe=\"balance\"",
            "component=\"ledger\"",
            "component=\"engine\"",
            "component=\"eip155:31337\"",
            "reason=\"unauthorized\"",
            "reason=\"forbidden_network\"",
            "reason=\"payload_too_large\"",
            "reason=\"rate_limited_key\"",
            "reason=\"rate_limited_ip\"",
            "reason=\"clients_full\"",
            "status=\"200\"",
            "scheme=\"exact\"",
        ] {
            assert!(
                rendered.contains(fragment),
                "missing {fragment}\n{rendered}"
            );
        }
        assert!(rendered.contains("facilitator_request_duration_seconds_bucket"));
        assert!(rendered.contains("facilitator_operation_duration_seconds_bucket"));
    }

    #[test]
    fn unknown_network_scheme_status_and_fault_labels_are_closed() {
        let configured = BTreeSet::from(["eip155:31337".to_owned()]);
        assert_eq!(network_label(&configured, "eip155:31337"), "eip155:31337");
        assert_eq!(network_label(&configured, "eip155:1"), "other");
        assert_eq!(scheme_label("exact"), "exact");
        assert_eq!(scheme_label("anything"), "other");
        assert_eq!(status_label(599), "other");
        assert_eq!(outcome_label(Outcome::Fault(FaultKind::Timeout)), "fault");
        assert_eq!(fault_kind_label(FaultKind::LedgerFull), "ledger_full");
        assert_eq!(operation_label(Operation::Verify), "verify");
    }
}
