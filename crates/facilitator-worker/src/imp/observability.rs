//! JSON tracing and metrics export for one Workers isolate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use metrics::{
    Counter, CounterFn, Gauge, GaugeFn, Histogram, HistogramFn, Key, KeyName, Metadata, Recorder,
    SharedString, Unit,
};
use worker::{AnalyticsEngineDataPointBuilder, AnalyticsEngineDataset, Env};

static DATASET: OnceLock<Option<AnalyticsEngineDataset>> = OnceLock::new();
static MISSING_DATASET_LOGGED: AtomicBool = AtomicBool::new(false);

struct ConsoleWriter;

const fn console_writer() -> ConsoleWriter {
    ConsoleWriter
}

impl std::io::Write for ConsoleWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        worker::console_log!("{}", String::from_utf8_lossy(buf).trim_end());
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn install_tracing() {
    let _result = tracing_subscriber::fmt()
        .json()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::INFO)
        .with_writer(console_writer)
        .try_init();
}

fn emit_metric(name: &str, kind: &'static str, labels: &[(String, String)], measurement: f64) {
    let label_object = labels
        .iter()
        .map(|(key, label_value)| (key.clone(), serde_json::Value::String(label_value.clone())))
        .collect::<serde_json::Map<_, _>>();
    worker::console_log!(
        "{}",
        serde_json::json!({
            "metric": name,
            "kind": kind,
            "labels": label_object,
            "value": measurement,
        })
    );
    let Some(dataset) = DATASET.get().and_then(Option::as_ref) else {
        return;
    };
    let mut point = AnalyticsEngineDataPointBuilder::new().indexes([name]);
    for (_label, label_value) in labels.iter().take(20) {
        point = point.add_blob(label_value.clone());
    }
    let point = point.add_double(measurement).build();
    let _write_result = dataset.write_data_point(&point);
}

struct MetricHandle {
    name: String,
    labels: Vec<(String, String)>,
}

impl MetricHandle {
    fn new(key: &Key) -> Self {
        Self {
            name: key.name().to_owned(),
            labels: key
                .labels()
                .map(|label| (label.key().to_owned(), label.value().to_owned()))
                .collect(),
        }
    }

    fn emit(&self, kind: &'static str, value: f64) {
        emit_metric(&self.name, kind, &self.labels, value);
    }
}

fn counter_measurement(value: u64) -> f64 {
    value.to_string().parse().unwrap_or(f64::MAX)
}

impl CounterFn for MetricHandle {
    fn increment(&self, value: u64) {
        self.emit("counter", counter_measurement(value));
    }

    fn absolute(&self, value: u64) {
        self.emit("counter", counter_measurement(value));
    }
}

impl GaugeFn for MetricHandle {
    fn increment(&self, value: f64) {
        self.emit("gauge", value);
    }

    fn decrement(&self, value: f64) {
        self.emit("gauge", -value);
    }

    fn set(&self, value: f64) {
        self.emit("gauge", value);
    }
}

impl HistogramFn for MetricHandle {
    fn record(&self, value: f64) {
        self.emit("histogram", value);
    }
}

struct WorkerRecorder;

impl Recorder for WorkerRecorder {
    fn describe_counter(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn describe_gauge(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn describe_histogram(&self, _key: KeyName, _unit: Option<Unit>, _description: SharedString) {}

    fn register_counter(&self, key: &Key, _metadata: &Metadata<'_>) -> Counter {
        Counter::from_arc(Arc::new(MetricHandle::new(key)))
    }

    fn register_gauge(&self, key: &Key, _metadata: &Metadata<'_>) -> Gauge {
        Gauge::from_arc(Arc::new(MetricHandle::new(key)))
    }

    fn register_histogram(&self, key: &Key, _metadata: &Metadata<'_>) -> Histogram {
        Histogram::from_arc(Arc::new(MetricHandle::new(key)))
    }
}

/// Installs tracing and metrics export once for the current isolate.
pub(crate) fn initialise(env: &Env) {
    install_tracing();
    let _recorder_result = metrics::set_global_recorder(WorkerRecorder);
    facilitator_core::metrics::describe();
    let dataset = DATASET.get_or_init(|| env.analytics_engine("FACILITATOR_METRICS").ok());
    if dataset.is_none() && !MISSING_DATASET_LOGGED.swap(true, Ordering::Relaxed) {
        worker::console_error!("Analytics Engine binding FACILITATOR_METRICS is unavailable");
    }
}
