//! `facilitator-worker` — the Cloudflare Workers edition of the facilitator.
//!
//! A stateless entry Worker authenticates and rate-limits requests, then forwards
//! `/verify` and `/settle` to one SQLite-backed Durable Object per configured
//! network. `/supported` is answered locally through r402's own router and
//! `/readyz` is computed on demand from object snapshots. The crate builds only for `wasm32-unknown-unknown`.
//!
//! Substitutions from the native edition: configuration is the single
//! `FACILITATOR_CONFIG` var (limited by Workers environment-variable size);
//! signer keys and RPC URLs are Workers secrets; the ledger is Durable Object
//! SQLite; client-prefix limiting is the `CLIENT_LIMITER` binding; metrics are
//! structured log lines and the `FACILITATOR_METRICS` Analytics Engine dataset;
//! readiness is fan-out computation, not scraping; there is no drain or metrics
//! HTTP listener. Per-key rate limits are not enforced in this edition yet.
//! Crash semantics match the native write-ahead ledger: an eviction or process
//! death can leave a broadcast pending, and retry reconciles by observing the
//! recorded transaction. Durable Objects are reachable through namespace
//! bindings rather than as internet-facing listeners
//! (<https://developers.cloudflare.com/durable-objects/>).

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
pub use imp::contract;
#[cfg(target_arch = "wasm32")]
pub use imp::{ledger, runtime, transport};
