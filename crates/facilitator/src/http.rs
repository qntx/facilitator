//! Product HTTP routing, authentication, limits, CORS and request telemetry.

use std::collections::BTreeSet;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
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
    /// Whether bearer authentication is required.
    pub auth_required: bool,
    /// Whether anonymous access is allowed when authentication is not required.
    pub allow_anonymous: bool,
    /// Configured authentication keys.
    pub keys: Vec<HttpKey>,
    /// Per-client-prefix requests per minute.
    pub ip_rate: NonZeroU32,
    /// IPv4 prefix length.
    pub ip_prefix_v4: u8,
    /// IPv6 prefix length.
    pub ip_prefix_v6: u8,
    /// Maximum tracked client prefixes.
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
            auth_required: config.auth.required,
            allow_anonymous: config.auth.allow_anonymous,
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
    seen_prefixes: Mutex<BTreeSet<IpAddr>>,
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
        seen_prefixes: Mutex::new(BTreeSet::new()),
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

#[allow(
    clippy::too_many_lines,
    reason = "the middleware order is security-sensitive and kept linear"
)]
async fn protect(
    State(state): State<Arc<HttpInner>>,
    connect: Option<axum::Extension<ConnectInfo<SocketAddr>>>,
    request: Request,
    next: Next,
) -> Response {
    let started = Instant::now();
    let path = request.uri().path();
    let operation = match path {
        "/verify" => "verify",
        "/settle" => "settle",
        "/supported" => "supported",
        _ => {
            return complete(
                operation_label(path),
                "other",
                "other",
                "none",
                refusal(StatusCode::NOT_FOUND, "not_found", None, None),
                started,
            );
        }
    };
    let peer = connect.map_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED), |extension| {
        extension.0.0.ip()
    });
    let client = client_prefix(request.headers(), peer, &state.settings);
    if let Err(denial) = check_prefix(&state, client) {
        let (error, reason, wait) = match denial {
            PrefixDeny::RateLimited(wait) => ("rate_limited", RefusalReason::RateLimitedIp, wait),
            PrefixDeny::ClientsFull => (
                "clients_full",
                RefusalReason::ClientsFull,
                Duration::from_secs(1),
            ),
        };
        return refuse(
            operation,
            "other",
            "other",
            "none",
            StatusCode::TOO_MANY_REQUESTS,
            error,
            reason,
            Some(wait),
            started,
        );
    }
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_bearer);
    let authenticated = match authorization {
        Some(token) => authenticate(&state.keys, token),
        None if !state.settings.auth_required && state.settings.allow_anonymous => Some(usize::MAX),
        None => None,
    };
    let Some(key_index) = authenticated else {
        return refuse(
            operation,
            "other",
            "other",
            "none",
            StatusCode::UNAUTHORIZED,
            "unauthorized",
            RefusalReason::Unauthorized,
            None,
            started,
        );
    };
    let (key_id, key_state) = if key_index == usize::MAX {
        ("anonymous", None)
    } else {
        let key = state.keys.get(key_index);
        (key.map_or("none", |key| key.key.id.as_str()), key)
    };
    if let Some(key) = key_state
        && let Err(negative) = key.limiter.check()
    {
        let clock = governor::clock::DefaultClock::default();
        let wait = negative.wait_time_from(clock.now());
        return refuse(
            operation,
            "other",
            "other",
            key_id,
            StatusCode::TOO_MANY_REQUESTS,
            "rate_limited",
            RefusalReason::RateLimitedKey,
            Some(wait),
            started,
        );
    }
    let (parts, body) = request.into_parts();
    let Ok(bytes) = to_bytes(body, state.settings.max_body_bytes).await else {
        return refuse(
            operation,
            "other",
            "other",
            key_id,
            StatusCode::PAYLOAD_TOO_LARGE,
            "payload_too_large",
            RefusalReason::PayloadTooLarge,
            None,
            started,
        );
    };
    let mut network_label = "other".to_owned();
    let mut scheme_label = "other";
    if matches!(operation, "verify" | "settle")
        && let Ok(decoded) = PaymentRequest::from_json(&bytes)
    {
        let network = decoded.payment_requirements.network;
        network_label =
            metrics::network_label(&state.settings.networks, &network.to_string()).to_owned();
        scheme_label = metrics::scheme_label(&decoded.payment_requirements.scheme.to_string());
        if key_index != usize::MAX
            && let Some(key) = key_state
            && !key
                .key
                .networks
                .iter()
                .any(|pattern| pattern.matches(&network))
        {
            return refuse(
                operation,
                &network_label,
                scheme_label,
                key_id,
                StatusCode::FORBIDDEN,
                "forbidden_network",
                RefusalReason::ForbiddenNetwork,
                None,
                started,
            );
        }
    }
    let rebuilt = Request::from_parts(parts, Body::from(bytes));
    let response = next.run(rebuilt).await;
    complete(
        operation,
        &network_label,
        scheme_label,
        key_id,
        response,
        started,
    )
}

fn parse_bearer(value: &str) -> Option<&str> {
    value
        .strip_prefix("Bearer ")
        .filter(|token| !token.is_empty())
}

fn authenticate(keys: &[KeyState], token: &str) -> Option<usize> {
    let digest = sha2::Sha256::digest(token.as_bytes());
    let mut selected = usize::MAX;
    for (index, key) in keys.iter().enumerate() {
        if key.key.enabled {
            let choice = digest.ct_eq(&key.key.sha256);
            if bool::from(choice) {
                selected = index;
            }
        }
    }
    (selected != usize::MAX).then_some(selected)
}

enum PrefixDeny {
    RateLimited(Duration),
    ClientsFull,
}

fn check_prefix(state: &HttpInner, client: IpAddr) -> Result<(), PrefixDeny> {
    let mut seen = state
        .seen_prefixes
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let unseen = !seen.contains(&client);
    if unseen && state.prefix_limiter.len() >= state.settings.max_clients {
        state.prefix_limiter.retain_recent();
        seen.clear();
        if state.prefix_limiter.len() >= state.settings.max_clients {
            return Err(PrefixDeny::ClientsFull);
        }
    }
    if unseen {
        seen.insert(client);
    }
    drop(seen);
    state.prefix_limiter.check_key(&client).map_err(|negative| {
        let clock = governor::clock::DefaultClock::default();
        PrefixDeny::RateLimited(negative.wait_time_from(clock.now()))
    })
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

fn refusal(
    status: StatusCode,
    error: &str,
    retry_after: Option<Duration>,
    reason: Option<RefusalReason>,
) -> Response {
    if let Some(reason) = reason {
        ::metrics::counter!(metrics::REFUSALS_TOTAL, "reason" => reason.as_str()).increment(1);
    }
    let mut response = (status, axum::Json(serde_json::json!({"error":error}))).into_response();
    if status == StatusCode::UNAUTHORIZED {
        response
            .headers_mut()
            .insert(header::WWW_AUTHENTICATE, HeaderValue::from_static("Bearer"));
    }
    if let Some(wait) = retry_after {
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

#[allow(
    clippy::too_many_arguments,
    reason = "refusal construction needs the request telemetry context"
)]
fn refuse(
    operation: &str,
    network: &str,
    scheme: &str,
    key_id: &str,
    status: StatusCode,
    error: &str,
    reason: RefusalReason,
    retry_after: Option<Duration>,
    started: Instant,
) -> Response {
    let response = refusal(status, error, retry_after, Some(reason));
    complete(operation, network, scheme, key_id, response, started)
}

fn operation_label(path: &str) -> &'static str {
    match path {
        "/verify" => "verify",
        "/settle" => "settle",
        "/supported" => "supported",
        _ => "other",
    }
}

fn complete(
    operation: &str,
    network: &str,
    scheme: &str,
    key_id: &str,
    response: Response,
    started: Instant,
) -> Response {
    let status = response.status().as_u16();
    let status_label = metrics::status_label(status);
    let duration = started.elapsed();
    ::metrics::counter!(
        metrics::REQUESTS_TOTAL,
        "operation" => operation.to_owned(),
        "network" => network.to_owned(),
        "scheme" => scheme.to_owned(),
        "status" => status_label
    )
    .increment(1);
    ::metrics::histogram!(metrics::REQUEST_DURATION_SECONDS, "operation" => operation.to_owned())
        .record(duration.as_secs_f64());
    tracing::info!(
        operation,
        network,
        scheme,
        key_id,
        status,
        duration_ms = duration.as_millis(),
        "request"
    );
    response
}
