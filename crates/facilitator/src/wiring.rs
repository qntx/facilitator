//! Native service construction around the runtime-independent product wiring.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

pub use facilitator_core::wiring::Wired;
use r402::core::settlement::SettlementLedger;
use r402::facilitator::Observer;
use r402::http::runtime::{SystemClock, TokioRuntime};
use r402::ledger_sqlite::{Options, SqliteLedger};
use r402::transport::HttpTransport;

use crate::config::{Config, Ledger};
use crate::rpc::NetworkRpc;
use crate::signer::Signers;

/// Everything constructed below the HTTP layer.
pub struct Product {
    /// Runtime-independent facilitator engine and probes.
    pub wired: Wired,
    /// Settlement ledger shared with readiness.
    pub ledger: Arc<dyn SettlementLedger>,
    /// SQLite ledger whose sweep must be owned by the lifecycle.
    pub sqlite: Option<Arc<SqliteLedger>>,
    /// Native sponsorship store retained for the process lifetime.
    pub sponsorship: Option<Arc<crate::sponsor::SponsorStore>>,
}

impl std::fmt::Debug for Product {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Product")
            .field("wired", &self.wired)
            .field("sponsorship", &self.sponsorship.is_some())
            .finish_non_exhaustive()
    }
}

/// Why native wiring failed. Variants name stores and wrap the core construction error.
#[derive(Debug, thiserror::Error)]
pub enum WiringError {
    /// The SQLite ledger could not be opened.
    #[error("ledger sqlite: {source}")]
    LedgerOpen {
        /// Open error.
        source: r402::ledger_sqlite::OpenError,
    },
    /// The sponsorship store could not be opened.
    #[error("sponsorship store: {source}")]
    SponsorOpen {
        /// Open error.
        source: crate::sponsor::SponsorStoreError,
    },
    /// Runtime-independent wiring failed.
    #[error("{source}")]
    Core {
        /// Core wiring error.
        source: facilitator_core::wiring::WiringError,
    },
}

/// Starts the SQLite ledger sweep task: every minute, at most 10 000 rows.
#[must_use]
pub fn spawn_sweep(ledger: Arc<SqliteLedger>) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if let Err(error) = ledger.sweep(10_000).await {
                tracing::warn!(%error, "ledger sweep failed");
                crate::metrics::record_ledger_error(crate::metrics::LedgerErrorSource::Sweep);
            }
        }
    })
}

/// Builds the ledger, mechanisms, engine and probes without performing network I/O.
///
/// # Errors
/// Returns [`WiringError`] when construction inputs are inconsistent or an r402 object
/// refuses its configuration.
pub fn build(
    config: &Config,
    signers: &Signers,
    rpc: Vec<NetworkRpc>,
    transport: &Arc<dyn HttpTransport>,
    observer: Arc<dyn Observer>,
) -> Result<Product, WiringError> {
    let clock: Arc<dyn r402::core::time::Clock> = Arc::new(SystemClock);
    let runtime = r402::facilitator::Runtime {
        clock: Arc::clone(&clock),
        sleeper: Arc::new(TokioRuntime),
        spawn: Arc::new(TokioRuntime),
    };
    let (ledger, sqlite) = build_ledger(config, Arc::clone(&clock))?;
    let sponsorship = config
        .limits
        .svm
        .ata_sponsorship
        .as_ref()
        .map(|sponsorship| {
            crate::sponsor::SponsorStore::open(
                &sponsorship.path,
                Arc::clone(&clock),
                crate::sponsor::SponsorLimits {
                    per_payer: sponsorship.max_per_payer_per_day.get(),
                    payers_per_day: facilitator_core::sponsor::MAX_PAYERS_PER_DAY,
                },
            )
            .map(Arc::new)
            .map_err(|source| WiringError::SponsorOpen { source })
        })
        .transpose()?;
    let sponsor: Option<Arc<dyn r402::svm::sponsor::SponsorBudget>> =
        sponsorship
            .as_ref()
            .map(|store| -> Arc<dyn r402::svm::sponsor::SponsorBudget> {
                Arc::<crate::sponsor::SponsorStore>::clone(store)
            });
    let wired = facilitator_core::wiring::build(
        config,
        signers,
        rpc,
        facilitator_core::wiring::Services {
            runtime,
            transport: Arc::clone(transport),
            ledger: Arc::clone(&ledger),
            sponsor,
            observer,
        },
    )
    .map_err(|source| WiringError::Core { source })?;
    Ok(Product {
        wired,
        ledger,
        sqlite,
        sponsorship,
    })
}

type LedgerParts = (Arc<dyn SettlementLedger>, Option<Arc<SqliteLedger>>);

fn build_ledger(
    config: &Config,
    clock: Arc<dyn r402::core::time::Clock>,
) -> Result<LedgerParts, WiringError> {
    match &config.ledger {
        Ledger::Memory { capacity } => {
            let capacity = usize::try_from(capacity.get()).unwrap_or(usize::MAX);
            Ok((
                Arc::new(r402::core::ledger::MemoryLedger::new(capacity, clock)),
                None,
            ))
        }
        Ledger::Sqlite {
            path,
            capacity,
            busy_timeout,
        } => {
            let options = Options {
                capacity: usize::try_from(capacity.get()).unwrap_or(usize::MAX),
                busy_timeout: *busy_timeout,
                queue: NonZeroUsize::new(1024).unwrap_or(NonZeroUsize::MIN),
            };
            let ledger = Arc::new(
                SqliteLedger::open(path, options, clock)
                    .map_err(|source| WiringError::LedgerOpen { source })?,
            );
            Ok((Arc::<SqliteLedger>::clone(&ledger), Some(ledger)))
        }
    }
}
