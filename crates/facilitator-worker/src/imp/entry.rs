//! The stateless entry Worker forwarding verify and settle calls.

use std::cell::RefCell;
use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::Request as AxumRequest;
use axum::response::{IntoResponse as _, Response as AxumResponse};
use facilitator_core::config::Config;
use facilitator_core::http::{
    ClientAddr, ClientLimiter, HttpSettings, KeyLimiter, Product, ReadySource, Throttle,
};
use facilitator_core::metrics::{self, MetricsObserver, RefusalReason};
use facilitator_core::ready::{Check, NetworkSnapshot, ReadyStatus, Snapshot};
use facilitator_core::{ready, rpc, signer, wiring};
use futures_util::StreamExt as _;
use futures_util::future::{Either, join_all, select};
use r402::core::ledger::MemoryLedger;
use r402::core::limits::MAX_JSON_BYTES;
use r402::core::settlement::SettlementLedger;
use r402::core::wire::{Message as _, PaymentRequest};
use tower::ServiceExt as _;
use worker::send::SendFuture;
use worker::{Context, Delay, Env, HttpRequest, Method, RateLimiter, RequestInit, Response, event};

use crate::imp::config::{WorkerSecretStore, load_config};
use crate::imp::observability;
use crate::imp::runtime::{EntrySpawn, JsClock, runtime};
use crate::imp::transport::FetchTransport;

static CLIENT_LIMITER_ERROR_LOGGED: AtomicBool = AtomicBool::new(false);

thread_local! {
    static CONFIG: RefCell<Option<Result<Config, String>>> = const { RefCell::new(None) };
    static SUPPORTED: RefCell<Option<Result<r402::facilitator::Facilitator, String>>> = const { RefCell::new(None) };
}

fn configuration(env: &Env) -> Result<Config, String> {
    CONFIG.with(|slot| {
        if slot.borrow().is_none() {
            let loaded = load_config(env);
            if let Err(error) = &loaded {
                worker::console_error!("configuration: {error}");
            }
            *slot.borrow_mut() = Some(loaded);
        }
        match slot.borrow().as_ref() {
            Some(Ok(config)) => Ok(config.clone()),
            Some(Err(error)) => Err(error.clone()),
            None => Err("configuration cache was not initialised".to_owned()),
        }
    })
}

fn build_supported(env: &Env) -> Result<r402::facilitator::Facilitator, String> {
    let config = configuration(env)?;
    let secrets = WorkerSecretStore::new(env);
    let signers = signer::load(&config, &secrets).map_err(|error| error.to_string())?;
    let endpoints = rpc::load(&config, &secrets).map_err(|error| error.to_string())?;
    let clock: Arc<dyn r402::core::time::Clock> = Arc::new(JsClock);
    let ledger: Arc<dyn SettlementLedger> = Arc::new(MemoryLedger::new(1, clock));
    let spawn: Arc<dyn r402::core::settle::Spawn> = Arc::new(EntrySpawn);
    let transport: Arc<dyn r402::transport::HttpTransport> = Arc::new(FetchTransport);
    let entropy: Arc<dyn r402::core::entropy::Entropy> = Arc::new(r402::core::entropy::OsEntropy);
    let sponsor = config.limits.svm.ata_sponsorship.as_ref().map(|_| {
        let budget: Arc<dyn r402::svm::sponsor::SponsorBudget> = Arc::new(NeverSponsor);
        budget
    });
    wiring::build(
        &config,
        &signers,
        endpoints,
        wiring::Services {
            runtime: runtime(spawn),
            transport,
            entropy,
            ledger,
            sponsor,
            observer: Arc::new(MetricsObserver),
        },
    )
    .map(|wired| wired.facilitator)
    .map_err(|error| error.to_string())
}

fn supported_facilitator(env: &Env) -> Result<r402::facilitator::Facilitator, String> {
    SUPPORTED.with(|slot| {
        if slot.borrow().is_none() {
            let built = build_supported(env);
            if let Err(error) = &built {
                worker::console_error!("configuration: {error}");
            }
            *slot.borrow_mut() = Some(built);
        }
        match slot.borrow().as_ref() {
            Some(Ok(facilitator)) => Ok(facilitator.clone()),
            Some(Err(error)) => Err(error.clone()),
            None => Err("supported engine cache was not initialised".to_owned()),
        }
    })
}

struct WorkerClients {
    limiter: Option<RateLimiter>,
}

impl WorkerClients {
    fn new(env: &Env) -> Self {
        Self {
            limiter: env.rate_limiter("CLIENT_LIMITER").ok(),
        }
    }

    fn deny(error: Option<worker::Error>) -> Throttle {
        if !CLIENT_LIMITER_ERROR_LOGGED.swap(true, Ordering::Relaxed) {
            match error {
                Some(error) => worker::console_error!("client rate limiter failed closed: {error}"),
                None => worker::console_error!(
                    "client rate limiter binding CLIENT_LIMITER is unavailable; failing closed"
                ),
            }
        }
        Throttle {
            reason: RefusalReason::RateLimitedIp,
            retry_after: None,
        }
    }
}

impl ClientLimiter for WorkerClients {
    fn check(&self, client: IpAddr) -> r402::core::BoxFuture<'_, Result<(), Throttle>> {
        Box::pin(SendFuture::new(async move {
            let Some(limiter) = &self.limiter else {
                return Err(Self::deny(None));
            };
            match limiter.limit(client.to_string()).await {
                Ok(outcome) if outcome.success => Ok(()),
                Ok(_) => Err(Throttle {
                    reason: RefusalReason::RateLimitedIp,
                    retry_after: None,
                }),
                Err(error) => Err(Self::deny(Some(error))),
            }
        }))
    }
}

struct NeverSponsor;

impl r402::svm::sponsor::SponsorBudget for NeverSponsor {
    fn charge<'a>(
        &'a self,
        _network: &'a r402::core::network::Network,
        _payer: &'a solana_address::Address,
        _accounts: usize,
    ) -> r402::core::BoxFuture<'a, Result<bool, r402::core::error::Fault>> {
        Box::pin(async {
            Err(r402::core::error::Fault::bare(
                r402::core::error::FaultKind::Ledger,
            ))
        })
    }
}

struct AllowKeys;

impl KeyLimiter for AllowKeys {
    fn check(&self, _key: usize) -> Result<(), Duration> {
        Ok(())
    }
}

fn configuration_response() -> worker::Result<Response> {
    crate::imp::config::configuration_response()
}

fn axum_configuration_response() -> AxumResponse {
    (
        http::StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(serde_json::json!({"error":"configuration"})),
    )
        .into_response()
}

fn axum_internal_response(error: &worker::Error) -> AxumResponse {
    worker::console_error!("entry forwarding failed: {error}");
    (
        http::StatusCode::INTERNAL_SERVER_ERROR,
        axum::Json(serde_json::json!({"error":"internal"})),
    )
        .into_response()
}

async fn capped_body(body: axum::body::Body, cap: usize) -> Result<Vec<u8>, worker::Error> {
    let mut stream = body.into_data_stream();
    let mut out = Vec::new();
    while out.len() < cap {
        let Some(piece) = stream.next().await else {
            break;
        };
        let piece = piece.map_err(|error| worker::Error::RustError(error.to_string()))?;
        let remaining = cap - out.len();
        if piece.len() <= remaining {
            out.extend_from_slice(&piece);
        } else if let Some(part) = piece.get(..remaining) {
            out.extend_from_slice(part);
            break;
        } else {
            break;
        }
    }
    Ok(out)
}

fn configured_network(config: &Config, bytes: &[u8]) -> Option<String> {
    let first = config.network.first()?.id.to_string();
    let decoded = PaymentRequest::from_json(bytes)
        .ok()
        .map(|request| request.payment_requirements.network.to_string())
        .filter(|network| {
            config
                .network
                .iter()
                .any(|candidate| candidate.id.to_string() == *network)
        });
    Some(decoded.unwrap_or(first))
}

fn copy_headers(
    request_headers: &http::HeaderMap,
    headers: &worker::Headers,
) -> worker::Result<()> {
    for name in ["authorization", "content-type"] {
        if let Some(value) = request_headers
            .get(name)
            .and_then(|value| value.to_str().ok())
        {
            headers.append(name, value)?;
        }
    }
    for value in &request_headers.get_all("idempotency-key") {
        if let Ok(value) = value.to_str() {
            headers.append("idempotency-key", value)?;
        }
    }
    Ok(())
}

async fn worker_to_axum(mut response: Response) -> worker::Result<AxumResponse> {
    let status = response.status_code();
    let headers = response.headers().entries().collect::<Vec<_>>();
    let bytes = SendFuture::new(async move { response.bytes().await }).await?;
    let mut converted = AxumResponse::new(axum::body::Body::from(bytes));
    if let Ok(status) = http::StatusCode::from_u16(status) {
        *converted.status_mut() = status;
    }
    for (name, value) in headers {
        if let (Ok(name), Ok(value)) = (
            http::header::HeaderName::from_bytes(name.as_bytes()),
            http::header::HeaderValue::from_str(&value),
        ) {
            converted.headers_mut().append(name, value);
        }
    }
    Ok(converted)
}

fn network_stub(
    env: &Env,
    config: &Config,
    network: &str,
) -> worker::Result<worker::durable::Stub> {
    let namespace = env.durable_object("NETWORK")?;
    let hint = config
        .network
        .iter()
        .find(|candidate| candidate.id.to_string() == network)
        .and_then(|candidate| candidate.location_hint.as_deref());
    hint.map_or_else(
        || namespace.get_by_name(network),
        |hint| namespace.get_by_name_with_location_hint(network, hint),
    )
}

async fn forward_result(
    env: Env,
    config: Config,
    path: &'static str,
    request: AxumRequest,
) -> worker::Result<AxumResponse> {
    let (parts, incoming_body) = request.into_parts();
    let bytes = capped_body(incoming_body, MAX_JSON_BYTES.saturating_add(1)).await?;
    let Some(network) = configured_network(&config, &bytes) else {
        return Ok(axum_configuration_response());
    };
    let headers = worker::Headers::new();
    copy_headers(&parts.headers, &headers)?;
    let body = js_sys::Uint8Array::from(bytes.as_slice());
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(body.into()));
    let forwarded =
        worker::Request::new_with_init(&format!("https://network-object{path}"), &init)?;
    let stub = network_stub(&env, &config, &network)?;
    let response = SendFuture::new(stub.fetch_with_request(forwarded)).await?;
    worker_to_axum(response).await
}

async fn forward(
    env: Env,
    config: Config,
    path: &'static str,
    request: AxumRequest,
) -> AxumResponse {
    match forward_result(env, config, path, request).await {
        Ok(response) => response,
        Err(error) => axum_internal_response(&error),
    }
}

async fn supported(env: Env, request_timeout: Duration, request: AxumRequest) -> AxumResponse {
    let Ok(facilitator) = supported_facilitator(&env) else {
        return axum_configuration_response();
    };
    let router = r402::facilitator::router(
        facilitator,
        r402::facilitator::RouterConfig {
            request_timeout,
            authorize: None,
        },
    );
    match router.oneshot(request).await {
        Ok(response) => response,
        Err(_error) => axum_configuration_response(),
    }
}

fn x402_router(env: &Env, config: &Config) -> axum::Router {
    let verify_env = env.clone();
    let verify_config = config.clone();
    let settle_env = env.clone();
    let settle_config = config.clone();
    let supported_env = env.clone();
    let request_timeout = config.server.request_timeout;
    axum::Router::new()
        .route(
            "/verify",
            axum::routing::post(move |request: AxumRequest| {
                let verify_env_once = verify_env.clone();
                let verify_config_once = verify_config.clone();
                SendFuture::new(async move {
                    forward(verify_env_once, verify_config_once, "/verify", request).await
                })
            }),
        )
        .route(
            "/settle",
            axum::routing::post(move |request: AxumRequest| {
                let settle_env_once = settle_env.clone();
                let settle_config_once = settle_config.clone();
                SendFuture::new(async move {
                    forward(settle_env_once, settle_config_once, "/settle", request).await
                })
            }),
        )
        .route(
            "/supported",
            axum::routing::get(move |request: AxumRequest| {
                let supported_env_once = supported_env.clone();
                SendFuture::new(async move {
                    supported(supported_env_once, request_timeout, request).await
                })
            }),
        )
}

const fn fallback_network(id: String) -> NetworkSnapshot {
    NetworkSnapshot {
        id,
        ready: false,
        chain: Check::Unreachable,
        endpoints: Vec::new(),
        signers: Vec::new(),
    }
}

async fn object_snapshot(
    env: Env,
    config: Config,
    network: String,
    timeout: Duration,
) -> Option<(Snapshot, bool, usize, usize)> {
    let mut init = RequestInit::new();
    init.with_method(Method::Get);
    let request =
        worker::Request::new_with_init("https://network-object/_facilitator/snapshot", &init)
            .ok()?;
    let stub = network_stub(&env, &config, &network).ok()?;
    let selected = SendFuture::new(async move {
        let fetch = stub.fetch_with_request(request);
        futures_util::pin_mut!(fetch);
        let delay = Delay::from(timeout);
        futures_util::pin_mut!(delay);
        match select(fetch, delay).await {
            Either::Left((result, _pending_delay)) => Some(result),
            Either::Right(((), _pending_fetch)) => None,
        }
    })
    .await;
    let Some(Ok(response)) = selected else {
        return None;
    };
    if response.status_code() != 200 {
        return None;
    }
    let answer_body: Option<serde_json::Value> = SendFuture::new(async move {
        let mut response = response;
        response.json().await.ok()
    })
    .await;
    let answer_body = answer_body?;
    let snapshot: Snapshot = serde_json::from_value(answer_body.get("snapshot")?.clone()).ok()?;
    let accepting = answer_body.get("accepting")?.as_bool()?;
    let in_flight = answer_body.get("in_flight")?;
    let verify = in_flight
        .get("verify")?
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())?;
    let settle = in_flight
        .get("settle")?
        .as_u64()
        .and_then(|count| usize::try_from(count).ok())?;
    Some((snapshot, accepting, verify, settle))
}

struct EntryReady {
    env: Env,
    config: Config,
    networks: Vec<String>,
    timeout: Duration,
}

impl EntryReady {
    async fn answer(&self) -> (ReadyStatus, serde_json::Value) {
        let calls = self.networks.iter().cloned().map(|network| {
            object_snapshot(self.env.clone(), self.config.clone(), network, self.timeout)
        });
        let answers = join_all(calls).await;
        let mut merged_networks = Vec::with_capacity(answers.len());
        let mut ledger = true;
        let mut accepting = true;
        let mut verify_in_flight = 0_usize;
        let mut settle_in_flight = 0_usize;
        for (network, answer) in self.networks.iter().zip(answers) {
            if let Some((snapshot, object_accepting, verify, settle)) = answer {
                ledger &= snapshot.ledger;
                accepting &= object_accepting;
                verify_in_flight = verify_in_flight.saturating_add(verify);
                settle_in_flight = settle_in_flight.saturating_add(settle);
                merged_networks.extend(snapshot.networks);
            } else {
                ledger = false;
                accepting = false;
                merged_networks.push(fallback_network(network.clone()));
            }
        }
        metrics::set_in_flight(r402::facilitator::Operation::Verify, verify_in_flight);
        metrics::set_in_flight(r402::facilitator::Operation::Settle, settle_in_flight);
        let merged = Snapshot {
            ledger,
            networks: merged_networks,
        };
        ready::status(&merged, false, accepting)
    }
}

impl ReadySource for EntryReady {
    fn readiness(&self) -> r402::core::BoxFuture<'_, (ReadyStatus, serde_json::Value)> {
        let this = Self {
            env: self.env.clone(),
            config: self.config.clone(),
            networks: self.networks.clone(),
            timeout: self.timeout,
        };
        Box::pin(SendFuture::new(async move { this.answer().await }))
    }
}

fn build_router(env: &Env, config: &Config) -> axum::Router {
    let settings = HttpSettings::from(config);
    let product = Product::new(
        settings,
        Arc::new(WorkerClients::new(env)),
        Arc::new(AllowKeys),
    );
    let x402 = x402_router(env, config);
    let ready = Arc::new(EntryReady {
        env: env.clone(),
        config: config.clone(),
        networks: config
            .network
            .iter()
            .map(|network| network.id.to_string())
            .collect(),
        timeout: config.server.request_timeout,
    });
    product.router(x402, ready)
}

fn client_address(headers: &http::HeaderMap) -> IpAddr {
    headers
        .get("cf-connecting-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse().ok())
        .unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
}

/// The stateless entry point of the Workers edition.
///
/// # Errors
///
/// Returns a worker error when configuration, routing, or response construction fails.
#[event(fetch)]
pub(crate) async fn entry(req: HttpRequest, env: Env, _ctx: Context) -> worker::Result<Response> {
    observability::initialise(&env);
    let Ok(config) = configuration(&env) else {
        return configuration_response();
    };
    let router = build_router(&env, &config);
    let (parts, body) = req.into_parts();
    let peer = client_address(&parts.headers);
    let mut routed = http::Request::from_parts(parts, axum::body::Body::new(body));
    routed.extensions_mut().insert(ClientAddr(peer));
    let response = router
        .oneshot(routed)
        .await
        .map_err(|error| worker::Error::RustError(format!("router failed: {error}")))?;
    worker::response_to_wasm(response).map(Response::from)
}
