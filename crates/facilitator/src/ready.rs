//! Native readiness refresher wiring.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub use facilitator_core::ready::*;
use r402::facilitator::Facilitator;
use tokio::sync::watch;

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// Live readiness inputs shared by the lifecycle and `/readyz`.
#[derive(Clone, Debug)]
pub struct ReadyHandle {
    receiver: watch::Receiver<Arc<Snapshot>>,
    draining: Arc<AtomicBool>,
}

impl ReadyHandle {
    /// Creates a readiness handle.
    #[must_use]
    pub const fn new(receiver: watch::Receiver<Arc<Snapshot>>, draining: Arc<AtomicBool>) -> Self {
        Self { receiver, draining }
    }

    /// Marks the process as draining or accepting.
    pub fn set_draining(&self, draining: bool) {
        self.draining.store(draining, Ordering::Relaxed);
    }

    /// Whether the process is draining.
    #[must_use]
    pub fn draining(&self) -> bool {
        self.draining.load(Ordering::Relaxed)
    }

    /// The latest readiness snapshot.
    #[must_use]
    pub fn snapshot(&self) -> Arc<Snapshot> {
        Arc::clone(&self.receiver.borrow())
    }
}

impl facilitator_core::http::ReadySource for ReadyHandle {
    fn snapshot(&self) -> Arc<Snapshot> {
        Self::snapshot(self)
    }

    fn draining(&self) -> bool {
        Self::draining(self)
    }
}

/// Starts the five-second readiness refresher with `first` already published.
pub fn start_readiness(
    readiness: Arc<Readiness>,
    engine: Facilitator,
    first: Snapshot,
) -> (watch::Receiver<Arc<Snapshot>>, tokio::task::JoinHandle<()>) {
    crate::metrics::set_ready("engine", engine.is_accepting());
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
        crate::metrics::set_ready("engine", engine.is_accepting());
        if sender.send(snapshot).is_err() {
            return;
        }
    }
}
