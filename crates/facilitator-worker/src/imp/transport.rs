use std::time::Duration;

use futures_channel::oneshot;
use js_sys::{Reflect, Uint8Array};
use r402::transport::{HttpTransport, Request, Response, TransportError, TransportErrorKind};
use wasm_bindgen::JsCast as _;
use wasm_bindgen::JsValue;
use wasm_bindgen_futures::{JsFuture, spawn_local};
use web_sys::{AbortSignal, Headers, ReadableStreamDefaultReader, RequestInit};

#[cfg(feature = "ledger-contract")]
use std::cell::RefCell;

#[cfg(feature = "ledger-contract")]
thread_local! {
    static FETCH_ERROR_SHAPES: RefCell<Vec<FetchErrorShape>> = const { RefCell::new(Vec::new()) };
}

/// The JavaScript shape of one fetch failure, recorded only by the
/// feature-gated contract host.
#[cfg(feature = "ledger-contract")]
#[derive(Clone, Debug, serde::Serialize)]
pub(crate) struct FetchErrorShape {
    /// JavaScript error `name`.
    pub name: Option<String>,
    /// JavaScript error `message`.
    pub message: Option<String>,
    /// Numeric or string `code`, including a nested cause code.
    pub code: Option<String>,
}

#[cfg(feature = "ledger-contract")]
fn scalar_text(value: &JsValue) -> Option<String> {
    value
        .as_string()
        .or_else(|| value.as_f64().map(|number| number.to_string()))
}

#[cfg(feature = "ledger-contract")]
fn record_error_shape(error: &JsValue) {
    let cause = js_property(error, "cause");
    let shape = FetchErrorShape {
        name: scalar_text(&js_property(error, "name")),
        message: scalar_text(&js_property(error, "message")).or_else(|| scalar_text(error)),
        code: scalar_text(&js_property(error, "code"))
            .or_else(|| scalar_text(&js_property(&cause, "code"))),
    };
    FETCH_ERROR_SHAPES.with_borrow_mut(|shapes| shapes.push(shape));
}

/// Takes the fetch error shapes recorded since the last call.
#[cfg(feature = "ledger-contract")]
pub(crate) fn take_fetch_error_shapes() -> Vec<FetchErrorShape> {
    FETCH_ERROR_SHAPES.with_borrow_mut(std::mem::take)
}

use worker::send::{SendFuture, SendWrapper};

fn js_string(value: &JsValue) -> Option<String> {
    value.as_string()
}

fn js_property(value: &JsValue, name: &str) -> JsValue {
    Reflect::get(value, &JsValue::from_str(name)).unwrap_or(JsValue::UNDEFINED)
}

fn classify_js_error(error: &JsValue) -> TransportErrorKind {
    let name = js_string(&js_property(error, "name")).unwrap_or_default();
    if name == "TimeoutError" {
        TransportErrorKind::Timeout
    } else {
        TransportErrorKind::Other
    }
}

fn transport_js_error(error: &JsValue) -> TransportError {
    #[cfg(feature = "ledger-contract")]
    record_error_shape(error);
    TransportError::new(classify_js_error(error))
}

fn u64_limit(max_response_bytes: usize) -> u64 {
    u64::try_from(max_response_bytes).unwrap_or(u64::MAX)
}

async fn fetch_exchange(
    url: r402::transport::Url,
    json_body: Option<Vec<u8>>,
    headers: Vec<(&'static str, String)>,
    timeout: Duration,
    max_response_bytes: usize,
) -> Result<Response, TransportError> {
    let request_headers =
        Headers::new().map_err(|_| TransportError::new(TransportErrorKind::Other))?;
    if json_body.is_some() {
        request_headers
            .append("content-type", "application/json")
            .map_err(|_| TransportError::new(TransportErrorKind::Other))?;
    }
    for (name, value) in &headers {
        request_headers
            .append(name, value)
            .map_err(|_| TransportError::new(TransportErrorKind::Other))?;
    }
    let init = RequestInit::new();
    init.set_method(if json_body.is_some() { "POST" } else { "GET" });
    init.set_headers_headers(&request_headers);
    init.set_signal(Some(&AbortSignal::timeout_with_f64(
        timeout.as_secs_f64() * 1000.0,
    )));
    let body_array = json_body.as_deref().map(Uint8Array::from);
    if let Some(body_array) = &body_array {
        init.set_body_opt_u8_array(Some(body_array));
    }
    let request = web_sys::Request::new_with_str_and_init(url.as_str(), &init)
        .map_err(|error| transport_js_error(&error))?;
    let scope: web_sys::WorkerGlobalScope = js_sys::global().unchecked_into();
    let response = SendFuture::new(JsFuture::from(scope.fetch_with_request(&request)))
        .await
        .map_err(|error| transport_js_error(&error))?;
    let response: web_sys::Response = response
        .dyn_into()
        .map_err(|_| TransportError::new(TransportErrorKind::Other))?;
    let status = response.status();
    if let Ok(Some(length)) = response.headers().get("content-length")
        && length
            .parse::<u64>()
            .is_ok_and(|length| length > u64_limit(max_response_bytes))
    {
        if let Some(stream) = response.body() {
            drop(stream.cancel());
        }
        return Err(TransportError::new(TransportErrorKind::TooLarge).with_status(status));
    }
    let mut body = Vec::new();
    if let Some(stream) = response.body() {
        let reader = SendWrapper::new(
            ReadableStreamDefaultReader::new(&stream)
                .map_err(|error| transport_js_error(&error).with_status(status))?,
        );
        loop {
            let piece = SendFuture::new(JsFuture::from(reader.read()))
                .await
                .map_err(|error| transport_js_error(&error).with_status(status))?;
            if js_property(&piece, "done").is_truthy() {
                break;
            }
            let value = js_property(&piece, "value");
            if value.is_undefined() || value.is_null() {
                continue;
            }
            let array: Uint8Array = value
                .dyn_into()
                .map_err(|_| TransportError::new(TransportErrorKind::Other).with_status(status))?;
            let bytes = array.to_vec();
            if body.len().saturating_add(bytes.len()) > max_response_bytes {
                drop(reader.cancel());
                reader.release_lock();
                return Err(TransportError::new(TransportErrorKind::TooLarge).with_status(status));
            }
            body.extend_from_slice(&bytes);
        }
        reader.release_lock();
    }
    Ok(Response { status, body })
}

/// A fetch-based [`HttpTransport`] for workerd.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FetchTransport;

impl HttpTransport for FetchTransport {
    fn send<'a>(
        &'a self,
        request: Request<'a>,
    ) -> r402::core::BoxFuture<'a, Result<Response, TransportError>> {
        let url = request.url.clone();
        let json_body = request.json_body.map(<[u8]>::to_vec);
        let headers = request
            .headers
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect::<Vec<_>>();
        let timeout = request.timeout;
        let max_response_bytes = request.max_response_bytes;
        let (sender, receiver) = oneshot::channel();
        spawn_local(async move {
            let result = fetch_exchange(url, json_body, headers, timeout, max_response_bytes).await;
            drop(sender.send(result));
        });
        Box::pin(async move {
            receiver
                .await
                .unwrap_or_else(|_| Err(TransportError::new(TransportErrorKind::Other)))
        })
    }
}
