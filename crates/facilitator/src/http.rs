//! Native HTTP limiter adapters and router construction.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::Request;
use axum::extract::connect_info::ConnectInfo;
use axum::middleware::Next;
use axum::response::Response;
pub use facilitator_core::http::{
    ClientLimiter, HttpKey, HttpSettings, KeyLimiter, PeerAddr, ReadySource,
};
use governor::clock::Clock;
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};
use r402::facilitator::Facilitator;

pub use crate::ready::ReadyHandle;

/// Governor-backed client-prefix admission.
pub struct GovernorClientLimiter {
    limiter: DefaultKeyedRateLimiter<IpAddr>,
    max_clients: usize,
}

impl std::fmt::Debug for GovernorClientLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GovernorClientLimiter")
            .finish_non_exhaustive()
    }
}

impl GovernorClientLimiter {
    /// Creates a bounded keyed limiter.
    #[must_use]
    pub fn new(settings: &HttpSettings) -> Self {
        Self {
            limiter: RateLimiter::keyed(Quota::per_minute(settings.ip_rate)),
            max_clients: settings.max_clients,
        }
    }
}

impl ClientLimiter for GovernorClientLimiter {
    fn check(&self, client: IpAddr) -> Result<(), Duration> {
        self.limiter.check_key(&client).map_err(|negative| {
            let clock = governor::clock::DefaultClock::default();
            negative.wait_time_from(clock.now())
        })
    }

    fn clients_full(&self) -> bool {
        if self.limiter.len() < self.max_clients {
            return false;
        }
        self.limiter.retain_recent();
        self.limiter.len() >= self.max_clients
    }
}

/// Governor-backed per-key admission.
pub struct GovernorKeyLimiter(DefaultDirectRateLimiter);

impl std::fmt::Debug for GovernorKeyLimiter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GovernorKeyLimiter").finish_non_exhaustive()
    }
}

impl GovernorKeyLimiter {
    /// Creates one key limiter.
    #[must_use]
    pub fn new(key: &HttpKey) -> Self {
        Self(RateLimiter::direct(Quota::per_minute(key.rate)))
    }
}

impl KeyLimiter for GovernorKeyLimiter {
    fn check(&self) -> Result<(), Duration> {
        self.0.check().map_err(|negative| {
            let clock = governor::clock::DefaultClock::default();
            negative.wait_time_from(clock.now())
        })
    }
}

/// Builds the native product HTTP router.
#[must_use]
pub fn router(
    facilitator: Facilitator,
    settings: HttpSettings,
    ready: ReadyHandle,
) -> axum::Router {
    let client = Arc::new(GovernorClientLimiter::new(&settings));
    let keys = settings
        .keys
        .iter()
        .map(|key| -> Arc<dyn KeyLimiter> { Arc::new(GovernorKeyLimiter::new(key)) })
        .collect();
    facilitator_core::http::router(facilitator, settings, client, keys, Arc::new(ready))
        .layer(axum::middleware::from_fn(peer_address))
}

async fn peer_address(
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    mut request: Request,
    next: Next,
) -> Response {
    request.extensions_mut().remove::<ConnectInfo<SocketAddr>>();
    if let Some(connect) = connect {
        request.extensions_mut().insert(PeerAddr(connect.0.0));
    }
    next.run(request).await
}
