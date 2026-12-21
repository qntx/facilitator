//! Mechanism, engine and probe construction over injected services.

use std::sync::Arc;

use r402::core::entropy::Entropy;
use r402::core::network::NetworkPattern;
use r402::core::settle::Backoff;
use r402::core::settlement::SettlementLedger;
use r402::facilitator::{Facilitator, FacilitatorBuilder, Observer};
use r402::svm::signer::{LocalSigner, Signer as _};
use r402::transport::{Endpoint, HttpTransport};

use crate::chain::{EvmNetworkProbe, SvmNetworkProbe};
use crate::config::{Config, Family};
use crate::ready::NetworkProbe;
use crate::rpc::{NetworkRpc, evm_rpc_config, svm_rpc_config};
use crate::signer::{Signer, Signers};

/// Runtime, storage, transport and observation services injected by an edition.
pub struct Services {
    /// Clock, sleeper and spawn implementation.
    pub runtime: r402::facilitator::Runtime,
    /// Shared HTTP transport.
    pub transport: Arc<dyn HttpTransport>,
    /// Shared operating-system entropy source.
    pub entropy: Arc<dyn Entropy>,
    /// Settlement ledger.
    pub ledger: Arc<dyn SettlementLedger>,
    /// Optional sponsorship budget store.
    pub sponsor: Option<Arc<dyn r402::svm::sponsor::SponsorBudget>>,
    /// Engine observer.
    pub observer: Arc<dyn Observer>,
}

impl std::fmt::Debug for Services {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Services").finish_non_exhaustive()
    }
}

/// Everything constructed below the HTTP layer.
pub struct Wired {
    /// Facilitator engine.
    pub facilitator: Facilitator,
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

/// Builds the mechanisms, engine and probes without performing network I/O.
///
/// # Errors
/// Returns [`WiringError`] when construction inputs are inconsistent or an r402 object
/// refuses its configuration.
pub fn build(
    config: &Config,
    signers: &Signers,
    rpc: Vec<NetworkRpc>,
    services: Services,
) -> Result<Wired, WiringError> {
    let max_in_flight = usize::try_from(config.settle.max_in_flight.get()).unwrap_or(usize::MAX);
    let clock = Arc::clone(&services.runtime.clock);
    let sleeper = Arc::clone(&services.runtime.sleeper);
    let mut builder = FacilitatorBuilder::new(services.runtime, Arc::clone(&services.ledger))
        .config(r402::facilitator::Config {
            settle_timeout: config.settle.timeout,
            verify_timeout: config.settle.timeout,
            backoff: Backoff {
                initial: config.settle.backoff_initial,
                max: config.settle.backoff_max,
            },
            max_in_flight,
        });
    if config
        .network
        .iter()
        .any(|network| matches!(network.family, Family::Evm(_)))
    {
        builder = builder.extension(r402::extensions::eip2612_gas::EIP2612_GAS_SPONSORING_KEY);
    }
    let mut probes: Vec<Arc<dyn NetworkProbe>> = Vec::new();
    if rpc.len() != config.network.len() {
        return Err(WiringError::RpcShape {
            index: rpc.len().min(config.network.len()),
        });
    }
    for (index, (network, network_rpc)) in config.network.iter().zip(rpc).enumerate() {
        let mechanisms = match (&network.family, network_rpc) {
            (Family::Evm(evm), NetworkRpc::Evm { endpoints, .. }) => {
                let built = build_evm(
                    index,
                    network,
                    evm,
                    endpoints,
                    &services.transport,
                    signers,
                    &sleeper,
                    &services.entropy,
                )?;
                probes.push(Arc::new(built.probe));
                built.mechanisms
            }
            (Family::Svm(svm), NetworkRpc::Svm { endpoints, .. }) => {
                let built = build_svm(
                    index,
                    network,
                    svm,
                    endpoints,
                    &services.transport,
                    signers,
                    Arc::clone(&clock),
                    &sleeper,
                    &services.entropy,
                    services.sponsor.clone(),
                )?;
                probes.push(Arc::new(built.probe));
                built.mechanisms
            }
            _ => return Err(WiringError::RpcShape { index }),
        };
        for mechanism in mechanisms {
            builder = builder.register([NetworkPattern::Exact(network.id.clone())], mechanism);
        }
    }
    let facilitator = builder
        .observer(services.observer)
        .build()
        .map_err(|source| WiringError::Engine { source })?;
    Ok(Wired {
        facilitator,
        probes,
    })
}

#[allow(
    clippy::too_many_arguments,
    reason = "network construction needs each independent configured input"
)]
fn build_evm(
    index: usize,
    network: &crate::config::NetworkConfig,
    evm: &crate::config::EvmConfig,
    endpoints: Vec<Endpoint>,
    transport: &Arc<dyn HttpTransport>,
    signer_map: &Signers,
    sleeper: &Arc<dyn r402::core::time::Sleeper>,
    entropy: &Arc<dyn Entropy>,
) -> Result<EvmBuild, WiringError> {
    let main = Arc::new(
        r402::evm::rpc::RpcProvider::new(
            &network.id,
            endpoints.clone(),
            Arc::clone(transport),
            evm_rpc_config(
                network.rpc_timeout,
                Arc::clone(sleeper),
                Arc::clone(entropy),
            ),
        )
        .map_err(|_| WiringError::RpcShape { index })?,
    );
    let mut probe_providers = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        probe_providers.push(
            r402::evm::rpc::RpcProvider::new(
                &network.id,
                vec![endpoint],
                Arc::clone(transport),
                evm_rpc_config(
                    network.rpc_timeout,
                    Arc::clone(sleeper),
                    Arc::clone(entropy),
                ),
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
    let submitter: Arc<dyn r402::evm::submitter::Submitter> = Arc::new(
        r402::evm::submitter::AccountSubmitter::new(
            accounts,
            Arc::clone(&provider),
            fee_policy,
            &network.id,
        )
        .ok_or_else(|| WiringError::EvmSubmitter {
            index,
            network: network.id.to_string(),
        })?,
    );
    let chain_config = || r402::evm::verify::ChainConfig {
        provider: Arc::clone(&provider),
        confirmations: u64::from(evm.confirmations.get()),
        legacy: evm.legacy,
        max_fee_per_gas: evm.max_fee_per_gas,
        max_priority_fee_per_gas: evm.max_priority_fee_per_gas,
        gas_cap: evm.gas_cap,
    };
    let mut mechanisms: Vec<Arc<dyn r402::core::mechanism::FacilitatorMechanism>> = Vec::new();
    for scheme in &network.schemes {
        match scheme.as_str() {
            "exact" => {
                let mechanism = r402::evm::verify::ExactEvmFacilitator::new(
                    network.id.clone(),
                    chain_config(),
                    Arc::clone(&submitter),
                )
                .map_err(|source| WiringError::EvmMechanism {
                    index,
                    network: network.id.to_string(),
                    source,
                })?;
                mechanisms.push(Arc::new(mechanism));
            }
            "upto" => {
                let mechanism = r402::evm::upto::verify::UptoEvmFacilitator::new(
                    network.id.clone(),
                    chain_config(),
                    Arc::clone(&submitter),
                )
                .map_err(|source| WiringError::EvmMechanism {
                    index,
                    network: network.id.to_string(),
                    source,
                })?;
                mechanisms.push(Arc::new(mechanism));
            }
            _ => {}
        }
    }
    let probe = EvmNetworkProbe::new(
        network.id.clone(),
        probe_providers,
        Arc::clone(&provider),
        signer_addresses,
        evm.min_native_balance,
    );
    Ok(EvmBuild { mechanisms, probe })
}

struct EvmBuild {
    mechanisms: Vec<Arc<dyn r402::core::mechanism::FacilitatorMechanism>>,
    probe: EvmNetworkProbe,
}

struct SvmBuild {
    mechanisms: Vec<Arc<dyn r402::core::mechanism::FacilitatorMechanism>>,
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
    endpoints: Vec<Endpoint>,
    transport: &Arc<dyn HttpTransport>,
    signer_map: &Signers,
    clock: Arc<dyn r402::core::time::Clock>,
    sleeper: &Arc<dyn r402::core::time::Sleeper>,
    entropy: &Arc<dyn Entropy>,
    sponsorship: Option<Arc<dyn r402::svm::sponsor::SponsorBudget>>,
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
    let client = Arc::new(
        r402::svm::rpc::RpcClient::new(
            &network.id,
            endpoints.clone(),
            Arc::clone(transport),
            svm_rpc_config(
                network.rpc_timeout,
                Arc::clone(sleeper),
                Arc::clone(entropy),
            ),
        )
        .map_err(|_| WiringError::RpcShape { index })?,
    );
    let submitter = Arc::new(r402::svm::rpc::RpcSubmitter::new(
        Arc::<r402::svm::rpc::RpcClient>::clone(&client),
        signers,
    ));
    let provider: Arc<dyn r402::svm::provider::Provider> =
        Arc::<r402::svm::rpc::RpcClient>::clone(&client);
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
    let mut probe_clients = Vec::with_capacity(endpoints.len());
    for endpoint in endpoints {
        probe_clients.push(
            r402::svm::rpc::RpcClient::new(
                &network.id,
                vec![endpoint],
                Arc::clone(transport),
                svm_rpc_config(
                    network.rpc_timeout,
                    Arc::clone(sleeper),
                    Arc::clone(entropy),
                ),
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
        Arc::clone(&client),
        signer_addresses,
        u128::from(svm.min_native_balance),
    );
    Ok(SvmBuild {
        mechanisms: vec![Arc::new(mechanism)],
        probe,
    })
}
