//! `facilitator` — the x402 facilitator product binary.
//!
//! The crate hosts r402's facilitator engine as a production process. r402 owns all
//! protocol behavior; this product adds only configuration, secret handling, signer
//! loading, wiring, authentication, limits, readiness, metrics, JSON logs and
//! lifecycle management.
//!
//! # Non-goals
//!
//! The crate implements no payment-protocol logic of its own, no v1 protocol, no
//! admin or settlement-query API, no hosted key management, no billing, no dynamic
//! configuration reload and no multi-tenant control plane.
//!
//! The configuration schema is documented in `facilitator-core`; this crate loads it
//! from the host filesystem, applies environment overlays and runs the product process.

//! # Command line
//!
//! `facilitator check --config <file>` validates configuration, signer keys and RPC
//! endpoint secrets. `check --probe` also opens the ledger and runs the ledger and
//! network probes, printing one line per network. `facilitator serve --config <file>
//! [--dev]` runs startup probes, binds the x402 and metrics listeners, and serves
//! until SIGTERM or SIGINT. `--dev` is required for development-only settings such
//! as the memory ledger.
//!
//! # HTTP surface
//!
//! r402 serves `POST /verify`, `POST /settle` and `GET /supported`. Product
//! middleware first returns 404 for every other x402-router path, including r402's
//! internal `/health`, then applies the client-prefix limiter and bearer
//! authentication before forwarding headers and body unchanged. Decoded
//! verify/settle calls then pass r402's authorisation hook, which enforces each
//! key's network scope before spending that key's per-minute allowance. A present but malformed or
//! non-matching `Authorization` header is always 401; only an absent header may be
//! anonymous when anonymous access is active. Refusals are JSON objects with one of
//! `unauthorized`, `rate_limited` or `clients_full`; key-scope and key-rate
//! denials use r402's verify/settle response shapes. 401 responses carry
//! `WWW-Authenticate: Bearer` and 429 responses carry `Retry-After` when the wait
//! is known. The client-prefix map is compacted when it reaches
//! `limits.max_clients` and remains bounded by that value plus entries inserted by
//! concurrent requests already in flight. `GET /healthz` always answers while the
//! process runs and `GET /readyz` exposes the readiness snapshot. Unknown paths are
//! 404 before authentication. CORS headers are emitted only for exact configured
//! origins; allowed headers include `Authorization` and `Idempotency-Key`.
//!
//! # Readiness, metrics and lifecycle
//!
//! Readiness combines a ledger sentinel write/release with concurrent chain-identity
//! and signer-balance probes. `/readyz` is 503 while draining, when the ledger or
//! engine is not ready, or when no network is ready. Startup mismatches and
//! unavailable identity probes are fatal; low signer balances are warnings. Metrics
//! use the `facilitator_` Prometheus series documented in `metrics.rs` with closed
//! label sets. The first termination signal drains the engine for up to
//! `settle.shutdown_grace`, stops listeners within `server.request_timeout` and
//! exits zero; settlement keys still running when the grace ends are logged and
//! reconcile on a later call with the same claimant. A second signal forces exit
//! one.
//!
//! # External additions this product waits for
//!
//! r402 has ordered RPC failover but no endpoint weights. `/supported` is not
//! charged to per-key limits, and r402 denial responses cannot carry a machine
//! `Retry-After` value (the product adds the header outside the body). Hosted
//! discovery, testnet fixtures, containers, compose/systemd units, SBOM
//! generation and soak packaging belong to r402 or packaging outside this crate.
#![forbid(unsafe_code)]

pub mod chain;
pub mod cli;
pub mod config;
pub mod http;
pub mod lifecycle;
pub mod metrics;
pub mod ready;
pub mod rpc;
pub mod secret;
pub mod signer;
pub mod sponsor;
pub mod telemetry;
pub mod wiring;
