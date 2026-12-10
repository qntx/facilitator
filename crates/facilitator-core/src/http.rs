//! Product HTTP routing, authentication, limits, CORS and request telemetry.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use r402::core::BoxFuture;
use r402::core::network::NetworkPattern;
use r402::facilitator::Denial;
use sha2::Digest;
use subtle::ConstantTimeEq;
use tower_http::cors::CorsLayer;
use tracing::Instrument as _;

use crate::config::{AuthKey, Config};
use crate::metrics::{self, RefusalReason};
use crate::ready::ReadyStatus;

/// Authentication and rate-limit settings of one key.
#[derive(Clone, Debug)]
pub struct HttpKey {
    /// Stable key id used in logs.
    pub id: String,
    /// SHA-256 digest of the bearer token.
    pub sha256: [u8; 32],
    /// Networks this key may use.
    pub networks: Vec<NetworkPattern>,
    /// Requests per minute.
    pub rate: NonZeroU32,
    /// Whether this key is enabled.
    pub enabled: bool,
}

impl From<&AuthKey> for HttpKey {
    fn from(key: &AuthKey) -> Self {
        Self {
            id: key.id.to_string(),
            sha256: key.sha256,
            networks: key.networks.clone(),
            rate: key.rate,
            enabled: key.enabled,
        }
    }
}

/// Product HTTP settings independent of configuration loading.
#[derive(Clone, Debug)]
pub struct HttpSettings {
    /// r402 request timeout.
    pub request_timeout: Duration,
    /// Whether requests without an `Authorization` header may pass.
    pub anonymous: bool,
    /// Configured authentication keys.
    pub keys: Vec<HttpKey>,
    /// Per-client-prefix requests per minute.
    pub ip_rate: NonZeroU32,
    /// IPv4 prefix length.
    pub ip_prefix_v4: u8,
    /// IPv6 prefix length.
    pub ip_prefix_v6: u8,
    /// Maximum tracked client prefixes. The limiter is bounded by this value plus
    /// entries belonging to requests in flight; stale entries become removable after
    /// one GCRA emission interval.
    pub max_clients: usize,
    /// Trusted proxy hops for X-Forwarded-For selection.
    pub trusted_proxy_hops: u32,
    /// Exact CORS origins; empty means no CORS layer.
    pub cors_origins: Vec<String>,
}

impl From<&Config> for HttpSettings {
    fn from(config: &Config) -> Self {
        Self {
            request_timeout: config.server.request_timeout,
            anonymous: !config.auth.required,
            keys: config.auth.key.iter().map(HttpKey::from).collect(),
            ip_rate: config.limits.ip_rate,
            ip_prefix_v4: config.limits.ip_prefix_v4,
            ip_prefix_v6: config.limits.ip_prefix_v6,
            max_clients: usize::try_from(config.limits.max_clients.get()).unwrap_or(usize::MAX),
            trusted_proxy_hops: config.limits.trusted_proxy_hops,
            cors_origins: config
                .cors
                .as_ref()
                .map_or_else(Vec::new, |cors| cors.origins.clone()),
        }
    }
}

/// The client address product middleware limits by; each edition inserts it as a request extension.
#[derive(Clone, Copy, Debug)]
pub struct ClientAddr(pub IpAddr);

/// Why a limiter refused a request, with the wait when known.
#[derive(Clone, Copy, Debug)]
pub struct Throttle {
    /// Closed refusal reason used in metrics and logs.
    pub reason: RefusalReason,
    /// Wait before retrying.
    pub retry_after: Option<Duration>,
}

/// Client-prefix limiting (async so an edition may consult a remote limiter).
pub trait ClientLimiter: Send + Sync {
    /// Checks one client prefix.
    ///
    /// # Errors
    /// Returns the refusal when admission is refused.
    fn check(&self, client: IpAddr) -> BoxFuture<'_, Result<(), Throttle>>;
}

/// Per-key limiting, called from r402's synchronous authorisation hook after the scope check.
pub trait KeyLimiter: Send + Sync {
    /// Checks one configured key; `key` indexes `HttpSettings::keys`.
    ///
    /// # Errors
    /// Returns the wait before retrying when admission is refused.
    fn check(&self, key: usize) -> Result<(), Duration>;
}

/// The `/readyz` answer supplied by the edition.
pub trait ReadySource: Send + Sync {
    /// Computes the current readiness status and response body.
    fn readiness(&self) -> BoxFuture<'_, (ReadyStatus, serde_json::Value)>;
}

struct ProductInner {
    settings: HttpSettings,
    clients: Arc<dyn ClientLimiter>,
    keys: Arc<dyn KeyLimiter>,
}

/// The runtime-independent product HTTP contract below the x402 engine.
#[derive(Clone)]
pub struct Product {
    inner: Arc<ProductInner>,
}

impl std::fmt::Debug for Product {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Product").finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum Caller {
    Anonymous,
    Key {
        index: usize,
        retry_after: Arc<OnceLock<Duration>>,
    },
}

impl Caller {
    fn key_id<'a>(&'a self, product: &'a Product) -> &'a str {
        match self {
            Self::Anonymous => "anonymous",
            Self::Key { index, .. } => product
                .inner
                .settings
                .keys
                .get(*index)
                .map_or("unknown", |key| key.id.as_str()),
        }
    }
}

struct KeyPolicy(Product);

impl r402::facilitator::Authorize for KeyPolicy {
    fn authorize(
        &self,
        parts: &axum::http::request::Parts,
        network: &r402::core::network::Network,
        _scheme: &r402::core::scheme::Scheme,
    ) -> Result<(), Denial> {
        let Some(caller) = parts.extensions.get::<Caller>() else {
            metrics::record_refusal(RefusalReason::Unauthorized);
            return Err(Denial::Forbidden("unauthenticated"));
        };
        let Caller::Key { index, retry_after } = caller else {
            return Ok(());
        };
        let Some(key) = self.0.inner.settings.keys.get(*index) else {
            metrics::record_refusal(RefusalReason::Unauthorized);
            return Err(Denial::Forbidden("unauthenticated"));
        };
        if !key.networks.iter().any(|pattern| pattern.matches(network)) {
            metrics::record_refusal(RefusalReason::ForbiddenNetwork);
            return Err(Denial::Forbidden("forbidden_network"));
        }
        if let Err(wait) = self.0.inner.keys.check(*index) {
            let _set_result = retry_after.set(wait);
            metrics::record_refusal(RefusalReason::RateLimitedKey);
            return Err(Denial::TooManyRequests("rate_limited"));
        }
        Ok(())
    }
}

impl Product {
    /// Creates the product HTTP contract over injected limiters.
    #[must_use]
    pub fn new(
        settings: HttpSettings,
        clients: Arc<dyn ClientLimiter>,
        keys: Arc<dyn KeyLimiter>,
    ) -> Self {
        Self {
            inner: Arc::new(ProductInner {
                settings,
                clients,
                keys,
            }),
        }
    }

    /// r402's authorisation hook: key scope, then the key limiter.
    #[must_use]
    pub fn authorize(&self) -> Arc<dyn r402::facilitator::Authorize> {
        Arc::new(KeyPolicy(self.clone()))
    }

    /// Wraps the x402 router and adds product routes, the fallback and CORS.
    pub fn router(&self, x402: axum::Router, ready: Arc<dyn ReadySource>) -> axum::Router {
        let x402 = x402.layer(axum::middleware::from_fn_with_state(self.clone(), protect));
        let readiness = ready;
        let mut app = axum::Router::new()
            .merge(x402)
            .route(
                "/healthz",
                axum::routing::get(|| async { axum::Json(serde_json::json!({"status":"ok"})) }),
            )
            .route(
                "/readyz",
                axum::routing::get(move || {
                    let readiness = Arc::<dyn ReadySource>::clone(&readiness);
                    async move {
                        let (status, body) = readiness.readiness().await;
                        (
                            StatusCode::from_u16(status.code())
                                .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                            axum::Json(body),
                        )
                    }
                }),
            )
            .fallback(|| async {
                (
                    StatusCode::NOT_FOUND,
                    axum::Json(serde_json::json!({"error":"not_found"})),
                )
            });
        if !self.inner.settings.cors_origins.is_empty() {
            let origins = self
                .inner
                .settings
                .cors_origins
                .iter()
                .filter_map(|origin| HeaderValue::from_str(origin).ok())
                .collect::<Vec<_>>();
            let allow_headers = vec![
                header::CONTENT_TYPE,
                header::AUTHORIZATION,
                axum::http::HeaderName::from_static("idempotency-key"),
            ];
            app = app.layer(
                CorsLayer::new()
                    .allow_origin(origins)
                    .allow_methods([Method::GET, Method::POST])
                    .allow_headers(allow_headers)
                    .allow_credentials(false),
            );
        }
        app
    }
}

async fn protect(
    State(product): State<Product>,
    connect: Option<axum::Extension<ClientAddr>>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let Some(operation) = operation(path) else {
        return refuse(
            "other",
            "none",
            StatusCode::NOT_FOUND,
            "not_found",
            None,
            None,
        );
    };
    let peer = connect.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |extension| extension.0.0);
    let client = client_prefix(request.headers(), peer, &product.inner.settings);
    if let Err(throttle) = enforce_prefix(&product, client).await {
        let error = if matches!(throttle.reason, RefusalReason::ClientsFull) {
            "clients_full"
        } else {
            "rate_limited"
        };
        return refuse(
            operation,
            "none",
            StatusCode::TOO_MANY_REQUESTS,
            error,
            throttle.retry_after,
            Some(throttle.reason),
        );
    }
    let Ok(caller) = authenticate_request(&product, request.headers()) else {
        return refuse(
            operation,
            "none",
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            None,
            Some(RefusalReason::Unauthorized),
        );
    };
    let key_id = caller.key_id(&product).to_owned();
    request.extensions_mut().insert(caller.clone());
    let span = tracing::info_span!("request", operation, key_id = key_id.clone());
    let mut response = next.run(request).instrument(span).await;
    if response.status() == StatusCode::TOO_MANY_REQUESTS
        && let Caller::Key { retry_after, .. } = caller
        && let Some(wait) = retry_after.get()
    {
        insert_retry_after(response.headers_mut(), *wait);
    }
    response
}

fn operation(path: &str) -> Option<&'static str> {
    match path {
        "/verify" => Some("verify"),
        "/settle" => Some("settle"),
        "/supported" => Some("supported"),
        _ => None,
    }
}

fn refuse(
    operation: &'static str,
    key_id: &str,
    status: StatusCode,
    error: &'static str,
    retry_after: Option<Duration>,
    reason: Option<RefusalReason>,
) -> Response {
    if let Some(reason) = reason {
        metrics::record_refusal(reason);
        tracing::info!(
            operation,
            key_id,
            status = status.as_u16(),
            reason = reason.as_str(),
            "request refused"
        );
    }
    let mut response = (status, axum::Json(serde_json::json!({"error": error}))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    if let Some(wait) = retry_after {
        insert_retry_after(response.headers_mut(), wait);
    }
    response
}

fn insert_retry_after(headers: &mut HeaderMap, wait: Duration) {
    let seconds = wait
        .as_secs()
        .saturating_add(u64::from(wait.subsec_nanos() > 0))
        .max(1);
    if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
        headers.insert(header::RETRY_AFTER, value);
    }
}

enum Authorization<'a> {
    Absent,
    Bearer(&'a str),
    Malformed,
}

fn authorization(headers: &HeaderMap) -> Authorization<'_> {
    let Some(value) = headers.get(header::AUTHORIZATION) else {
        return Authorization::Absent;
    };
    value
        .to_str()
        .ok()
        .and_then(parse_bearer)
        .map_or(Authorization::Malformed, Authorization::Bearer)
}

fn parse_bearer(value: &str) -> Option<&str> {
    value
        .strip_prefix("Bearer ")
        .filter(|token| !token.is_empty())
}

fn authenticate_request(product: &Product, headers: &HeaderMap) -> Result<Caller, ()> {
    match authorization(headers) {
        Authorization::Bearer(token) => authenticate(&product.inner.settings.keys, token)
            .map(|index| Caller::Key {
                index,
                retry_after: Arc::new(OnceLock::new()),
            })
            .ok_or(()),
        Authorization::Absent if product.inner.settings.anonymous => Ok(Caller::Anonymous),
        Authorization::Absent | Authorization::Malformed => Err(()),
    }
}

fn authenticate(keys: &[HttpKey], token: &str) -> Option<usize> {
    let digest = sha2::Sha256::digest(token.as_bytes());
    let mut selected = None;
    for (index, key) in keys.iter().enumerate() {
        if key.enabled && bool::from(digest.ct_eq(&key.sha256)) {
            selected = Some(index);
        }
    }
    selected
}

async fn enforce_prefix(product: &Product, client: IpAddr) -> Result<(), Throttle> {
    product.inner.clients.check(client).await
}

/// Computes the bounded client prefix from forwarding headers and the peer address.
#[must_use]
pub fn client_prefix(headers: &HeaderMap, peer: IpAddr, settings: &HttpSettings) -> IpAddr {
    let mut selected = peer;
    if settings.trusted_proxy_hops > 0
        && let Some(value) = headers
            .get("x-forwarded-for")
            .and_then(|value| value.to_str().ok())
    {
        let entries = value.split(',').map(str::trim).collect::<Vec<_>>();
        let hops = usize::try_from(settings.trusted_proxy_hops).unwrap_or(usize::MAX);
        if entries.len() >= hops
            && let Some(index) = entries.len().checked_sub(hops)
            && let Some(entry) = entries.get(index)
            && let Ok(ip) = entry.parse()
        {
            selected = ip;
        }
    }
    mask_ip(selected, settings.ip_prefix_v4, settings.ip_prefix_v6)
}

fn mask_ip(ip: IpAddr, v4_prefix: u8, v6_prefix: u8) -> IpAddr {
    match ip {
        IpAddr::V4(ip) => {
            let bits = u32::from(ip);
            let masked = if v4_prefix >= 32 {
                bits
            } else if v4_prefix == 0 {
                0
            } else {
                bits & (u32::MAX << (32 - v4_prefix))
            };
            IpAddr::V4(Ipv4Addr::from(masked))
        }
        IpAddr::V6(ip) => {
            let bits = u128::from(ip);
            let masked = if v6_prefix >= 128 {
                bits
            } else if v6_prefix == 0 {
                0
            } else {
                bits & (u128::MAX << (128 - v6_prefix))
            };
            IpAddr::V6(Ipv6Addr::from(masked))
        }
    }
}
