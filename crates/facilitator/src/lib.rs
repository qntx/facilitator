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
//! # Configuration reference
//!
//! The TOML schema is parsed into typed values before cross-field validation:
//!
//! ```toml
//! [server]
//! listen = "127.0.0.1:8402"          # FACILITATOR_LISTEN overrides
//! metrics_listen = "127.0.0.1:9402"  # FACILITATOR_METRICS_LISTEN overrides
//! request_timeout = "30s"            # one-term duration: ms, s, m or h
//!
//! [settle]
//! timeout = "20s"
//! backoff_initial = "500ms"
//! backoff_max = "4s"
//! max_in_flight = 256                # nonzero
//! shutdown_grace = "25s"                # must exceed every network RPC call budget
//!
//! [ledger]
//! backend = "sqlite"                 # or development-only "memory"
//! path = "/var/lib/facilitator/ledger.db"
//! capacity = 100000                  # nonzero
//! busy_timeout = "2s"
//!
//! [auth]
//! required = true
//! allow_anonymous = false             # explicit non-dev acknowledgement when required is false
//!
//! [[auth.key]]
//! id = "seller-a"                    # 1-64 chars from [A-Za-z0-9._-]
//! sha256 = "<64 lowercase hex>"      # SHA-256 of the bearer token
//! networks = ["eip155:8453", "solana:*"]
//! rate = 600                         # nonzero requests per minute
//! enabled = true
//!
//! [limits]
//! ip_rate = 1200
//! ip_prefix_v4 = 32                  # 0..=32
//! ip_prefix_v6 = 64                  # 0..=128
//! max_clients = 65536
//! trusted_proxy_hops = 0
//!
//! [limits.svm.ata_sponsorship]      # optional; presence enables sponsorship
//! max_per_payer_per_day = 3
//! path = "/var/lib/facilitator/sponsorship.db"
//!
//! [cors]                             # optional; absent means no CORS middleware
//! origins = ["https://app.example"]
//!
//! [signer.evm-hot]
//! kind = "file"                      # or "env"
//! path = "/run/secrets/evm-hot.key"
//!
//! [[network]]
//! id = "eip155:8453"                 # canonical decimal u64 chain id
//! schemes = ["exact"]
//! signers = ["evm-hot"]
//! rpc = [{ url_env = "BASE_RPC_URL" }, { url_file = "/run/secrets/base-rpc" }]
//! rpc_timeout = "2s"
//!
//! [network.evm]                      # exactly matching the network namespace
//! confirmations = 1
//! legacy = false
//! max_fee_per_gas = "100000000000"   # decimal u128 string
//! max_priority_fee_per_gas = "2000000000"
//! gas_cap = 2000000
//! min_native_balance = "10000000000000000"
//!
//! [[network]]
//! id = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp" # exactly 32 characters
//! schemes = ["exact"]
//! signers = ["svm-hot"]
//! rpc = [{ url_env = "SOLANA_RPC_URL_1" }, { url_env = "SOLANA_RPC_URL_2" }]
//! rpc_timeout = "2s"
//!
//! [network.svm]
//! commitment = "confirmed"           # processed, confirmed or finalized
//! max_compute_unit_price = 5000000
//! min_native_balance = 100000000
//! ```
//!
//! `eip155` references must be canonical decimal chain ids accepted by r402;
//! `solana` references must be exactly 32 characters, as r402's RPC client
//! requires.
//!
//! Relative ledger, signer-file and RPC-file paths resolve against the directory
//! containing the configuration file. Literal private keys and literal RPC URLs are
//! refused before typed parsing; only `auth.key[*].sha256` digests and
//! `cors.origins[*]` URLs are exempt for their respective rules.
//!
//! When `auth.required` is false, requests without an `Authorization` header are
//! anonymous. Outside `--dev`, validation also requires `allow_anonymous = true` as
//! an explicit acknowledgement; `allow_anonymous` does not independently control
//! whether anonymous access is active. Startup logs one warning whenever anonymous
//! access is active.
//!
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
