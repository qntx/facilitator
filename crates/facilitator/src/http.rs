//! Native HTTP limiter adapters and router construction.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::Request;
use axum::extract::connect_info::ConnectInfo;
use axum::middleware::Next;
use axum::response::Response;
pub use facilitator_core::http::{ClientLimiter, HttpKey, HttpSettings, KeyLimiter, ReadySource};
use governor::clock::Clock;
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};
use r402::core::BoxFuture;
use r402::facilitator::Facilitator;
use tokio::sync::watch;

use crate::ready::Snapshot;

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

struct GovernorClientLimiter {
    limiter: DefaultKeyedRateLimiter<IpAddr>,
    max_clients: usize,
}

impl GovernorClientLimiter {
    fn new(settings: &HttpSettings) -> Self {
        Self {
            limiter: RateLimiter::keyed(Quota::per_minute(settings.ip_rate)),
            max_clients: settings.max_clients,
        }
    }

    fn clients_full(&self) -> bool {
        if self.limiter.len() < self.max_clients {
            return false;
        }
        self.limiter.retain_recent();
        self.limiter.len() >= self.max_clients
    }
}

impl ClientLimiter for GovernorClientLimiter {
    fn check(&self, client: IpAddr) -> BoxFuture<'_, Result<(), facilitator_core::http::Throttle>> {
        Box::pin(async move {
            if self.clients_full() {
                return Err(facilitator_core::http::Throttle {
                    reason: crate::metrics::RefusalReason::ClientsFull,
                    retry_after: Some(Duration::from_secs(1)),
                });
            }
            self.limiter.check_key(&client).map_err(|negative| {
                let clock = governor::clock::DefaultClock::default();
                facilitator_core::http::Throttle {
                    reason: crate::metrics::RefusalReason::RateLimitedIp,
                    retry_after: Some(negative.wait_time_from(clock.now())),
                }
            })
        })
    }
}

struct GovernorKeyLimiter {
    limiters: Vec<DefaultDirectRateLimiter>,
}

impl GovernorKeyLimiter {
    fn new(settings: &HttpSettings) -> Self {
        Self {
            limiters: settings
                .keys
                .iter()
                .map(|key| RateLimiter::direct(Quota::per_minute(key.rate)))
                .collect(),
        }
    }
}

impl KeyLimiter for GovernorKeyLimiter {
    fn check(&self, key: usize) -> Result<(), Duration> {
        let Some(limiter) = self.limiters.get(key) else {
            return Err(Duration::from_secs(1));
        };
        limiter.check().map_err(|negative| {
            let clock = governor::clock::DefaultClock::default();
            negative.wait_time_from(clock.now())
        })
    }
}

struct NativeReadySource {
    ready: ReadyHandle,
    facilitator: Facilitator,
}

impl ReadySource for NativeReadySource {
    fn readiness(
        &self,
    ) -> BoxFuture<'_, (facilitator_core::ready::ReadyStatus, serde_json::Value)> {
        Box::pin(async move {
            let snapshot = self.ready.snapshot();
            facilitator_core::ready::status(
                &snapshot,
                self.ready.draining(),
                self.facilitator.is_accepting(),
            )
        })
    }
}

/// Builds the native product HTTP router.
pub fn router(
    facilitator: Facilitator,
    settings: HttpSettings,
    ready: ReadyHandle,
) -> axum::Router {
    let clients = Arc::new(GovernorClientLimiter::new(&settings));
    let keys = Arc::new(GovernorKeyLimiter::new(&settings));
    let request_timeout = settings.request_timeout;
    let product = facilitator_core::http::Product::new(settings, clients, keys);
    let x402 = r402::facilitator::router(
        facilitator.clone(),
        r402::facilitator::RouterConfig {
            request_timeout,
            authorize: Some(product.authorize()),
        },
    );
    product
        .router(x402, Arc::new(NativeReadySource { ready, facilitator }))
        .layer(axum::middleware::from_fn(peer_address))
}

async fn peer_address(
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    mut request: Request,
    next: Next,
) -> Response {
    request.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
    if let Some(connect) = connect {
        request
            .extensions_mut()
            .insert(facilitator_core::http::ClientAddr(connect.0.0.ip()));
    }
    next.run(request).await
}
