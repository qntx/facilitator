use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use worker::send::SendWrapper;
use worker::{Date, Delay};

/// A clock reading workerd's current Unix time.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct JsClock;

impl r402::core::time::Clock for JsClock {
    fn now(&self) -> r402::core::time::UnixTime {
        r402::core::time::UnixTime::from_secs(Date::now().as_millis() / 1000)
    }
}

/// A governor clock reading workerd's current Unix time in nanoseconds.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct JsRateClock;

impl governor::clock::Clock for JsRateClock {
    type Instant = governor::nanos::Nanos;

    fn now(&self) -> Self::Instant {
        governor::nanos::Nanos::from(Date::now().as_millis().saturating_mul(1_000_000))
    }
}

/// A sleeper backed by workerd's `Delay` API.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct WorkerSleeper;

impl r402::core::time::Sleeper for WorkerSleeper {
    fn sleep(&self, duration: Duration) -> r402::core::BoxFuture<'_, ()> {
        Box::pin(worker::send::SendFuture::new(async move {
            Delay::from(duration).await;
        }))
    }
}

/// A spawn implementation scheduling entry background work on the isolate-local executor.
#[cfg(not(feature = "ledger-contract"))]
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct EntrySpawn;

#[cfg(not(feature = "ledger-contract"))]
impl r402::core::settle::Spawn for EntrySpawn {
    fn spawn(&self, task: r402::core::BoxFuture<'static, ()>) {
        wasm_bindgen_futures::spawn_local(task);
    }
}

/// A spawn implementation scheduling background work with `wait_until`.
#[derive(Debug)]
pub(crate) struct ObjectSpawn {
    state: SendWrapper<Rc<worker::durable::State>>,
}

impl ObjectSpawn {
    /// Creates a spawner bound to one Durable Object state.
    #[must_use]
    pub(crate) fn new(state: Rc<worker::durable::State>) -> Self {
        Self {
            state: SendWrapper::new(state),
        }
    }
}

impl r402::core::settle::Spawn for ObjectSpawn {
    fn spawn(&self, task: r402::core::BoxFuture<'static, ()>) {
        self.state.wait_until(task);
    }
}

/// Builds the r402 runtime from the Workers clock, sleeper and spawner.
pub(crate) fn runtime(spawn: Arc<dyn r402::core::settle::Spawn>) -> r402::facilitator::Runtime {
    r402::facilitator::Runtime {
        clock: Arc::new(JsClock),
        sleeper: Arc::new(WorkerSleeper),
        spawn,
    }
}
