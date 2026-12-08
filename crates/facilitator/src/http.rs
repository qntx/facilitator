//! Product HTTP routing, authentication, limits, CORS and request telemetry.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::extract::connect_info::ConnectInfo;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use governor::clock::Clock;
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota, RateLimiter};
use r402::core::network::NetworkPattern;
use r402::core::wire::{Message, PaymentRequest};
use r402::facilitator::Facilitator;
use sha2::Digest;
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tower_http::cors::CorsLayer;

use crate::config::{AuthKey, Config};
use crate::metrics::{self, RefusalReason};
use crate::ready::{self, Snapshot};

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
    /// Maximum buffered request body bytes.
    pub max_body_bytes: usize,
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
    /// Configured network ids used for metric label closure.
    pub networks: BTreeSet<String>,
}

impl From<&Config> for HttpSettings {
    fn from(config: &Config) -> Self {
        Self {
            request_timeout: config.server.request_timeout,
            max_body_bytes: usize::try_from(config.server.max_body_bytes.get())
                .unwrap_or(usize::MAX),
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
            networks: config
                .network
                .iter()
                .map(|network| network.id.to_string())
                .collect(),
        }
    }
}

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

struct KeyState {
    key: HttpKey,
    limiter: DefaultDirectRateLimiter,
}

struct HttpInner {
    settings: HttpSettings,
    prefix_limiter: DefaultKeyedRateLimiter<IpAddr>,
    keys: Vec<KeyState>,
}

/// Builds the product HTTP router.
pub fn router(
    facilitator: Facilitator,
    settings: HttpSettings,
    ready: ReadyHandle,
) -> axum::Router {
    let inner = Arc::new(HttpInner {
        prefix_limiter: RateLimiter::keyed(Quota::per_minute(settings.ip_rate)),
        keys: settings
            .keys
            .iter()
            .map(|key| KeyState {
                key: key.clone(),
                limiter: RateLimiter::direct(Quota::per_minute(key.rate)),
            })
            .collect(),
        settings,
    });
    let x402 = r402::facilitator::router(
        facilitator.clone(),
        r402::facilitator::RouterConfig {
            request_timeout: inner.settings.request_timeout,
        },
    )
    .layer(axum::middleware::from_fn_with_state(
        Arc::clone(&inner),
        protect,
    ));
    let readiness = ready;
    let ready_engine = facilitator;
    let mut app = axum::Router::new()
        .merge(x402)
        .route(
            "/healthz",
            axum::routing::get(|| async { axum::Json(serde_json::json!({"status":"ok"})) }),
        )
        .route(
            "/readyz",
            axum::routing::get(move || {
                let readiness = readiness.clone();
                let ready_engine = ready_engine.clone();
                async move {
                    let snapshot = readiness.snapshot();
                    let (status, body) =
                        ready::status(&snapshot, readiness.draining(), ready_engine.is_accepting());
                    (
                        StatusCode::from_u16(status.code())
                            .unwrap_or(StatusCode::SERVICE_UNAVAILABLE),
                        axum::Json(body),
                    )
                }
            }),
        );
    if !inner.settings.cors_origins.is_empty() {
        let origins = inner
            .settings
            .cors_origins
            .iter()
            .filter_map(|origin| HeaderValue::from_str(origin).ok())
            .collect::<Vec<_>>();
        let mut allow_headers = r402::http::ALLOW_HEADERS.to_vec();
        allow_headers.push(header::AUTHORIZATION);
        allow_headers.push(axum::http::HeaderName::from_static("idempotency-key"));
        app = app.layer(
            CorsLayer::new()
                .allow_origin(origins)
                .allow_methods([Method::GET, Method::POST])
                .allow_headers(allow_headers)
                .expose_headers(r402::http::EXPOSE_HEADERS.to_vec())
                .allow_credentials(false),
        );
    }
    app
}

async fn protect(
    State(state): State<Arc<HttpInner>>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path();
    let Some(operation) = operation(path) else {
        let telemetry = RequestTelemetry::new("other", started);
        return telemetry.refuse(Refusal::not_found());
    };
    let mut telemetry = RequestTelemetry::new(operation, started);
    let peer = connect.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |extension| {
        extension.0.0.ip()
    });
    let client = client_prefix(request.headers(), peer, &state.settings);
    if let Err(refusal) = enforce_prefix(&state, client) {
        return telemetry.refuse(refusal);
    }
    let caller = match authenticate_request(&state, request.headers()) {
        Ok(caller) => caller,
        Err(refusal) => return telemetry.refuse(refusal),
    };
    telemetry.key_id = caller.key_id().to_owned();
    if let Err(refusal) = enforce_key_rate(&caller) {
        return telemetry.refuse(refusal);
    }
    let (parts, bytes) = match read_body(request, state.settings.max_body_bytes).await {
        Ok(body) => body,
        Err(refusal) => return telemetry.refuse(refusal),
    };
    if let Err(refusal) = authorize_payment(&state, &caller, &bytes, &mut telemetry) {
        return telemetry.refuse(refusal);
    }
    let rebuilt = Request::from_parts(parts, Body::from(bytes));
    let response = next.run(rebuilt).await;
    telemetry.complete(response)
}

fn operation(path: &str) -> Option<&'static str> {
    match path {
        "/verify" => Some("verify"),
        "/settle" => Some("settle"),
        "/supported" => Some("supported"),
        _ => None,
    }
}

enum Caller<'a> {
    Key(&'a KeyState),
    Anonymous,
}

impl Caller<'_> {
    const fn key_id(&self) -> &str {
        match self {
            Self::Key(key) => key.key.id.as_str(),
            Self::Anonymous => "anonymous",
        }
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

fn authenticate_request<'a>(
    state: &'a HttpInner,
    headers: &HeaderMap,
) -> Result<Caller<'a>, Refusal> {
    match authorization(headers) {
        Authorization::Bearer(token) => authenticate(&state.keys, token)
            .map(Caller::Key)
            .ok_or_else(Refusal::unauthorized),
        Authorization::Absent if state.settings.anonymous => Ok(Caller::Anonymous),
        Authorization::Absent | Authorization::Malformed => Err(Refusal::unauthorized()),
    }
}

fn authenticate<'a>(keys: &'a [KeyState], token: &str) -> Option<&'a KeyState> {
    let digest = sha2::Sha256::digest(token.as_bytes());
    let mut selected = None;
    for key in keys {
        if key.key.enabled && bool::from(digest.ct_eq(&key.key.sha256)) {
            selected = Some(key);
        }
    }
    selected
}

fn enforce_key_rate(caller: &Caller<'_>) -> Result<(), Refusal> {
    let Caller::Key(key) = caller else {
        return Ok(());
    };
    key.limiter.check().map_err(|negative| {
        let clock = governor::clock::DefaultClock::default();
        Refusal::rate_limited(
            negative.wait_time_from(clock.now()),
            RefusalReason::RateLimitedKey,
        )
    })
}

fn enforce_prefix(state: &HttpInner, client: IpAddr) -> Result<(), Refusal> {
    if state.prefix_limiter.len() >= state.settings.max_clients {
        state.prefix_limiter.retain_recent();
        if state.prefix_limiter.len() >= state.settings.max_clients {
            return Err(Refusal::clients_full());
        }
    }
    state.prefix_limiter.check_key(&client).map_err(|negative| {
        let clock = governor::clock::DefaultClock::default();
        Refusal::rate_limited(
            negative.wait_time_from(clock.now()),
            RefusalReason::RateLimitedIp,
        )
    })
}

async fn read_body(
    request: Request,
    limit: usize,
) -> Result<(axum::http::request::Parts, axum::body::Bytes), Refusal> {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, limit)
        .await
        .map_err(|_| Refusal::payload_too_large())?;
    Ok((parts, bytes))
}

fn authorize_payment(
    state: &HttpInner,
    caller: &Caller<'_>,
    bytes: &[u8],
    telemetry: &mut RequestTelemetry,
) -> Result<(), Refusal> {
    if !matches!(telemetry.operation, "verify" | "settle") {
        return Ok(());
    }
    let Ok(decoded) = PaymentRequest::from_json(bytes) else {
        return Ok(());
    };
    let network = decoded.payment_requirements.network;
    metrics::network_label(&state.settings.networks, &network.to_string())
        .clone_into(&mut telemetry.network);
    telemetry.scheme = metrics::scheme_label(&decoded.payment_requirements.scheme.to_string());
    if let Caller::Key(key) = caller
        && !key
            .key
            .networks
            .iter()
            .any(|pattern| pattern.matches(&network))
    {
        return Err(Refusal::forbidden_network());
    }
    Ok(())
}

fn client_prefix(headers: &HeaderMap, peer: IpAddr, settings: &HttpSettings) -> IpAddr {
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
            } else {
                bits & (u32::MAX << (32 - v4_prefix))
            };
            IpAddr::V4(Ipv4Addr::from(masked))
        }
        IpAddr::V6(ip) => {
            let bits = u128::from(ip);
            let masked = if v6_prefix >= 128 {
                bits
            } else {
                bits & (u128::MAX << (128 - v6_prefix))
            };
            IpAddr::V6(Ipv6Addr::from(masked))
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Refusal {
    status: StatusCode,
    error: &'static str,
    reason: Option<RefusalReason>,
    retry_after: Option<Duration>,
}

impl Refusal {
    const fn not_found() -> Self {
        Self {
            status: StatusCode::NOT_FOUND,
            error: "not_found",
            reason: None,
            retry_after: None,
        }
    }

    const fn unauthorized() -> Self {
        Self {
            status: StatusCode::UNAUTHORIZED,
            error: "unauthorized",
            reason: Some(RefusalReason::Unauthorized),
            retry_after: None,
        }
    }

    const fn forbidden_network() -> Self {
        Self {
            status: StatusCode::FORBIDDEN,
            error: "forbidden_network",
            reason: Some(RefusalReason::ForbiddenNetwork),
            retry_after: None,
        }
    }

    const fn payload_too_large() -> Self {
        Self {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            error: "payload_too_large",
            reason: Some(RefusalReason::PayloadTooLarge),
            retry_after: None,
        }
    }

    const fn rate_limited(retry_after: Duration, reason: RefusalReason) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: "rate_limited",
            reason: Some(reason),
            retry_after: Some(retry_after),
        }
    }

    const fn clients_full() -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            error: "clients_full",
            reason: Some(RefusalReason::ClientsFull),
            retry_after: Some(Duration::from_secs(1)),
        }
    }

    fn response(self) -> Response {
        let mut response = (
            self.status,
            axum::Json(serde_json::json!({"error": self.error})),
        )
            .into_response();
        if self.status == StatusCode::UNAUTHORIZED {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
        }
        if let Some(wait) = self.retry_after {
            let seconds = wait
                .as_secs()
                .saturating_add(u64::from(wait.subsec_nanos() > 0))
                .max(1);
            if let Ok(value) = HeaderValue::from_str(&seconds.to_string()) {
                response.headers_mut().insert(header::RETRY_AFTER, value);
            }
        }
        response
    }
}

struct RequestTelemetry {
    operation: &'static str,
    network: String,
    scheme: &'static str,
    key_id: String,
    started: Instant,
}

impl RequestTelemetry {
    fn new(operation: &'static str, started: Instant) -> Self {
        Self {
            operation,
            network: "other".to_owned(),
            scheme: "other",
            key_id: "none".to_owned(),
            started,
        }
    }

    fn refuse(&self, refusal: Refusal) -> Response {
        if let Some(reason) = refusal.reason {
            ::metrics::counter!(metrics::REFUSALS_TOTAL, "reason" => reason.as_str()).increment(1);
        }
        self.complete(refusal.response())
    }

    fn complete(&self, response: Response) -> Response {
        let status = response.status().as_u16();
        let status_label = metrics::status_label(status);
        let duration = self.started.elapsed();
        ::metrics::counter!(
            metrics::REQUESTS_TOTAL,
            "operation" => self.operation.to_owned(),
            "network" => self.network.clone(),
            "scheme" => self.scheme.to_owned(),
            "status" => status_label
        )
        .increment(1);
        ::metrics::histogram!(
            metrics::REQUEST_DURATION_SECONDS,
            "operation" => self.operation.to_owned()
        )
        .record(duration.as_secs_f64());
        tracing::info!(
            operation = self.operation,
            network = self.network.as_str(),
            scheme = self.scheme,
            key_id = self.key_id.as_str(),
            status,
            duration_ms = duration.as_millis(),
            "request"
        );
        response
    }
}
