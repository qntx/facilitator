//! Process telemetry initialization.

use tracing_subscriber::EnvFilter;

/// Installs JSON logging to stderr with a `RUST_LOG` filter defaulting to `info`.
///
/// Repeated installation is ignored so tests may initialize a subscriber first.
pub fn install() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let result = tracing_subscriber::fmt()
        .json()
        .with_writer(std::io::stderr)
        .with_env_filter(filter)
        .try_init();
    match result {
        Ok(()) | Err(_) => {}
    }
}
