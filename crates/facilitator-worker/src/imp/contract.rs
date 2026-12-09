//! The ledger-contract Durable Object and its feature-only entry routes.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use proptest::strategy::{Strategy, ValueTree};
use proptest::test_runner::{Config, RngSeed, TestRunner};
use r402::core::BoxFuture;
use r402::core::settlement::{
    Broadcast, ClaimantKey, Completion, Lease, LedgerError, LedgerStats, Reservation,
    SettledOutcome, SettlementKey, SettlementLedger,
};
use r402::core::time::Clock;
use r402_ledger_sql::{InlineLedger, Ledger};
use r402_testkit::differential::{Class, run, scenarios, schedules};
use r402_testkit::fake::FakeMechanism;
use r402_testkit::{ledger_equivalence, ledger_suite};
use serde::{Deserialize, Serialize};
use worker::send::{SendFuture, SendWrapper};
use worker::wasm_bindgen::JsValue;
use worker::wasm_bindgen::prelude::wasm_bindgen;
use worker::{Context, DurableObject, Env, Method, Request, Response, State, event};

use crate::imp::ledger::{DurableSql, SendDurableSql};
use crate::imp::transport::{FetchTransport, take_fetch_error_shapes};
use r402::transport::HttpTransport as _;

const MAX_BATCH: usize = 100;
const SUITE_CAPACITY: usize = 8;
const EQUIVALENCE_CAPACITY: usize = 3;
const DIFFERENTIAL_CAPACITY: usize = 1024;

#[derive(Deserialize)]
struct Batch {
    count: usize,
}

#[derive(Serialize)]
struct SuiteResult {
    cases: usize,
}

#[derive(Serialize)]
struct EquivalenceResult {
    sequences: usize,
}

#[derive(Serialize)]
struct DifferentialResult {
    schedules: usize,
    counts: BTreeMap<&'static str, usize>,
    missing: Vec<&'static str>,
}

fn error(text: impl Into<String>) -> worker::Error {
    worker::Error::RustError(text.into())
}

fn runner() -> Result<TestRunner, worker::Error> {
    let mut seed = [0_u8; 8];
    getrandom::fill(&mut seed).map_err(|e| error(format!("system randomness: {e}")))?;
    let config = Config {
        rng_seed: RngSeed::Fixed(u64::from_le_bytes(seed)),
        failure_persistence: None,
        ..Config::default()
    };
    Ok(TestRunner::new(config))
}

fn generate<S>(runner: &mut TestRunner, strategy: S) -> Result<S::Value, worker::Error>
where
    S: Strategy,
{
    let tree = strategy
        .new_tree(runner)
        .map_err(|e| error(format!("generation rejected: {e}")))?;
    Ok(tree.current())
}

/// A contract ledger that turns construction or sweep failure into ledger
/// unavailability instead of panicking inside infallible testkit factories.
pub(crate) struct ContractLedger {
    inner: Result<InlineLedger<SendDurableSql>, String>,
    sweep_failed: AtomicBool,
}

fn ready<T>(future: BoxFuture<'_, Result<T, LedgerError>>) -> Result<T, LedgerError> {
    let waker = futures_util::task::noop_waker();
    let mut context = std::task::Context::from_waker(&waker);
    let mut future = future;
    match future.as_mut().poll(&mut context) {
        std::task::Poll::Ready(result) => result,
        std::task::Poll::Pending => Err(LedgerError::Unavailable(
            "ledger did not answer synchronously".to_owned(),
        )),
    }
}

impl ContractLedger {
    const fn failed(reason: String) -> Self {
        Self {
            inner: Err(reason),
            sweep_failed: AtomicBool::new(false),
        }
    }

    fn unavailable(&self) -> LedgerError {
        if self.sweep_failed.load(Ordering::SeqCst) {
            return LedgerError::Unavailable("contract sweep failed".to_owned());
        }
        match &self.inner {
            Ok(_) => LedgerError::Unavailable("contract ledger failure".to_owned()),
            Err(reason) => {
                LedgerError::Unavailable(format!("contract ledger open failed: {reason}"))
            }
        }
    }

    fn inner(&self) -> Result<&InlineLedger<SendDurableSql>, LedgerError> {
        if self.sweep_failed.load(Ordering::SeqCst) {
            return Err(self.unavailable());
        }
        self.inner.as_ref().map_err(|_| self.unavailable())
    }

    /// Runs the driver's bounded expiry sweep.
    pub(crate) fn sweep(&self, max_rows: usize) -> BoxFuture<'_, Result<usize, LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.sweep(max_rows)),
            Err(error) => Err(error),
        };
        if result.is_err() {
            self.sweep_failed.store(true, Ordering::SeqCst);
        }
        Box::pin(std::future::ready(result))
    }
}

impl std::fmt::Debug for ContractLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ContractLedger").finish_non_exhaustive()
    }
}

impl SettlementLedger for ContractLedger {
    fn reserve<'a>(
        &'a self,
        key: &'a SettlementKey,
        claimant: Option<&'a ClaimantKey>,
        ttl: Duration,
    ) -> BoxFuture<'a, Result<Reservation, LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.reserve(key, claimant, ttl)),
            Err(error) => Err(error),
        };
        Box::pin(std::future::ready(result))
    }

    fn record_broadcast<'a>(
        &'a self,
        lease: &'a Lease,
        broadcast: &'a Broadcast,
    ) -> BoxFuture<'a, Result<(), LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.record_broadcast(lease, broadcast)),
            Err(error) => Err(error),
        };
        Box::pin(std::future::ready(result))
    }

    fn complete<'a>(
        &'a self,
        lease: &'a Lease,
        outcome: &'a SettledOutcome,
    ) -> BoxFuture<'a, Result<Completion, LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.complete(lease, outcome)),
            Err(error) => Err(error),
        };
        Box::pin(std::future::ready(result))
    }

    fn release<'a>(&'a self, lease: &'a Lease) -> BoxFuture<'a, Result<(), LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.release(lease)),
            Err(error) => Err(error),
        };
        Box::pin(std::future::ready(result))
    }

    fn stats(&self) -> BoxFuture<'_, Result<LedgerStats, LedgerError>> {
        let result = match self.inner() {
            Ok(ledger) => ready(ledger.stats()),
            Err(error) => Err(error),
        };
        Box::pin(std::future::ready(result))
    }
}

fn make_ledger(state: &Rc<State>, capacity: usize, clock: Arc<dyn Clock>) -> ContractLedger {
    let storage = state.storage();
    let mut driver = DurableSql::new(&storage);
    if let Err(fault) = driver.reset() {
        return ContractLedger::failed(format!("reset: {fault:?}"));
    }
    let connection = SendDurableSql(SendWrapper::new(driver));
    match Ledger::open(connection, capacity, clock) {
        Ok(ledger) => ContractLedger {
            inner: Ok(InlineLedger::new(ledger)),
            sweep_failed: AtomicBool::new(false),
        },
        Err(open) => ContractLedger::failed(format!("open: {open}")),
    }
}

fn suite(state: &Rc<State>) -> Result<SuiteResult, worker::Error> {
    let shared = SendWrapper::new(Rc::clone(state));
    let make = move |clock| make_ledger(&shared, SUITE_CAPACITY, clock);
    futures_executor::block_on(ledger_suite::ledger_suite(make, SUITE_CAPACITY))
        .map_err(|e| error(format!("ledger suite failed: {e}")))?;
    Ok(SuiteResult { cases: 14 })
}

fn equivalence(state: &Rc<State>, count: usize) -> Result<EquivalenceResult, worker::Error> {
    let mut runner = runner()?;
    for _ in 0..count {
        let ops = generate(
            &mut runner,
            proptest::collection::vec(ledger_equivalence::op(), 1..60),
        )?;
        let one = Rc::clone(state);
        ledger_equivalence::check(
            |clock| make_ledger(&one, EQUIVALENCE_CAPACITY, clock),
            Some(&|ledger: &ContractLedger, max| {
                let _swept = futures_executor::block_on(ledger.sweep(max));
            }),
            &ops,
        );
    }
    Ok(EquivalenceResult { sequences: count })
}

fn differential(state: &Rc<State>, count: usize) -> Result<DifferentialResult, worker::Error> {
    let mut runner = runner()?;
    let mut total = r402_testkit::differential::Summary::default();
    for _ in 0..count {
        let scenario = generate(&mut runner, scenarios())?;
        let schedule = generate(&mut runner, schedules())?;
        let shared = SendWrapper::new(Rc::clone(state));
        let summary = run(
            &scenario,
            &schedule,
            move |clock| make_ledger(&shared, DIFFERENTIAL_CAPACITY, clock),
            FakeMechanism::scripted,
        )
        .map_err(|e| {
            error(format!(
                "differential run failed: {e}; scenario: {scenario:?}; schedule: {schedule:?}"
            ))
        })?;
        total.add(&summary);
    }
    let counts = Class::ALL
        .iter()
        .map(|class| (class.name(), total.count(*class)))
        .collect();
    let missing = total.missing().iter().map(|class| class.name()).collect();
    Ok(DifferentialResult {
        schedules: count,
        counts,
        missing,
    })
}

#[derive(Deserialize)]
struct FetchShapeRequest {
    url: String,
    timeout_ms: u64,
}

#[derive(Serialize)]
struct FetchShapeResult {
    outcome: String,
    kind: Option<String>,
    status: Option<u16>,
    errors: Vec<crate::imp::transport::FetchErrorShape>,
}

async fn fetch_shape(req: &mut Request) -> worker::Result<Response> {
    let probe: FetchShapeRequest = SendFuture::new(req.json()).await?;
    if probe.timeout_ms == 0 || probe.timeout_ms > 10_000 {
        return Err(error("timeout_ms must be 1..=10000"));
    }
    let url: r402::transport::Url = probe
        .url
        .parse()
        .map_err(|_| error("url must be absolute"))?;
    let request = r402::transport::Request {
        url: &url,
        json_body: None,
        headers: &[],
        timeout: Duration::from_millis(probe.timeout_ms),
        max_response_bytes: 1024,
    };
    let _cleared = take_fetch_error_shapes();
    let result = FetchTransport.send(request).await;
    let errors = take_fetch_error_shapes();
    let (outcome, kind, status) = match result {
        Ok(response) => ("response".to_owned(), None, Some(response.status)),
        Err(transport) => (
            "error".to_owned(),
            Some(transport.kind().to_string()),
            transport.status(),
        ),
    };
    Response::from_json(&FetchShapeResult {
        outcome,
        kind,
        status,
        errors,
    })
}

async fn batch(req: &mut Request) -> Result<usize, worker::Error> {
    let batch: Batch = SendFuture::new(req.json()).await?;
    if batch.count == 0 || batch.count > MAX_BATCH {
        return Err(error(format!("batch count must be 1..={MAX_BATCH}")));
    }
    Ok(batch.count)
}

async fn handle(state: SendWrapper<Rc<State>>, mut req: Request) -> worker::Result<Response> {
    if req.method() != Method::Post {
        return Response::error("method not allowed", 405);
    }
    match req.path().as_str() {
        "/contract/fetch-shape" => fetch_shape(&mut req).await,
        "/contract/suite" => match suite(&state) {
            Ok(result) => Response::from_json(&result),
            Err(e) => Response::error(e.to_string(), 500),
        },
        "/contract/equivalence" => {
            let count = batch(&mut req).await?;
            match equivalence(&state, count) {
                Ok(result) => Response::from_json(&result),
                Err(e) => Response::error(e.to_string(), 500),
            }
        }
        "/contract/differential" => {
            let count = batch(&mut req).await?;
            match differential(&state, count) {
                Ok(result) => Response::from_json(&result),
                Err(e) => Response::error(e.to_string(), 500),
            }
        }
        _ => Response::error("not found", 404),
    }
}

/// The Durable Object running the r402 ledger contract on real SQL storage.
#[wasm_bindgen(wasm_bindgen = worker::wasm_bindgen)]
pub struct LedgerContract {
    state: SendWrapper<Rc<State>>,
}

impl std::fmt::Debug for LedgerContract {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LedgerContract").finish_non_exhaustive()
    }
}

impl worker::has_durable_object_attribute for LedgerContract {}

impl DurableObject for LedgerContract {
    fn new(state: State, _env: Env) -> Self {
        Self {
            state: SendWrapper::new(Rc::new(state)),
        }
    }

    async fn fetch(&self, req: Request) -> worker::Result<Response> {
        handle(SendWrapper::new(Rc::clone(&self.state)), req).await
    }
}

#[wasm_bindgen(
    wasm_bindgen = worker::wasm_bindgen,
    wasm_bindgen_futures = worker::wasm_bindgen_futures,
    js_sys = worker::js_sys
)]
impl LedgerContract {
    /// Creates the object exported to workerd.
    #[must_use]
    #[wasm_bindgen(constructor)]
    pub fn new(state: worker::worker_sys::DurableObjectState, env: Env) -> Self {
        <Self as DurableObject>::new(State::from(state), env)
    }

    /// Handles one object request exported to workerd.
    #[wasm_bindgen(js_name = fetch)]
    pub fn fetch(&self, req: web_sys::Request) -> js_sys::Promise {
        let state = SendWrapper::new(Rc::clone(&self.state));
        let req: Request = req.into();
        wasm_bindgen_futures::future_to_promise(async move {
            handle(state, req)
                .await
                .map(web_sys::Response::from)
                .map(JsValue::from)
                .map_err(JsValue::from)
        })
    }
}

/// The feature-only entry point forwarding contract calls to the object.
///
/// # Errors
///
/// Returns a worker error when the object binding or forwarded request fails.
#[event(fetch)]
pub(crate) async fn contract_entry(
    req: Request,
    env: Env,
    _ctx: Context,
) -> worker::Result<Response> {
    if !req.path().starts_with("/contract/") {
        return Response::error("not found", 404);
    }
    let namespace = env.durable_object("LEDGER_CONTRACT")?;
    let stub = namespace.id_from_name("ledger-contract")?.get_stub()?;
    SendFuture::new(stub.fetch_with_request(req)).await
}
