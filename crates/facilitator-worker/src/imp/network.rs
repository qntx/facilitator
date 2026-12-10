//! The SQLite-backed Durable Object serving one configured network.

use std::cell::{Cell, RefCell};
use std::net::{IpAddr, Ipv4Addr};
use std::rc::Rc;
use std::sync::Arc;

use facilitator_core::config::{Config, Family, Ledger};
use facilitator_core::http::{
    ClientAddr, ClientLimiter, HttpSettings, KeyLimiter, Product, ReadySource,
};
use facilitator_core::metrics::{self, LedgerErrorSource, MetricsObserver};
use facilitator_core::ready::{Readiness, ReadyStatus};
use facilitator_core::{rpc, signer, wiring};
use governor::clock::Clock as _;
use r402::core::settlement::SettlementLedger;
use r402::core::time::Clock as _;
use r402_ledger_sql::{InlineLedger, Ledger as SqlLedger};
use tower::ServiceExt as _;
use worker::send::SendWrapper;
use worker::wasm_bindgen::JsValue;
use worker::wasm_bindgen::prelude::wasm_bindgen;
use worker::{Env, State};

use crate::imp::config::{
    WorkerSecretStore, configuration_response as shared_configuration_response, load_config,
};
use crate::imp::ledger::{DurableSql, SendDurableSql};
use crate::imp::observability;
use crate::imp::runtime::{JsClock, JsRateClock, ObjectSpawn, runtime};
use crate::imp::sponsor::DurableSponsor;
use crate::imp::transport::FetchTransport;

const SWEEP_INTERVAL_SECONDS: u64 = 60;
const SWEEP_ROWS: usize = 10_000;

struct AllowClients;

impl ClientLimiter for AllowClients {
    fn check(
        &self,
        _client: IpAddr,
    ) -> r402::core::BoxFuture<'_, Result<(), facilitator_core::http::Throttle>> {
        Box::pin(async { Ok(()) })
    }
}

type ObjectRateLimiter =
    governor::RateLimiter<governor::state::NotKeyed, governor::state::InMemoryState, JsRateClock>;

struct ObjectKeys {
    limiters: Vec<ObjectRateLimiter>,
}

impl ObjectKeys {
    fn new(settings: &HttpSettings) -> Self {
        Self {
            limiters: settings
                .keys
                .iter()
                .map(|key| {
                    governor::RateLimiter::direct_with_clock(
                        governor::Quota::per_minute(key.rate),
                        JsRateClock,
                    )
                })
                .collect(),
        }
    }
}

impl KeyLimiter for ObjectKeys {
    fn check(&self, key: usize) -> Result<(), std::time::Duration> {
        let Some(limiter) = self.limiters.get(key) else {
            return Err(std::time::Duration::from_secs(1));
        };
        limiter
            .check()
            .map_err(|negative| negative.wait_time_from(JsRateClock.now()))
    }
}

struct ObjectReady {
    readiness: Arc<Readiness>,
    facilitator: r402::facilitator::Facilitator,
}

impl ReadySource for ObjectReady {
    fn readiness(&self) -> r402::core::BoxFuture<'_, (ReadyStatus, serde_json::Value)> {
        let readiness = Arc::clone(&self.readiness);
        let facilitator = self.facilitator.clone();
        Box::pin(async move {
            let snapshot = readiness.snapshot().await;
            facilitator_core::ready::status(&snapshot, false, facilitator.is_accepting())
        })
    }
}

type ObjectLedger = InlineLedger<SendDurableSql>;

struct Built {
    router: axum::Router,
    readiness: Arc<Readiness>,
    ledger: Arc<ObjectLedger>,
    facilitator: r402::facilitator::Facilitator,
}

#[derive(Clone)]
struct BuiltParts {
    router: axum::Router,
    readiness: Arc<Readiness>,
    ledger: Arc<ObjectLedger>,
    facilitator: r402::facilitator::Facilitator,
}

fn parts(built: &Built) -> BuiltParts {
    BuiltParts {
        router: built.router.clone(),
        readiness: Arc::clone(&built.readiness),
        ledger: Arc::clone(&built.ledger),
        facilitator: built.facilitator.clone(),
    }
}

fn capacity(config: &Config) -> Result<usize, String> {
    match &config.ledger {
        Ledger::DurableObject { capacity } => usize::try_from(capacity.get())
            .map_err(|_| "ledger capacity does not fit usize".to_owned()),
        _ => Err("ledger backend is not durable_object".to_owned()),
    }
}

fn build_object(state: &Rc<State>, env: &Env) -> Result<Built, String> {
    let mut config = load_config(env)?;
    let name = state
        .id()
        .name()
        .ok_or_else(|| "network object id has no name".to_owned())?;
    if !config
        .network
        .iter()
        .any(|network| network.id.to_string() == name)
    {
        return Err(format!("network object name {name} is not configured"));
    }
    config
        .network
        .retain(|network| network.id.to_string() == name);
    let secrets = WorkerSecretStore::new(env);
    let signers = signer::load(&config, &secrets).map_err(|error| error.to_string())?;
    let endpoints = rpc::load(&config, &secrets).map_err(|error| error.to_string())?;
    let clock: Arc<dyn r402::core::time::Clock> = Arc::new(JsClock);
    let capacity = capacity(&config)?;
    let driver = DurableSql::new(&state.storage());
    let connection = SendDurableSql(SendWrapper::new(driver));
    let opened = SqlLedger::open(connection, capacity, Arc::clone(&clock))
        .map_err(|error| format!("ledger open: {error}"))?;
    let ledger = Arc::new(InlineLedger::new(opened));
    let ledger_service: Arc<dyn SettlementLedger> = Arc::<ObjectLedger>::clone(&ledger);
    let is_svm = config
        .network
        .first()
        .is_some_and(|network| matches!(network.family, Family::Svm(_)));
    let sponsor = if is_svm {
        config
            .limits
            .svm
            .ata_sponsorship
            .as_ref()
            .map(|sponsorship| {
                DurableSponsor::open(&state.storage(), sponsorship.max_per_payer_per_day)
                    .map(|store| {
                        let budget: Arc<dyn r402::svm::sponsor::SponsorBudget> = Arc::new(store);
                        budget
                    })
                    .map_err(|error| format!("sponsorship store: {error}"))
            })
            .transpose()?
    } else {
        None
    };
    let spawn: Arc<dyn r402::core::settle::Spawn> = Arc::new(ObjectSpawn::new(Rc::clone(state)));
    let transport: Arc<dyn r402::transport::HttpTransport> = Arc::new(FetchTransport);
    let wired = wiring::build(
        &config,
        &signers,
        endpoints,
        wiring::Services {
            runtime: runtime(spawn),
            transport,
            ledger: Arc::clone(&ledger_service),
            sponsor,
            observer: Arc::new(MetricsObserver),
        },
    )
    .map_err(|error| error.to_string())?;
    let settings = HttpSettings::from(&config);
    let keys = Arc::new(ObjectKeys::new(&settings));
    let product = Product::new(settings, Arc::new(AllowClients), keys);
    let x402 = r402::facilitator::router(
        wired.facilitator.clone(),
        r402::facilitator::RouterConfig {
            request_timeout: config.server.request_timeout,
            authorize: Some(product.authorize()),
        },
    );
    let readiness = Arc::new(Readiness::new(
        ledger_service,
        wired.probes,
        state.id().to_string(),
    ));
    let ready = Arc::new(ObjectReady {
        readiness: Arc::clone(&readiness),
        facilitator: wired.facilitator.clone(),
    });
    Ok(Built {
        router: product.router(x402, ready),
        readiness,
        ledger,
        facilitator: wired.facilitator,
    })
}

fn configuration_response() -> worker::Result<web_sys::Response> {
    Ok(shared_configuration_response()?.into())
}

async fn snapshot_response_async(built: &BuiltParts) -> worker::Result<web_sys::Response> {
    let snapshot = built.readiness.snapshot().await;
    let in_flight = built.facilitator.in_flight();
    Ok(worker::Response::from_json(&serde_json::json!({
        "snapshot": snapshot,
        "accepting": built.facilitator.is_accepting(),
        "in_flight": {
            "verify": in_flight.verify,
            "settle": in_flight.settle,
        },
    }))?
    .into())
}

fn schedule_sweep(
    state: &SendWrapper<Rc<State>>,
    built: &BuiltParts,
    last_sweep: &SendWrapper<Rc<Cell<u64>>>,
) {
    let now = JsClock.now().as_secs();
    let last = last_sweep.get();
    if last != 0 && now.saturating_sub(last) < SWEEP_INTERVAL_SECONDS {
        return;
    }
    last_sweep.set(now);
    let ledger = Arc::clone(&built.ledger);
    state.wait_until(async move {
        if ledger.sweep(SWEEP_ROWS).await.is_err() {
            metrics::record_ledger_error(LedgerErrorSource::Sweep);
        }
    });
}

async fn route(
    state: SendWrapper<Rc<State>>,
    built: &BuiltParts,
    last_sweep: SendWrapper<Rc<Cell<u64>>>,
    req: web_sys::Request,
) -> worker::Result<web_sys::Response> {
    let incoming = worker::request_from_wasm(req)?;
    if incoming.method() == http::Method::GET && incoming.uri().path() == "/_facilitator/snapshot" {
        let response = snapshot_response_async(built).await?;
        schedule_sweep(&state, built, &last_sweep);
        return Ok(response);
    }
    let (parts, body) = incoming.into_parts();
    let mut routed = http::Request::from_parts(parts, axum::body::Body::new(body));
    routed
        .extensions_mut()
        .insert(ClientAddr(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
    let response = built
        .router
        .clone()
        .oneshot(routed)
        .await
        .map_err(|error| worker::Error::RustError(format!("router failed: {error}")))?;
    let response = worker::response_to_wasm(response)?;
    schedule_sweep(&state, built, &last_sweep);
    Ok(response)
}

fn initialise(
    state: &Rc<State>,
    env: &Env,
    built_slot: &RefCell<Option<Built>>,
    error_slot: &RefCell<Option<String>>,
) -> Option<String> {
    if error_slot.borrow().is_some() || built_slot.borrow().is_some() {
        return error_slot.borrow().clone();
    }
    match build_object(state, env) {
        Ok(built) => {
            *built_slot.borrow_mut() = Some(built);
        }
        Err(error) => {
            worker::console_error!("configuration: {error}");
            *error_slot.borrow_mut() = Some(error);
        }
    }
    error_slot.borrow().clone()
}

/// The Durable Object serving exactly one configured network.
#[wasm_bindgen(wasm_bindgen = worker::wasm_bindgen)]
pub struct NetworkObject {
    state: SendWrapper<Rc<State>>,
    env: Env,
    built: Rc<RefCell<Option<Built>>>,
    configuration_error: Rc<RefCell<Option<String>>>,
    last_sweep: Rc<Cell<u64>>,
}

impl std::fmt::Debug for NetworkObject {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetworkObject").finish_non_exhaustive()
    }
}

impl worker::has_durable_object_attribute for NetworkObject {}

#[wasm_bindgen(
    wasm_bindgen = worker::wasm_bindgen,
    wasm_bindgen_futures = worker::wasm_bindgen_futures,
    js_sys = worker::js_sys
)]
impl NetworkObject {
    /// Creates the object exported to workerd.
    #[must_use]
    #[wasm_bindgen(constructor)]
    pub fn new(state: worker::worker_sys::DurableObjectState, env: Env) -> Self {
        observability::initialise(&env);
        Self {
            state: SendWrapper::new(Rc::new(State::from(state))),
            env,
            built: Rc::new(RefCell::new(None)),
            configuration_error: Rc::new(RefCell::new(None)),
            last_sweep: Rc::new(Cell::new(0)),
        }
    }

    /// Handles one object request exported to workerd.
    #[wasm_bindgen(js_name = fetch)]
    pub fn fetch(&self, req: web_sys::Request) -> js_sys::Promise {
        let state = Rc::clone(&self.state);
        let env = self.env.clone();
        let built_slot = Rc::clone(&self.built);
        let error_slot = Rc::clone(&self.configuration_error);
        let last_sweep = Rc::clone(&self.last_sweep);
        wasm_bindgen_futures::future_to_promise(async move {
            let configuration_error = initialise(&state, &env, &built_slot, &error_slot);
            if configuration_error.is_some() {
                return configuration_response()
                    .map(JsValue::from)
                    .map_err(JsValue::from);
            }
            let selected = {
                let borrowed = built_slot.borrow();
                borrowed.as_ref().map(parts)
            };
            let result = match selected {
                Some(built) => {
                    route(
                        SendWrapper::new(Rc::clone(&state)),
                        &built,
                        SendWrapper::new(Rc::clone(&last_sweep)),
                        req,
                    )
                    .await
                }
                None => configuration_response(),
            };
            result.map(JsValue::from).map_err(JsValue::from)
        })
    }
}
