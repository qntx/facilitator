//! Loading and validating RPC endpoint secrets.

use std::sync::Arc;

use r402::core::network::Network;

use crate::config::Config;
use crate::secret::{Env, SecretError};

/// One parsed EVM RPC endpoint.
#[derive(Debug)]
pub struct EvmRpcEndpoint {
    /// Parsed redacted endpoint descriptor.
    pub endpoint: r402::evm::rpc::RpcEndpoint,
}

/// Parsed endpoints of one network.
#[derive(Debug)]
pub enum NetworkRpc {
    /// EVM endpoints in configured failover order.
    Evm {
        /// Network identifier.
        network: Network,
        /// Parsed endpoints.
        endpoints: Vec<EvmRpcEndpoint>,
    },
    /// Solana endpoints in configured failover order and their bounded client.
    Svm {
        /// Network identifier.
        network: Network,
        /// Parsed endpoints.
        endpoints: Vec<r402::svm::rpc::RpcEndpoint>,
        /// Bounded Solana RPC client.
        client: Arc<r402::svm::rpc::RpcClient>,
    },
}

impl NetworkRpc {
    /// The network identifier.
    #[must_use]
    pub const fn network(&self) -> &Network {
        match self {
            Self::Evm { network, .. } | Self::Svm { network, .. } => network,
        }
    }

    /// Number of configured endpoints represented by this value.
    #[must_use]
    pub fn endpoint_count(&self) -> usize {
        match self {
            Self::Evm { endpoints, .. } => endpoints.len(),
            Self::Svm { endpoints, .. } => endpoints.len(),
        }
    }
}

/// Why RPC endpoint loading failed.
#[derive(Debug, thiserror::Error)]
pub enum RpcLoadError {
    /// An endpoint secret could not be loaded.
    #[error("network[{network_index}].rpc[{rpc_index}] secret: {source}")]
    Secret {
        /// Network array index.
        network_index: usize,
        /// RPC array index.
        rpc_index: usize,
        /// Secret loading error.
        source: SecretError,
    },
    /// An endpoint value is not a valid RPC URL for its family.
    #[error("network[{network_index}].rpc[{rpc_index}] is not a valid RPC endpoint")]
    Invalid {
        /// Network array index.
        network_index: usize,
        /// RPC array index.
        rpc_index: usize,
    },
}

/// Loads every RPC endpoint secret and parses it with the family-specific r402 type.
///
/// # Errors
/// Returns [`RpcLoadError`] without echoing endpoint contents.
pub fn load(config: &Config, env: &dyn Env) -> Result<Vec<NetworkRpc>, RpcLoadError> {
    let mut networks = Vec::new();
    for (network_index, network) in config.network.iter().enumerate() {
        let mut evm_endpoints = Vec::new();
        let mut svm_endpoints = Vec::new();
        for (rpc_index, source) in network.rpc.iter().enumerate() {
            let secret_source = match source {
                crate::config::RpcSource::UrlEnv(var) => {
                    crate::secret::SecretSource::Env { var: var.clone() }
                }
                crate::config::RpcSource::UrlFile(path) => {
                    crate::secret::SecretSource::File { path: path.clone() }
                }
            };
            let secret = secret_source
                .load(env)
                .map_err(|error| RpcLoadError::Secret {
                    network_index,
                    rpc_index,
                    source: error,
                })?;
            match network.family {
                crate::config::Family::Evm(_) => {
                    let endpoint =
                        r402::evm::rpc::RpcEndpoint::parse(secret.as_str()).map_err(|_| {
                            RpcLoadError::Invalid {
                                network_index,
                                rpc_index,
                            }
                        })?;
                    evm_endpoints.push(EvmRpcEndpoint { endpoint });
                }
                crate::config::Family::Svm(_) => {
                    let endpoint =
                        r402::svm::rpc::RpcEndpoint::parse(secret.as_str()).map_err(|_| {
                            RpcLoadError::Invalid {
                                network_index,
                                rpc_index,
                            }
                        })?;
                    svm_endpoints.push(endpoint);
                }
            }
        }
        let item = match network.family {
            crate::config::Family::Evm(_) => NetworkRpc::Evm {
                network: network.id.clone(),
                endpoints: evm_endpoints,
            },
            crate::config::Family::Svm(_) => {
                let client = r402::svm::rpc::RpcClient::new(
                    &network.id,
                    svm_endpoints.clone(),
                    r402::svm::rpc::RpcConfig {
                        timeout: network.rpc_timeout,
                        read_retries: 2,
                        max_response_bytes: 1024 * 1024,
                    },
                )
                .map_err(|_| RpcLoadError::Invalid {
                    network_index,
                    rpc_index: 0,
                })?;
                NetworkRpc::Svm {
                    network: network.id.clone(),
                    endpoints: svm_endpoints,
                    client: Arc::new(client),
                }
            }
        };
        networks.push(item);
    }
    Ok(networks)
}
