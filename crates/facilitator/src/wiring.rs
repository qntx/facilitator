//! Ledger, mechanism, engine, probe and sweep construction.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use r402::core::network::NetworkPattern;
use r402::core::settle::Backoff;
use r402::core::settlement::SettlementLedger;
use r402::facilitator::{Facilitator, FacilitatorBuilder, Observer};
use r402::http::runtime::{SystemClock, TokioRuntime};
use r402::ledger_sqlite::{Options, SqliteLedger};
use r402::svm::signer::Signer as _;

use crate::config::{Config, Family, Ledger};
use crate::probe::{EvmProbe, NetworkProbe, SvmProbe};
use crate::rpc::NetworkRpc;
use crate::signer::{Signer, Signers};

/// Everything constructed below the HTTP layer.
pub struct Wired {
    /// Facilitator engine.
    pub facilitator: Facilitator,
    /// Settlement ledger.
    pub ledger: Arc<dyn SettlementLedger>,
    /// Owned ledger sweep task for the SQLite backend.
    pub sweeper: Option<tokio::task::JoinHandle<()>>,
    /// Network probes in configuration order.
    pub probes: Vec<Arc<dyn NetworkProbe>>,
}

impl std::fmt::Debug for Wired {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Wired")
            .field("facilitator", &self.facilitator)
            .field("probes", &self.probes.len())
            .finish_non_exhaustive()
    }
}

/// Why wiring failed. Variants name networks and indexes, never URLs or keys.
#[derive(Debug, thiserror::Error)]
pub enum WiringError {
    /// The SQLite ledger could not be opened.
    #[error("ledger sqlite: {source}")]
    LedgerOpen {
        /// Open error.
        source: r402::ledger_sqlite::OpenError,
    },
    /// The loaded RPC values do not match the network configuration.
    #[error("network[{index}] RPC family or count does not match configuration")]
    RpcShape {
        /// Network index.
        index: usize,
    },
    /// A referenced signer is absent or has the wrong family.
    #[error("network[{index}] signer {signer} is unavailable for its family")]
    Signer {
        /// Network index.
        index: usize,
        /// Signer id.
        signer: String,
    },
    /// An EVM submitter could not be constructed.
    #[error("network[{index}] {network}: EVM submitter cannot be constructed")]
    EvmSubmitter {
        /// Network index.
        index: usize,
        /// Network identifier.
        network: String,
    },
    /// An EVM mechanism is inconsistent.
    #[error("network[{index}] {network}: {source}")]
    EvmMechanism {
        /// Network index.
        index: usize,
        /// Network identifier.
        network: String,
        /// r402 configuration error.
        source: r402::evm::verify::InvalidChainConfig,
    },
    /// An SVM mechanism is inconsistent.
    #[error("network[{index}] {network}: {source}")]
    SvmMechanism {
        /// Network index.
        index: usize,
        /// Network identifier.
        network: String,
        /// r402 configuration error.
        source: r402::svm::facilitator::ConfigError,
    },
    /// A probe HTTP client could not be constructed.
    #[error("network[{index}] {network}: probe cannot be constructed")]
    Probe {
        /// Network index.
        index: usize,
        /// Network identifier.
        network: String,
    },
    /// The engine could not be built.
    #[error("engine: {source}")]
    Engine {
        /// r402 build error.
        source: r402::facilitator::BuildError,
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
    signers: Signers,
    rpc: Vec<NetworkRpc>,
    observer: Arc<dyn Observer>,
) -> Result<Wired, WiringError> {
    let clock = Arc::new(SystemClock);
    let runtime = r402::facilitator::Runtime {
        clock: Arc::<SystemClock>::clone(&clock),
        sleeper: Arc::new(TokioRuntime),
        spawn: Arc::new(TokioRuntime),
    };
    let (ledger, sweeper) = build_ledger(config, Arc::<SystemClock>::clone(&clock))?;
    let max_in_flight = usize::try_from(config.settle.max_in_flight.get()).unwrap_or(usize::MAX);
    let mut builder =
        FacilitatorBuilder::new(runtime, Arc::clone(&ledger)).config(r402::facilitator::Config {
            settle_timeout: config.settle.timeout,
            verify_timeout: config.settle.timeout,
            backoff: Backoff {
                initial: config.settle.backoff_initial,
                max: config.settle.backoff_max,
            },
            max_in_flight,
        });
    let mut signer_map = signers.into_inner();
    let mut probes: Vec<Arc<dyn NetworkProbe>> = Vec::new();
    if rpc.len() != config.network.len() {
        return Err(WiringError::RpcShape {
            index: rpc.len().min(config.network.len()),
        });
    }
    for (index, (network, network_rpc)) in config.network.iter().zip(rpc).enumerate() {
        let mechanism = match (&network.family, network_rpc) {
            (Family::Evm(evm), NetworkRpc::Evm { endpoints, .. }) => {
                let built = build_evm(
                    index,
                    network,
                    evm,
                    endpoints,
                    &mut signer_map,
                    Arc::new(TokioRuntime),
                )?;
                probes.push(Arc::new(
                    EvmProbe::new(
                        network.id.clone(),
                        built.urls,
                        built.chain_id,
                        built.signer_addresses,
                        evm.min_native_balance,
                        network.rpc_timeout,
                    )
                    .map_err(|_| WiringError::Probe {
                        index,
                        network: network.id.to_string(),
                    })?,
                ));
                built.mechanism
            }
            (Family::Svm(svm), NetworkRpc::Svm { client, url, .. }) => {
                let built = build_svm(
                    index,
                    network,
                    svm,
                    client,
                    &mut signer_map,
                    Arc::<SystemClock>::clone(&clock),
                    config.limits.svm.ata_sponsorship.enabled,
                )?;
                probes.push(Arc::new(
                    SvmProbe::new(
                        network.id.clone(),
                        url,
                        built.signer_addresses,
                        u128::from(svm.min_native_balance),
                        network.rpc_timeout,
                    )
                    .map_err(|_| WiringError::Probe {
                        index,
                        network: network.id.to_string(),
                    })?,
                ));
                built.mechanism
            }
            _ => return Err(WiringError::RpcShape { index }),
        };
        builder = builder.register([NetworkPattern::Exact(network.id.clone())], mechanism);
    }
    let facilitator = builder
        .observer(observer)
        .build()
        .map_err(|source| WiringError::Engine { source })?;
    Ok(Wired {
        facilitator,
        ledger,
        sweeper,
        probes,
    })
}

type LedgerParts = (
    Arc<dyn SettlementLedger>,
    Option<tokio::task::JoinHandle<()>>,
);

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
            let queue = usize::try_from(config.settle.max_in_flight.get()).unwrap_or(usize::MAX);
            let queue = NonZeroUsize::new(queue).unwrap_or(NonZeroUsize::MAX);
            let sqlite = Arc::new(
                SqliteLedger::open(
                    path,
                    Options {
                        capacity: usize::try_from(capacity.get()).unwrap_or(usize::MAX),
                        queue,
                        busy_timeout: *busy_timeout,
                    },
                    clock,
                )
                .map_err(|source| WiringError::LedgerOpen { source })?,
            );
            let trait_object: Arc<dyn SettlementLedger> = Arc::<SqliteLedger>::clone(&sqlite);
            Ok((trait_object, Some(spawn_sweep(sqlite))))
        }
    }
}

fn build_evm(
    index: usize,
    network: &crate::config::NetworkConfig,
    evm: &crate::config::EvmConfig,
    endpoints: Vec<crate::rpc::EvmRpcEndpoint>,
    signer_map: &mut std::collections::BTreeMap<String, Signer>,
    sleeper: Arc<dyn r402::core::time::Sleeper>,
) -> Result<EvmBuild, WiringError> {
    let mut parsed = Vec::with_capacity(endpoints.len());
    let mut urls = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        parsed.push(endpoint.endpoint);
        urls.push(endpoint.url);
    }
    let provider: Arc<dyn r402::evm::provider::Provider> = Arc::new(
        r402::evm::rpc::RpcProvider::new(
            parsed,
            r402::evm::rpc::RpcConfig {
                timeout: network.rpc_timeout,
                retries: 2,
                backoff_initial: Duration::from_millis(100),
                backoff_max: Duration::from_secs(1),
                sleeper,
                entropy: Arc::new(r402::evm::entropy::OsEntropy),
            },
        )
        .map_err(|_| WiringError::RpcShape { index })?,
    );
    let mut accounts = Vec::new();
    let mut signer_addresses = Vec::new();
    for id in &network.signers {
        let Some(Signer::Evm(account)) = signer_map.remove(id) else {
            return Err(WiringError::Signer {
                index,
                signer: id.clone(),
            });
        };
        signer_addresses.push(format!("{:?}", account.address()));
        accounts.push(*account);
    }
    let fee_policy = r402::evm::submitter::FeePolicy {
        max_fee_per_gas: evm.max_fee_per_gas,
        max_priority_fee_per_gas: evm.max_priority_fee_per_gas,
        legacy: evm.legacy,
    };
    let submitter = r402::evm::submitter::AccountSubmitter::new(
        accounts,
        Arc::clone(&provider),
        fee_policy,
        &network.id,
    )
    .ok_or_else(|| WiringError::EvmSubmitter {
        index,
        network: network.id.to_string(),
    })?;
    let chain_id = submitter.chain_id();
    let mechanism = r402::evm::verify::ExactEvmFacilitator::new(
        network.id.clone(),
        r402::evm::verify::ChainConfig {
            provider,
            confirmations: u64::from(evm.confirmations.get()),
            legacy: evm.legacy,
            max_fee_per_gas: evm.max_fee_per_gas,
            max_priority_fee_per_gas: evm.max_priority_fee_per_gas,
            gas_cap: evm.gas_cap,
        },
        Arc::new(submitter),
    )
    .map_err(|source| WiringError::EvmMechanism {
        index,
        network: network.id.to_string(),
        source,
    })?;
    Ok(EvmBuild {
        mechanism: Arc::new(mechanism),
        urls,
        signer_addresses,
        chain_id,
    })
}

struct EvmBuild {
    mechanism: Arc<dyn r402::core::mechanism::FacilitatorMechanism>,
    urls: Vec<crate::secret::Secret>,
    signer_addresses: Vec<String>,
    chain_id: u64,
}

struct SvmBuild {
    mechanism: Arc<dyn r402::core::mechanism::FacilitatorMechanism>,
    signer_addresses: Vec<String>,
}

fn build_svm(
    index: usize,
    network: &crate::config::NetworkConfig,
    svm: &crate::config::SvmConfig,
    client: Arc<r402::svm::rpc::RpcClient>,
    signer_map: &mut std::collections::BTreeMap<String, Signer>,
    clock: Arc<dyn r402::core::time::Clock>,
    ata_creation_sponsored: bool,
) -> Result<SvmBuild, WiringError> {
    let mut signers: Vec<Arc<dyn r402::svm::signer::Signer>> = Vec::new();
    let mut signer_addresses = Vec::new();
    for id in &network.signers {
        let Some(Signer::Svm(signer)) = signer_map.remove(id) else {
            return Err(WiringError::Signer {
                index,
                signer: id.clone(),
            });
        };
        signer_addresses.push(signer.address().to_string());
        signers.push(Arc::new(*signer));
    }
    let submitter = Arc::new(r402::svm::rpc::RpcSubmitter::new(
        Arc::<r402::svm::rpc::RpcClient>::clone(&client),
        signers,
    ));
    let provider: Arc<dyn r402::svm::provider::Provider> = client;
    let mechanism = r402::svm::facilitator::ExactSvmFacilitator::new(
        network.id.clone(),
        provider,
        submitter,
        clock,
        r402::svm::facilitator::FacilitatorConfig {
            policy: r402::svm::verify::Policy {
                max_compute_unit_price: svm.max_compute_unit_price,
                ata_creation_sponsored,
                ..r402::svm::verify::Policy::default()
            },
            commitment: svm.commitment,
        },
    )
    .map_err(|source| WiringError::SvmMechanism {
        index,
        network: network.id.to_string(),
        source,
    })?;
    Ok(SvmBuild {
        mechanism: Arc::new(mechanism),
        signer_addresses,
    })
}
