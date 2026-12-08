//! Serving lifecycle, graceful shutdown and signal handling.

use std::future::Future;
use std::net::SocketAddr;
use std::time::Duration;

use r402::facilitator::Facilitator;
use tokio::sync::{mpsc, oneshot};

use crate::http::ReadyHandle;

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
            while stream.recv().await.is_some() && terminate.send(Signal::Terminate).await.is_ok() {
            }
        }
    });
    tokio::spawn(async move {
        while tokio::signal::ctrl_c().await.is_ok() && sender.send(Signal::Interrupt).await.is_ok()
        {
        }
    });
    receiver
}

async fn next_signal(signals: &mut mpsc::Receiver<Signal>) -> Signal {
    match signals.recv().await {
        Some(signal) => signal,
        None => std::future::pending().await,
    }
}

/// Runs two axum listeners and the engine shutdown state machine.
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
    let listeners = spawn_listeners(app, metrics_app, api_listener, metrics_listener);

    let Some(first) = signals.recv().await else {
        return finish(request_timeout, refresher, sweep, listeners, Vec::new()).await;
    };
    tracing::info!(?first, "shutdown started");
    ready.set_draining(true);

    let clean = async move {
        let pending = drain_engine(engine, shutdown_grace).await;
        finish(request_timeout, refresher, sweep, listeners, pending).await
    };
    wait_for_exit(&mut signals, clean).await
}

async fn wait_for_exit(
    signals: &mut mpsc::Receiver<Signal>,
    clean: impl Future<Output = Exit>,
) -> Exit {
    tokio::select! {
        second = next_signal(signals) => {
            tracing::warn!(?second, "second signal, exiting immediately");
            Exit::Forced
        }
        result = clean => result,
    }
}

fn spawn_listeners(
    app: axum::Router,
    metrics_app: axum::Router,
    api_listener: tokio::net::TcpListener,
    metrics_listener: tokio::net::TcpListener,
) -> RunningListeners {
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
    RunningListeners {
        api_stop,
        metrics_stop,
        api_task: tokio::spawn(api.into_future()),
        metrics_task: tokio::spawn(metrics.into_future()),
    }
}

async fn drain_engine(engine: Facilitator, shutdown_grace: Duration) -> Vec<String> {
    let report = engine.shutdown(shutdown_grace).await;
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
    pending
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
    let mut api_task = listeners.api_task;
    let mut metrics_task = listeners.metrics_task;
    let wait = async {
        let _api_join_result = (&mut api_task).await;
        let _metrics_join_result = (&mut metrics_task).await;
    };
    let _listener_timeout = tokio::time::timeout(request_timeout, wait).await;
    api_task.abort();
    metrics_task.abort();
    refresher.abort();
    if let Some(sweep) = sweep {
        sweep.abort();
    }
    Exit::Clean { pending }
}
