//! The stateless entry Worker forwarding verify and settle calls.

use std::cell::RefCell;

use facilitator_core::config::Config;
use futures_util::StreamExt as _;
use r402::core::limits::MAX_JSON_BYTES;
use r402::core::wire::{Message as _, PaymentRequest};
use worker::{Context, Env, HttpRequest, Method, RequestInit, Response, event};

use crate::imp::config::load_config;

thread_local! {
    static CONFIG: RefCell<Option<Result<Config, String>>> = const { RefCell::new(None) };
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

fn json(value: &serde_json::Value) -> worker::Result<Response> {
    Response::from_json(value)
}

fn not_found() -> worker::Result<Response> {
    let body = serde_json::json!({"error":"not_found"});
    let mut response = Response::from_json(&body)?;
    response = response.with_status(404);
    Ok(response)
}

fn configuration_response() -> worker::Result<Response> {
    let body = serde_json::json!({"error":"configuration"});
    let response = Response::from_json(&body)?;
    Ok(response.with_status(500))
}

async fn capped_body(body: worker::Body, cap: usize) -> Result<Vec<u8>, worker::Error> {
    let mut body = body;
    let mut out = Vec::new();
    while out.len() < cap {
        let Some(piece) = body.next().await else {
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

fn copy_headers(request: &HttpRequest, headers: &worker::Headers) -> worker::Result<()> {
    for name in ["authorization", "content-type"] {
        if let Some(value) = request
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
        {
            headers.append(name, value)?;
        }
    }
    for value in &request.headers().get_all("idempotency-key") {
        if let Ok(value) = value.to_str() {
            headers.append("idempotency-key", value)?;
        }
    }
    Ok(())
}

async fn forward(mut request: HttpRequest, env: &Env, path: &str) -> worker::Result<Response> {
    let Ok(config) = configuration(env) else {
        return configuration_response();
    };
    let bytes = capped_body(
        std::mem::replace(request.body_mut(), worker::Body::empty()),
        MAX_JSON_BYTES.saturating_add(1),
    )
    .await?;
    let Some(network) = configured_network(&config, &bytes) else {
        return configuration_response();
    };
    let headers = worker::Headers::new();
    copy_headers(&request, &headers)?;
    let body = js_sys::Uint8Array::from(bytes.as_slice());
    let mut init = RequestInit::new();
    init.with_method(Method::Post);
    init.with_headers(headers);
    init.with_body(Some(body.into()));
    let forwarded =
        worker::Request::new_with_init(&format!("https://network-object{path}"), &init)?;
    let namespace = env.durable_object("NETWORK")?;
    let stub = namespace.id_from_name(&network)?.get_stub()?;
    worker::send::SendFuture::new(stub.fetch_with_request(forwarded)).await
}

/// The stateless entry point of the Workers edition.
///
/// # Errors
///
/// Returns a worker error when configuration, forwarding, or response construction fails.
#[event(fetch)]
pub(crate) async fn entry(req: HttpRequest, env: Env, _ctx: Context) -> worker::Result<Response> {
    let path = req.uri().path().to_owned();
    match (req.method().clone(), path.as_str()) {
        (http::Method::GET, "/healthz") => json(&serde_json::json!({"status":"ok"})),
        (http::Method::POST, "/verify" | "/settle") => forward(req, &env, &path).await,
        _ => not_found(),
    }
}
