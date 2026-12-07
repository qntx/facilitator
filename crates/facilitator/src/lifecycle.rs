//! Serving lifecycle, graceful shutdown and signal handling.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use r402::facilitator::Facilitator;
use r402::ledger_sqlite::SqliteLedger;
use tokio::sync::{mpsc, oneshot, watch};

use crate::http::ReadyHandle;
use crate::ready::Snapshot;

/// A process termination signal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Signal {
    /// SIGTERM.
    Terminate,
    /// SIGINT.
    Interrupt,
}

/// How the lifecycle ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Exit {
    /// All listeners stopped cleanly; pending settlement keys are exposed for inspection.
    Clean {
        /// Settlement keys still pending when the grace elapsed.
        pending: Vec<String>,
    },
    /// A second signal requested immediate process termination.
    Forced,
}

/// Everything needed to run both HTTP listeners to shutdown.
pub struct ServePlan {
    /// x402 application router.
    pub app: axum::Router,
    /// Metrics application router.
    pub metrics_app: axum::Router,
    /// Bound x402 listener.
    pub api_listener: tokio::net::TcpListener,
    /// Bound metrics listener.
    pub metrics_listener: tokio::net::TcpListener,
    /// Facilitator engine.
    pub facilitator: Facilitator,
    /// Readiness drain flag handle.
    pub ready: ReadyHandle,
    /// Readiness refresher task.
    pub refresher: tokio::task::JoinHandle<()>,
    /// SQLite sweep task, when configured.
    pub sweep: Option<tokio::task::JoinHandle<()>>,
    /// Settlement drain grace.
    pub shutdown_grace: Duration,
    /// Listener drain bound.
    pub request_timeout: Duration,
}

impl std::fmt::Debug for ServePlan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServePlan").finish_non_exhaustive()
    }
}

/// Starts SIGTERM/SIGINT forwarding.
#[must_use]
pub fn signals() -> mpsc::Receiver<Signal> {
    let (sender, receiver) = mpsc::channel(4);
    let terminate = sender.clone();
    tokio::spawn(async move {
        if let Ok(mut stream) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            stream.recv().await;
            let _send_result = terminate.send(Signal::Terminate).await;
        }
    });
    tokio::spawn(async move {
        if tokio::signal::ctrl_c().await.is_ok() {
            let _send_result = sender.send(Signal::Interrupt).await;
        }
    });
    receiver
}

async fn next_signal(signals: &mut mpsc::Receiver<Signal>) -> Signal {
    loop {
        if let Some(signal) = signals.recv().await {
            return signal;
        }
    }
}

/// Runs two axum listeners and the engine shutdown state machine.
#[allow(
    clippy::cognitive_complexity,
    reason = "the lifecycle state transitions are intentionally linear"
)]
pub async fn run(plan: ServePlan, mut signals: mpsc::Receiver<Signal>) -> Exit {
    let ServePlan {
        app,
        metrics_app,
        api_listener,
        metrics_listener,
        facilitator,
        ready,
        refresher,
        sweep,
        shutdown_grace,
        request_timeout,
    } = plan;
    let engine = facilitator.clone();
    let (api_stop, api_stopped) = oneshot::channel::<()>();
    let (metrics_stop, metrics_stopped) = oneshot::channel::<()>();
    let api = axum::serve(
        api_listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _api_result = api_stopped.await;
    });
    let metrics = axum::serve(metrics_listener, metrics_app.into_make_service())
        .with_graceful_shutdown(async move {
            let _metrics_result = metrics_stopped.await;
        });
    let api_task = tokio::spawn(api.into_future());
    let metrics_task = tokio::spawn(metrics.into_future());

    let Some(first) = signals.recv().await else {
        return finish(
            request_timeout,
            refresher,
            sweep,
            RunningListeners {
                api_stop,
                metrics_stop,
                api_task,
                metrics_task,
            },
            Vec::new(),
        )
        .await;
    };
    tracing::info!(?first, "shutdown started");
    ready.set_draining(true);

    let shutdown = engine.shutdown(shutdown_grace);
    let clean = async {
        let report = shutdown.await;
        let pending = report
            .pending
            .iter()
            .map(|key| key.as_str().to_owned())
            .collect::<Vec<_>>();
        if pending.is_empty() {
            tracing::info!("drained");
        } else {
            tracing::warn!(pending = ?pending, "settlements still pending");
        }
        finish(
            request_timeout,
            refresher,
            sweep,
            RunningListeners {
                api_stop,
                metrics_stop,
                api_task,
                metrics_task,
            },
            pending,
        )
        .await
    };
    tokio::select! {
        second = next_signal(&mut signals) => {
            let _second = second;
            tracing::warn!("second signal, exiting immediately");
            Exit::Forced
        }
        result = clean => result,
    }
}

struct RunningListeners {
    api_stop: oneshot::Sender<()>,
    metrics_stop: oneshot::Sender<()>,
    api_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
    metrics_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
}

async fn finish(
    request_timeout: Duration,
    refresher: tokio::task::JoinHandle<()>,
    sweep: Option<tokio::task::JoinHandle<()>>,
    listeners: RunningListeners,
    pending: Vec<String>,
) -> Exit {
    let _api_stop_result = listeners.api_stop.send(());
    let _metrics_stop_result = listeners.metrics_stop.send(());
    let wait = async {
        let _api_join_result = listeners.api_task.await;
        let _metrics_join_result = listeners.metrics_task.await;
    };
    let _listener_timeout = tokio::time::timeout(request_timeout, wait).await;
    refresher.abort();
    if let Some(sweep) = sweep {
        sweep.abort();
    }
    Exit::Clean { pending }
}

/// Inputs assembled by `serve` construction.
pub struct RuntimeParts {
    /// Readiness snapshot receiver.
    pub receiver: watch::Receiver<Arc<Snapshot>>,
    /// Readiness refresher.
    pub refresher: tokio::task::JoinHandle<()>,
    /// Shared drain flag.
    pub draining: Arc<AtomicBool>,
    /// SQLite ledger requiring a sweep.
    pub sqlite: Option<Arc<SqliteLedger>>,
}

impl std::fmt::Debug for RuntimeParts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuntimeParts").finish_non_exhaustive()
    }
}
