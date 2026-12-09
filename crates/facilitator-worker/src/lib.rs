//! `facilitator-worker` — the Cloudflare Workers edition of the facilitator.
//!
//! A stateless entry Worker serves the core product router. `/verify` and
//! `/settle` forward to one SQLite-backed Durable Object per configured network;
//! `/supported` is answered by r402's own router in the entry; `/readyz` fans
//! out to the objects and merges their snapshots. The crate builds only for
//! `wasm32-unknown-unknown`.
//!
//! # Substitutions from the native edition
//!
//! | Native edition | Workers edition |
//! |---|---|
//! | TOML file and process environment | One `FACILITATOR_CONFIG` environment variable holding the whole TOML document. Workers environment variables are limited to 5 KB each (<https://developers.cloudflare.com/workers/platform/limits/#environment-variables>). |
//! | Secret files or process environment | Workers secrets through `worker::Env::secret`. workers-rs exposes secrets and plain variables as the same string binding type, so the core literal-secret validation is the only guard against placing key material in the config var. |
//! | SQLite database file | The `durable_object` ledger backend: one SQLite-backed Durable Object per configured network, addressed by `idFromName(caip2)`. `[[network]] location_hint` is passed to `get_by_name_with_location_hint` when the entry obtains a stub; it is best effort and applies only when the object is first created. |
//! | In-process client-prefix limiter | The `CLIENT_LIMITER` Rate Limiting binding, keyed by the masked client-prefix text. The binding configuration cannot be read back by the Worker. Cloudflare counts are approximate and separate per Cloudflare location, not one strict worldwide limit (<https://developers.cloudflare.com/workers/runtime-apis/bindings/rate-limit/#accuracy>). A binding failure fails closed without a `Retry-After` hint because the binding returns only `success`. |
//! | Per-key limits in the product | One in-object governor GCRA limiter per configured key, using `Quota::per_minute` and a clock over `Date.now()`. The budget is exact inside the single-threaded object but is per key and per network; it resets when the object is evicted. The entry never consults its key limiter because forwarding performs no r402 authorisation hook. |
//! | Prometheus `/metrics` scrape | No `/metrics` route; it is the core 404. Every metric becomes one JSON log line and one Analytics Engine data point on `FACILITATOR_METRICS`. |
//! | Readiness refreshed by the process | Readiness is computed on demand: the object snapshots itself when asked, and the entry fetches all object snapshots concurrently with `server.request_timeout` as the per-object timeout. `facilitator_in_flight` is sampled from those answers. |
//! | Graceful drain | No drain. `settle.shutdown_grace` is accepted for shared configuration compatibility and ignored. |
//! | `server.listen` / `server.metrics_listen` sockets | No listener configuration. The entry is the only internet-facing Worker; objects are reachable only through namespace bindings (<https://developers.cloudflare.com/durable-objects/>). |
//! | Native sponsorship file | In-object ATA sponsorship tables in the same Durable Object SQL database as the ledger, opened through the ownership rule shared with r402. Charges run synchronously inside `transactionSync` and are durable when that transaction commits. |
//! | `Connect` transport outcome | Never classified. workerd reports refused connections and connections dropped after bytes were sent through the same fetch error shape, so an all-endpoints-down EVM send is an unknown-outcome fault rather than `SendRejection::Unreachable`; SVM likewise never uses the strict refused outcome. This is conservative: unknown transactions are reconciled rather than blindly rebroadcast. |
//!
//! # Metrics export
//!
//! Metric log lines are JSON objects with `metric`, `kind`, `labels` and
//! `value`. The same event is written to Analytics Engine: its `indexes`
//! array contains only the series name,
//! `blobs` contains the label values in the fixed order below, and `doubles`
//! contains the metric value. Cloudflare accepts at most twenty blobs, twenty doubles
//! and one index per write; blob text is limited to 16 KiB per data point, an
//! index to 96 bytes, and 250 data points per Worker invocation, with three
//! months of retention (<https://developers.cloudflare.com/analytics/analytics-engine/limits/>).
//! Every core series is below those limits. `writeDataPoint` is fire-and-forget
//! and is not awaited (<https://developers.cloudflare.com/analytics/analytics-engine/get-started/>).
//! If the binding is absent, the isolate logs that fact once, keeps the JSON
//! metric lines and does not fail requests.
//!
//! | series | blob order |
//! |---|---|
//! | `facilitator_requests_total` | `operation`, `network`, `scheme`, `outcome` |
//! | `facilitator_operation_duration_seconds` | `operation`, `network` |
//! | `facilitator_faults_total` | `operation`, `network`, `kind` |
//! | `facilitator_in_flight` | `operation` |
//! | `facilitator_ledger_records` | `state` |
//! | `facilitator_ledger_oldest_pending_seconds` | none |
//! | `facilitator_ledger_errors_total` | `source` |
//! | `facilitator_probe_failures_total` | `network`, `probe` |
//! | `facilitator_signer_native_balance` | `network`, `signer` |
//! | `facilitator_ready` | `component` |
//! | `facilitator_refusals_total` | `reason` |
//! | `facilitator_ata_sponsorships_total` | `network`, `decision` |
//!
//! Tracing events are emitted as one JSON object per event to `console.log`,
//! at INFO level and without timestamps because the platform timestamps logs.
//!
//! # Crash semantics and local ports
//!
//! Crash semantics match the native write-ahead ledger: object eviction or
//! isolate death can leave a broadcast pending, and a retry reconciles by
//! observing the recorded transaction instead of rebroadcasting blindly.
//! Durable Object SQLite is the authoritative ledger copy.
//!
//! Local conformance uses 127.0.0.1 ports 18630–18649 for the Workers-edition
//! anvil, wrangler dev server and inspector, leaving the lower native-test
//! port range free. Local verification cannot observe Analytics Engine writes:
//! miniflare 5.20261006.1-alpha implements `writeDataPoint` as a no-op in
//! `miniflare/dist/src/workers/analytics-engine/analytics-engine.worker.js`,
//! so the conformance log proves the binding and metric lines, not persistence.

#![forbid(unsafe_code)]

#[cfg(target_arch = "wasm32")]
use getrandom as _;
#[cfg(target_arch = "wasm32")]
use getrandom02 as _;
#[cfg(target_arch = "wasm32")]
use getrandom03 as _;

#[cfg(target_arch = "wasm32")]
mod imp;

#[cfg(all(target_arch = "wasm32", feature = "ledger-contract"))]
pub use imp::contract::LedgerContract;
#[cfg(target_arch = "wasm32")]
pub use imp::network::NetworkObject;
