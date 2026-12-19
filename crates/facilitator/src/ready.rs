//! Native readiness refresher wiring.

use std::sync::Arc;
use std::time::Duration;

use facilitator_core::ready::{Readiness, Snapshot};
use r402::facilitator::Facilitator;
use tokio::sync::watch;

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Starts the five-second readiness refresher with `first` already published.
pub fn start(
    readiness: Arc<Readiness>,
    engine: Facilitator,
    first: Snapshot,
) -> (watch::Receiver<Arc<Snapshot>>, tokio::task::JoinHandle<()>) {
    facilitator_core::metrics::set_ready("engine", engine.is_accepting());
    let (sender, receiver) = watch::channel(Arc::new(first));
    let join = tokio::spawn(refresh_loop(readiness, engine, sender));
    (receiver, join)
}

async fn refresh_loop(
    readiness: Arc<Readiness>,
    engine: Facilitator,
    sender: watch::Sender<Arc<Snapshot>>,
) {
    loop {
        tokio::time::sleep(REFRESH_INTERVAL).await;
        let snapshot = Arc::new(readiness.snapshot().await);
        facilitator_core::metrics::set_ready("engine", engine.is_accepting());
        if sender.send(snapshot).is_err() {
            return;
        }
    }
}
