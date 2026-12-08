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
use r402::svm::signer::{LocalSigner, Signer as _};

use crate::chain::{EvmNetworkProbe, SvmNetworkProbe};
use crate::config::{Config, Family, Ledger};
use crate::ready::NetworkProbe;
use crate::rpc::NetworkRpc;
use crate::signer::{Signer, Signers};

/// Everything constructed below the HTTP layer.
pub struct Wired {
    /// Facilitator engine.
    pub facilitator: Facilitator,
    /// Settlement ledger.
    pub ledger: Arc<dyn SettlementLedger>,
    /// SQLite ledger whose sweep must be owned by the lifecycle.
    pub sqlite: Option<Arc<SqliteLedger>>,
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
    /// The sponsorship store could not be opened.
    #[error("sponsorship store: {source}")]
    SponsorOpen {
        /// Open error.
        source: crate::sponsor::SponsorStoreError,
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
    /// A probe provider could not be constructed.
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

fn evm_rpc_config(timeout: Duration) -> r402::evm::rpc::RpcConfig {
    r402::evm::rpc::RpcConfig {
        timeout,
        retries: 2,
        backoff_initial: Duration::from_millis(100),
        backoff_max: Duration::from_secs(1),
        sleeper: Arc::new(TokioRuntime),
        entropy: Arc::new(r402::evm::entropy::OsEntropy),
    }
}

fn svm_rpc_config(timeout: Duration) -> r402::svm::rpc::RpcConfig {
    r402::svm::rpc::RpcConfig {
        timeout,
        read_retries: 2,
        max_response_bytes: 1024 * 1024,
    }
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
    observer: Arc<dyn Observer>,
) -> Result<Wired, WiringError> {
    let clock = Arc::new(SystemClock);
    let clock_trait: Arc<dyn r402::core::time::Clock> = Arc::<SystemClock>::clone(&clock);
    let runtime = r402::facilitator::Runtime {
        clock: Arc::<SystemClock>::clone(&clock),
        sleeper: Arc::new(TokioRuntime),
        spawn: Arc::new(TokioRuntime),
    };
    let (ledger, sqlite) = build_ledger(config, Arc::<SystemClock>::clone(&clock))?;
    let sponsorship = config
        .limits
        .svm
        .ata_sponsorship
        .as_ref()
        .map(|sponsorship| {
            crate::sponsor::SponsorStore::open(
                &sponsorship.path,
                sponsorship.max_per_payer_per_day,
                clock_trait,
            )
            .map(Arc::new)
            .map_err(|source| WiringError::SponsorOpen { source })
        })
        .transpose()?;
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
    let mut probes: Vec<Arc<dyn NetworkProbe>> = Vec::new();
    if rpc.len() != config.network.len() {
        return Err(WiringError::RpcShape {
            index: rpc.len().min(config.network.len()),
        });
    }
    for (index, (network, network_rpc)) in config.network.iter().zip(rpc).enumerate() {
        let mechanism = match (&network.family, network_rpc) {
            (Family::Evm(evm), NetworkRpc::Evm { endpoints, .. }) => {
                let built = build_evm(index, network, evm, endpoints, signers)?;
                probes.push(Arc::new(built.probe));
                built.mechanism
            }
            (
                Family::Svm(svm),
                NetworkRpc::Svm {
                    endpoints, client, ..
                },
            ) => {
                let built = build_svm(
                    index,
                    network,
                    svm,
                    endpoints,
                    client,
                    signers,
                    Arc::<SystemClock>::clone(&clock),
                    sponsorship.clone(),
                )?;
                probes.push(Arc::new(built.probe));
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
        sqlite,
        probes,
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
            Ok((trait_object, Some(sqlite)))
        }
    }
}

fn build_evm(
    index: usize,
    network: &crate::config::NetworkConfig,
    evm: &crate::config::EvmConfig,
    endpoints: Vec<crate::rpc::EvmRpcEndpoint>,
    signer_map: &Signers,
) -> Result<EvmBuild, WiringError> {
    let mut parsed = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        parsed.push(endpoint.endpoint);
    }
    let main = Arc::new(
        r402::evm::rpc::RpcProvider::new(
            &network.id,
            parsed.clone(),
            evm_rpc_config(network.rpc_timeout),
        )
        .map_err(|_| WiringError::RpcShape { index })?,
    );
    let probe_main: Arc<dyn r402::evm::provider::Provider> = Arc::new(
        r402::evm::rpc::RpcProvider::new(
            &network.id,
            parsed.clone(),
            evm_rpc_config(network.rpc_timeout),
        )
        .map_err(|_| WiringError::RpcShape { index })?,
    );
    let mut probe_providers = Vec::with_capacity(parsed.len());
    for endpoint in parsed {
        probe_providers.push(
            r402::evm::rpc::RpcProvider::new(
                &network.id,
                vec![endpoint],
                evm_rpc_config(network.rpc_timeout),
            )
            .map_err(|_| WiringError::Probe {
                index,
                network: network.id.to_string(),
            })?,
        );
    }
    let provider: Arc<dyn r402::evm::provider::Provider> = main;
    let mut accounts = Vec::new();
    let mut signer_addresses = Vec::new();
    for id in &network.signers {
        let Some(Signer::Evm(signer)) = signer_map.get(id) else {
            return Err(WiringError::Signer {
                index,
                signer: id.clone(),
            });
        };
        let account = signer.account().map_err(|()| WiringError::Signer {
            index,
            signer: id.clone(),
        })?;
        signer_addresses.push(account.address());
        accounts.push(account);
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
    let mechanism = r402::evm::verify::ExactEvmFacilitator::new(
        network.id.clone(),
        r402::evm::verify::ChainConfig {
            provider: Arc::clone(&provider),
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
    let probe = EvmNetworkProbe::new(
        network.id.clone(),
        probe_providers,
        probe_main,
        signer_addresses,
        evm.min_native_balance,
    );
    Ok(EvmBuild {
        mechanism: Arc::new(mechanism),
        probe,
    })
}

struct EvmBuild {
    mechanism: Arc<dyn r402::core::mechanism::FacilitatorMechanism>,
    probe: EvmNetworkProbe,
}

struct SvmBuild {
    mechanism: Arc<dyn r402::core::mechanism::FacilitatorMechanism>,
    probe: SvmNetworkProbe,
}

#[allow(
    clippy::too_many_arguments,
    reason = "network construction needs each independent configured input"
)]
fn build_svm(
    index: usize,
    network: &crate::config::NetworkConfig,
    svm: &crate::config::SvmConfig,
    endpoints: Vec<r402::svm::rpc::RpcEndpoint>,
    client: Arc<r402::svm::rpc::RpcClient>,
    signer_map: &Signers,
    clock: Arc<dyn r402::core::time::Clock>,
    sponsorship: Option<Arc<crate::sponsor::SponsorStore>>,
) -> Result<SvmBuild, WiringError> {
    let mut signers: Vec<Arc<dyn r402::svm::signer::Signer>> = Vec::new();
    let mut signer_addresses = Vec::new();
    for id in &network.signers {
        let Some(Signer::Svm(signer)) = signer_map.get(id) else {
            return Err(WiringError::Signer {
                index,
                signer: id.clone(),
            });
        };
        signer_addresses.push(*signer.address());
        signers.push(Arc::<LocalSigner>::clone(signer));
    }
    let submitter = Arc::new(r402::svm::rpc::RpcSubmitter::new(
        Arc::<r402::svm::rpc::RpcClient>::clone(&client),
        signers,
    ));
    let provider: Arc<dyn r402::svm::provider::Provider> = client.clone();
    let mut mechanism = r402::svm::facilitator::ExactSvmFacilitator::new(
        network.id.clone(),
        provider,
        submitter,
        clock,
        r402::svm::facilitator::FacilitatorConfig {
            policy: r402::svm::verify::Policy {
                max_compute_unit_price: svm.max_compute_unit_price,
                ata_creation_sponsored: sponsorship.is_some(),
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
    if let Some(store) = sponsorship {
        mechanism = mechanism
            .sponsor_budget(store)
            .sponsor_observer(Arc::new(crate::metrics::SponsorMetrics));
    }
    let probe_main = Arc::new(
        r402::svm::rpc::RpcClient::new(
            &network.id,
            endpoints.clone(),
            svm_rpc_config(network.rpc_timeout),
        )
        .map_err(|_| WiringError::Probe {
            index,
            network: network.id.to_string(),
        })?,
    );
    let mut probe_clients = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        probe_clients.push(
            r402::svm::rpc::RpcClient::new(
                &network.id,
                vec![endpoint],
                svm_rpc_config(network.rpc_timeout),
            )
            .map_err(|_| WiringError::Probe {
                index,
                network: network.id.to_string(),
            })?,
        );
    }
    let probe = SvmNetworkProbe::new(
        network.id.clone(),
        probe_clients,
        probe_main,
        signer_addresses,
        u128::from(svm.min_native_balance),
    );
    Ok(SvmBuild {
        mechanism: Arc::new(mechanism),
        probe,
    })
}
