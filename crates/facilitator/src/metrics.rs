//! Prometheus metrics, closed label mappings and operation observers.

use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use r402::core::error::FaultKind;
use r402::core::settlement::LedgerStats;
use r402::facilitator::{Facilitator, Finished, Operation, Outcome};
use r402::svm::sponsor::Sponsorship;

/// Facilitator operations finished by the engine.
pub const REQUESTS_TOTAL: &str = "facilitator_requests_total";
/// Facilitator operation duration.
pub const OPERATION_DURATION_SECONDS: &str = "facilitator_operation_duration_seconds";
/// Facilitator operation faults.
pub const FAULTS_TOTAL: &str = "facilitator_faults_total";
/// Engine operations currently running.
pub const IN_FLIGHT: &str = "facilitator_in_flight";
/// Live ledger records by state.
pub const LEDGER_RECORDS: &str = "facilitator_ledger_records";
/// Age of the oldest pending ledger record.
pub const LEDGER_OLDEST_PENDING_SECONDS: &str = "facilitator_ledger_oldest_pending_seconds";
/// Ledger probe, sweep and statistics errors.
pub const LEDGER_ERRORS_TOTAL: &str = "facilitator_ledger_errors_total";
/// Chain probe failures.
pub const PROBE_FAILURES_TOTAL: &str = "facilitator_probe_failures_total";
/// Native balance of a facilitator signer.
pub const SIGNER_NATIVE_BALANCE: &str = "facilitator_signer_native_balance";
/// Readiness by component.
pub const READY: &str = "facilitator_ready";
/// Requests refused by product middleware and authorisation.
pub const REFUSALS_TOTAL: &str = "facilitator_refusals_total";
/// Sponsored associated-token-account creation decisions.
pub const ATA_SPONSORSHIPS_TOTAL: &str = "facilitator_ata_sponsorships_total";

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
        "Facilitator operations by operation, network, scheme and outcome"
    );
    metrics::describe_histogram!(
        OPERATION_DURATION_SECONDS,
        "Facilitator operation duration in seconds"
    );
    metrics::describe_counter!(FAULTS_TOTAL, "Facilitator operation faults");
    metrics::describe_gauge!(IN_FLIGHT, "Facilitator operations currently running");
    metrics::describe_gauge!(LEDGER_RECORDS, "Live ledger records by state");
    metrics::describe_gauge!(
        LEDGER_OLDEST_PENDING_SECONDS,
        "Age of the oldest pending ledger record in seconds"
    );
    metrics::describe_counter!(
        LEDGER_ERRORS_TOTAL,
        "Ledger probe, sweep and statistics errors"
    );
    metrics::describe_counter!(PROBE_FAILURES_TOTAL, "Readiness probe failures");
    metrics::describe_gauge!(SIGNER_NATIVE_BALANCE, "Signer native balance");
    metrics::describe_gauge!(READY, "Readiness by component");
    metrics::describe_counter!(
        REFUSALS_TOTAL,
        "Requests refused by product middleware and authorisation"
    );
    metrics::describe_counter!(
        ATA_SPONSORSHIPS_TOTAL,
        "Sponsored associated-token-account creation decisions"
    );
}

/// Installs the global Prometheus recorder.
///
/// # Errors
/// Returns [`MetricsError`] when the recorder cannot be built or another global recorder exists.
pub fn install() -> Result<PrometheusHandle, MetricsError> {
    describe();
    PrometheusBuilder::new()
        .set_buckets_for_metric(
            Matcher::Full(OPERATION_DURATION_SECONDS.to_owned()),
            &BUCKETS,
        )
        .map_err(|_| MetricsError::Build)?
        .install_recorder()
        .map_err(|_| MetricsError::Build)
}

/// Serves `GET /metrics` in Prometheus text format.
pub fn router(handle: PrometheusHandle, facilitator: Facilitator) -> axum::Router {
    axum::Router::new().route(
        "/metrics",
        axum::routing::get(move || {
            let handle = handle.clone();
            let facilitator = facilitator.clone();
            async move {
                let in_flight = facilitator.in_flight();
                set_in_flight(Operation::Verify, in_flight.verify);
                set_in_flight(Operation::Settle, in_flight.settle);
                handle.render()
            }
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
        Outcome::Denied => "denied",
        Outcome::Abandoned => "abandoned",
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
        FaultKind::ChainIdentity => "chain_identity",
    }
}

/// A product refusal reason.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefusalReason {
    /// Authentication failed.
    Unauthorized,
    /// The key may not use the network.
    ForbiddenNetwork,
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
            Self::RateLimitedKey => "rate_limited_key",
            Self::RateLimitedIp => "rate_limited_ip",
            Self::ClientsFull => "clients_full",
        }
    }
}

/// Records one product refusal.
pub fn record_refusal(reason: RefusalReason) {
    metrics::counter!(REFUSALS_TOTAL, "reason" => reason.as_str()).increment(1);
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
    /// The ledger statistics sample.
    Stats,
}

impl LedgerErrorSource {
    /// The closed label value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Sweep => "sweep",
            Self::Stats => "stats",
        }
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

fn usize_value(value: usize) -> f64 {
    value.to_string().parse().unwrap_or(f64::MAX)
}

/// Sets the in-flight gauge of one operation.
pub fn set_in_flight(operation: Operation, count: usize) {
    metrics::gauge!(IN_FLIGHT, "operation" => operation_label(operation)).set(usize_value(count));
}

/// Publishes one ledger statistics sample.
pub fn set_ledger_stats(stats: &LedgerStats) {
    for (state, count) in [
        ("reserved", stats.reserved),
        ("pending", stats.pending),
        ("settled", stats.settled),
    ] {
        metrics::gauge!(LEDGER_RECORDS, "state" => state).set(usize_value(count));
    }
    metrics::gauge!(LEDGER_OLDEST_PENDING_SECONDS).set(
        stats
            .oldest_pending
            .map_or(0.0, |duration| duration.as_secs_f64()),
    );
}

/// The engine observer that records operation metrics and logs.
#[derive(Clone, Copy, Debug, Default)]
pub struct MetricsObserver;

impl r402::facilitator::Observer for MetricsObserver {
    fn started(&self, _operation: Operation) {}

    fn finished(&self, event: &Finished<'_>) {
        let operation = operation_label(event.operation);
        let network = event
            .network
            .map_or_else(|| "none".to_owned(), ToString::to_string);
        let scheme = event
            .scheme
            .map_or_else(|| "none".to_owned(), ToString::to_string);
        let outcome = outcome_label(event.outcome);
        metrics::counter!(
            REQUESTS_TOTAL,
            "operation" => operation,
            "network" => network.clone(),
            "scheme" => scheme.clone(),
            "outcome" => outcome
        )
        .increment(1);
        metrics::histogram!(
            OPERATION_DURATION_SECONDS,
            "operation" => operation,
            "network" => network.clone()
        )
        .record(event.duration.as_secs_f64());
        if let Outcome::Fault(kind) = event.outcome {
            metrics::counter!(
                FAULTS_TOTAL,
                "operation" => operation,
                "network" => network.clone(),
                "kind" => fault_kind_label(kind)
            )
            .increment(1);
        }
        tracing::info!(
            operation,
            network = network.as_str(),
            scheme = scheme.as_str(),
            outcome,
            duration_ms = event.duration.as_millis(),
            "operation finished"
        );
    }
}

/// The sponsorship observer that records decision metrics.
#[derive(Clone, Copy, Debug, Default)]
pub struct SponsorMetrics;

impl r402::svm::sponsor::SponsorObserver for SponsorMetrics {
    fn sponsorship(
        &self,
        network: &r402::core::network::Network,
        accounts: usize,
        decision: Sponsorship,
    ) {
        let decision = match decision {
            Sponsorship::Granted => "granted",
            Sponsorship::Refused => "refused",
        };
        metrics::counter!(
            ATA_SPONSORSHIPS_TOTAL,
            "network" => network.to_string(),
            "decision" => decision
        )
        .increment(u64::try_from(accounts).unwrap_or(u64::MAX));
    }
}
