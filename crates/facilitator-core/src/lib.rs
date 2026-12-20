//! `facilitator-core` — runtime-independent product logic of the x402 facilitator.
//!
//! The crate owns the facilitator product configuration schema, secret-source
//! model, signer and RPC loading, chain probes, readiness computation, metric
//! events, sponsorship accounting, engine wiring and product HTTP contract.
//! r402 owns all payment-protocol behavior; this crate adds no protocol logic.
//!
//! # Non-goals
//!
//! The crate is not a runtime. It contains no listener, filesystem, process,
//! SQLite-driver, reqwest, governor or Prometheus installation code; each
//! edition injects those services. The Cloudflare Workers edition is outside
//! this pull request.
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
//! rate = 600                         # nonzero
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
//! path = "/var/lib/facilitator/sponsorship.db"  # native only; omit for workers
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
//! schemes = ["exact", "upto"]         # EVM only; either or both may be present
//! signers = ["evm-hot"]
//! rpc = [{ url_env = "BASE_RPC_URL" }, { url_file = "/run/secrets/base-rpc" }]
//! location_hint = "enam"                 # workers only; optional object placement hint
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
//! requires. EVM networks accept `exact`, `upto` or both in `schemes`; Solana
//! networks accept only `exact`. An EVM network serving both schemes uses one
//! account pool and one transaction submitter for them. `/supported.extensions`
//! contains exactly `eip2612GasSponsoring` when at least one EVM network is
//! configured and is empty for SVM-only configurations;
//! `erc20ApprovalGasSponsoring` is never advertised.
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

#![forbid(unsafe_code)]

pub mod chain;
pub mod config;
pub mod http;
pub mod metrics;
pub mod ready;
pub mod rpc;
pub mod secret;
pub mod signer;
pub mod sponsor;
pub mod wiring;
