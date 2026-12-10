//! Native Prometheus installation and metrics endpoint.

use facilitator_core::metrics::{OPERATION_DURATION_SECONDS, describe, set_in_flight};
use metrics_exporter_prometheus::{Matcher, PrometheusBuilder, PrometheusHandle};
use r402::facilitator::{Facilitator, Operation};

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
