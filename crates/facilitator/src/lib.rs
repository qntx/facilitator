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
//! max_body_bytes = 65536             # nonzero, at most r402's JSON bound
//! request_timeout = "30s"            # one-term duration: ms, s, m or h
//!
//! [settle]
//! timeout = "20s"
//! backoff_initial = "500ms"
//! backoff_max = "4s"
//! max_in_flight = 256                # nonzero
//! shutdown_grace = "25s"
//!
//! [ledger]
//! backend = "sqlite"                 # or development-only "memory"
//! path = "/var/lib/facilitator/ledger.db"
//! capacity = 100000                  # nonzero
//! busy_timeout = "2s"
//!
//! [auth]
//! required = true
//! allow_anonymous = false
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
//! [limits.svm.ata_sponsorship]
//! enabled = false
//!
//! [cors]                             # optional; absent means no CORS middleware
//! origins = ["https://app.example"]
//!
//! [signer.evm-hot]
//! kind = "file"                      # or "env"
//! path = "/run/secrets/evm-hot.key"
//!
//! [[network]]
//! id = "eip155:8453"                 # CAIP-2; eip155 or solana only
//! schemes = ["exact"]
//! signers = ["evm-hot"]
//! rpc = [{ url_env = "BASE_RPC_URL" }, { url_file = "/run/secrets/base-rpc" }]
//! rpc_timeout = "5s"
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
//! id = "solana:5eykt4UsFv8P8NJdTREpY1vzqKqZKvdp"
//! schemes = ["exact"]
//! signers = ["svm-hot"]
//! rpc = [{ url_env = "SOLANA_RPC_URL" }]  # exactly one endpoint
//! rpc_timeout = "5s"
//!
//! [network.svm]
//! commitment = "confirmed"           # processed, confirmed or finalized
//! max_compute_unit_price = 5000000
//! min_native_balance = 100000000
//! ```
//!
//! Relative ledger, signer-file and RPC-file paths resolve against the directory
//! containing the configuration file. Literal private keys and literal RPC URLs are
//! refused before typed parsing; only `auth.key[*].sha256` digests and
//! `cors.origins[*]` URLs are exempt for their respective rules.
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
//! middleware applies, in order, the client-prefix limiter, bearer authentication,
//! the per-key limiter, the bounded body read, payment network authorization and
//! forwarding with headers unchanged. Refusals are JSON objects with one of
//! `unauthorized`, `forbidden_network`, `payload_too_large`, `rate_limited` or
//! `clients_full`; 401 responses carry `WWW-Authenticate: Bearer` and 429 responses
//! carry `Retry-After`. `GET /healthz` always answers while the process runs and
//! `GET /readyz` exposes the readiness snapshot. Every other path, including r402's
//! internal `/health`, is 404 before authentication.
//!
//! # Readiness, metrics and lifecycle
//!
//! Readiness combines a ledger sentinel write/release with concurrent chain-identity
//! and signer-balance probes. `/readyz` is 503 while draining, when the ledger or
//! engine is not ready, or when no network is ready. Startup mismatches and
//! unavailable identity probes are fatal; low signer balances are warnings. Metrics
//! use the `facilitator_` Prometheus series documented in `metrics.rs` with closed
//! label sets. The first termination signal drains the engine for
//! `settle.shutdown_grace`, stops listeners within `server.request_timeout` and
//! exits zero; a second signal forces exit one.
//!
//! # r402 additions this product waits for
//!
//! Chain identity, native balance, genesis hash, hosted discovery, testnet fixtures,
//! containers, compose/systemd units, SBOM generation and soak packaging are absent
//! here because they belong to r402 or a later packaging lane.
#![forbid(unsafe_code)]

pub mod cli;
pub mod config;
pub mod http;
pub mod lifecycle;
pub mod metrics;
pub mod probe;
pub mod ready;
pub mod rpc;
pub mod secret;
pub mod signer;
pub mod telemetry;
pub mod wiring;
