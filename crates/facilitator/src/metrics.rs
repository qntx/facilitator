//! Prometheus metrics, closed label mappings and the engine observer.

use std::collections::BTreeSet;
use std::time::Duration;

use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use r402::core::error::FaultKind;
use r402::facilitator::{Operation, Outcome};

/// Total HTTP requests.
pub const REQUESTS_TOTAL: &str = "facilitator_requests_total";
/// HTTP request duration.
pub const REQUEST_DURATION_SECONDS: &str = "facilitator_request_duration_seconds";
/// Requests refused by product middleware.
pub const REFUSALS_TOTAL: &str = "facilitator_refusals_total";
/// Engine operation outcomes.
pub const OUTCOMES_TOTAL: &str = "facilitator_outcomes_total";
/// Engine operation faults.
pub const FAULTS_TOTAL: &str = "facilitator_faults_total";
/// Engine operation duration.
pub const OPERATION_DURATION_SECONDS: &str = "facilitator_operation_duration_seconds";
/// Engine operations currently running.
pub const OPERATIONS_IN_FLIGHT: &str = "facilitator_operations_in_flight";
/// Ledger probe and sweep errors.
pub const LEDGER_ERRORS_TOTAL: &str = "facilitator_ledger_errors_total";
/// Chain probe failures.
pub const PROBE_FAILURES_TOTAL: &str = "facilitator_probe_failures_total";
/// Native balance of a facilitator signer.
pub const SIGNER_NATIVE_BALANCE: &str = "facilitator_signer_native_balance";
/// Readiness by component.
pub const READY: &str = "facilitator_ready";

const BUCKETS: [f64; 13] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0, 60.0,
];

/// Why metrics installation failed.
#[derive(Clone, Copy, Debug, thiserror::Error)]
pub enum MetricsError {
    /// The Prometheus recorder could not be built or installed.
    #[error("metrics recorder could not be installed")]
    Build,
}

/// Describes every product metric series.
pub fn describe() {
    metrics::describe_counter!(
        REQUESTS_TOTAL,
        "HTTP requests by operation, network, scheme and status"
    );
    metrics::describe_histogram!(REQUEST_DURATION_SECONDS, "HTTP request duration in seconds");
    metrics::describe_counter!(REFUSALS_TOTAL, "Requests refused by product middleware");
    metrics::describe_counter!(OUTCOMES_TOTAL, "Facilitator operation outcomes");
    metrics::describe_counter!(FAULTS_TOTAL, "Facilitator operation faults");
    metrics::describe_histogram!(
        OPERATION_DURATION_SECONDS,
        "Facilitator operation duration in seconds"
    );
    metrics::describe_gauge!(
        OPERATIONS_IN_FLIGHT,
        "Facilitator operations currently running"
    );
    metrics::describe_counter!(LEDGER_ERRORS_TOTAL, "Ledger probe and sweep errors");
    metrics::describe_counter!(PROBE_FAILURES_TOTAL, "Readiness probe failures");
    metrics::describe_gauge!(SIGNER_NATIVE_BALANCE, "Signer native balance");
    metrics::describe_gauge!(READY, "Readiness by component");
}

/// Installs the global Prometheus recorder.
///
/// # Errors
/// Returns [`MetricsError`] when the recorder cannot be built or another global recorder exists.
pub fn install() -> Result<PrometheusHandle, MetricsError> {
    describe();
    PrometheusBuilder::new()
        .set_buckets_for_metric(Matcher::Full(REQUEST_DURATION_SECONDS.to_owned()), &BUCKETS)
        .and_then(|builder| {
            builder.set_buckets_for_metric(
                Matcher::Full(OPERATION_DURATION_SECONDS.to_owned()),
                &BUCKETS,
            )
        })
        .map_err(|_| MetricsError::Build)?
        .install_recorder()
        .map_err(|_| MetricsError::Build)
}

/// Serves `GET /metrics` in Prometheus text format.
pub fn router(handle: PrometheusHandle) -> axum::Router {
    axum::Router::new().route(
        "/metrics",
        axum::routing::get(move || {
            let handle = handle.clone();
            async move { handle.render() }
        }),
    )
}

/// Maps an operation to its closed label.
#[must_use]
pub const fn operation_label(operation: Operation) -> &'static str {
    match operation {
        Operation::Verify => "verify",
        Operation::Settle => "settle",
        Operation::Supported => "supported",
    }
}

/// Maps an outcome to its closed label.
#[must_use]
pub const fn outcome_label(outcome: Outcome) -> &'static str {
    match outcome {
        Outcome::Accepted => "accepted",
        Outcome::Rejected => "rejected",
        Outcome::Pending => "pending",
        Outcome::Malformed => "malformed",
        Outcome::Unavailable => "unavailable",
        Outcome::Fault(_) => "fault",
    }
}

/// Maps a fault kind to its closed label.
#[must_use]
pub const fn fault_kind_label(kind: FaultKind) -> &'static str {
    match kind {
        FaultKind::Network => "network",
        FaultKind::Ledger => "ledger",
        FaultKind::LedgerFull => "ledger_full",
        FaultKind::Timeout => "timeout",
        FaultKind::Task => "task",
        FaultKind::Randomness => "randomness",
    }
}

/// Maps an HTTP status to its closed label.
#[must_use]
pub const fn status_label(status: u16) -> &'static str {
    match status {
        200 => "200",
        400 => "400",
        401 => "401",
        403 => "403",
        404 => "404",
        413 => "413",
        429 => "429",
        500 => "500",
        503 => "503",
        504 => "504",
        _ => "other",
    }
}

/// A product refusal reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// Authentication failed.
    Unauthorized,
    /// The key may not use the network.
    ForbiddenNetwork,
    /// The body is too large.
    PayloadTooLarge,
    /// The key rate limit is exhausted.
    RateLimitedKey,
    /// The client-prefix rate limit is exhausted.
    RateLimitedIp,
    /// The bounded client map is full.
    ClientsFull,
}

impl RefusalReason {
    /// The closed label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::ForbiddenNetwork => "forbidden_network",
            Self::PayloadTooLarge => "payload_too_large",
            Self::RateLimitedKey => "rate_limited_key",
            Self::RateLimitedIp => "rate_limited_ip",
            Self::ClientsFull => "clients_full",
        }
    }
}

/// A probe label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProbeKind {
    /// Chain identity.
    ChainIdentity,
    /// Signer native balance.
    Balance,
}

impl ProbeKind {
    /// The closed label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ChainIdentity => "chain_identity",
            Self::Balance => "balance",
        }
    }
}

/// A ledger error source label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LedgerErrorSource {
    /// The readiness sentinel probe.
    Probe,
    /// The periodic sweep.
    Sweep,
}

impl LedgerErrorSource {
    /// The closed label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Sweep => "sweep",
        }
    }
}

/// Maps an arbitrary network string to a configured network or `other`.
#[must_use]
pub fn network_label<'a>(configured: &'a BTreeSet<String>, candidate: &str) -> &'a str {
    configured.get(candidate).map_or("other", String::as_str)
}

/// Maps an arbitrary scheme string to `exact` or `other`.
#[must_use]
pub fn scheme_label(candidate: &str) -> &'static str {
    if candidate == "exact" {
        "exact"
    } else {
        "other"
    }
}

/// Records a ledger error.
pub fn record_ledger_error(source: LedgerErrorSource) {
    metrics::counter!(LEDGER_ERRORS_TOTAL, "source" => source.as_str()).increment(1);
}

/// Records a probe failure.
pub fn record_probe_failure(network: &str, probe: ProbeKind) {
    metrics::counter!(
        PROBE_FAILURES_TOTAL,
        "network" => network.to_owned(),
        "probe" => probe.as_str()
    )
    .increment(1);
}

/// Sets one component readiness gauge.
pub fn set_ready(component: &str, ready: bool) {
    metrics::gauge!(READY, "component" => component.to_owned()).set(if ready { 1.0 } else { 0.0 });
}

/// Sets one signer native-balance gauge.
pub fn set_signer_balance(network: &str, signer: &str, balance: u128) {
    let value = balance.to_string().parse().unwrap_or(f64::MAX);
    metrics::gauge!(
        SIGNER_NATIVE_BALANCE,
        "network" => network.to_owned(),
        "signer" => signer.to_owned()
    )
    .set(value);
}

/// The engine observer that records operation metrics.
#[derive(Clone, Copy, Debug, Default)]
pub struct MetricsObserver;

impl r402::facilitator::Observer for MetricsObserver {
    fn started(&self, operation: Operation) {
        metrics::gauge!(OPERATIONS_IN_FLIGHT, "operation" => operation_label(operation))
            .increment(1.0);
    }

    fn finished(&self, operation: Operation, outcome: Outcome, duration: Duration) {
        let operation = operation_label(operation);
        metrics::gauge!(OPERATIONS_IN_FLIGHT, "operation" => operation).decrement(1.0);
        metrics::counter!(
            OUTCOMES_TOTAL,
            "operation" => operation,
            "outcome" => outcome_label(outcome)
        )
        .increment(1);
        metrics::histogram!(OPERATION_DURATION_SECONDS, "operation" => operation)
            .record(duration.as_secs_f64());
        if let Outcome::Fault(kind) = outcome {
            metrics::counter!(
                FAULTS_TOTAL,
                "operation" => operation,
                "kind" => fault_kind_label(kind)
            )
            .increment(1);
        }
    }
}
