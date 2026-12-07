//! Loading and validating RPC endpoint secrets.

use r402::core::network::Network;

use crate::config::Config;
use crate::secret::{Env, SecretError};

/// One parsed RPC endpoint.
#[derive(Debug)]
pub enum RpcEndpoint {
    /// A redacted EVM endpoint descriptor.
    Evm(r402::evm::rpc::RpcEndpoint),
    /// A bounded Solana RPC client.
    Svm(r402::svm::rpc::RpcClient),
}

/// Parsed endpoints of one network in configured failover order.
#[derive(Debug)]
pub struct NetworkRpc {
    /// Network identifier.
    pub network: Network,
    /// Parsed endpoints.
    pub endpoints: Vec<RpcEndpoint>,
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
        let mut endpoints = Vec::new();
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
                .load(env, std::path::Path::new(""))
                .map_err(|error| RpcLoadError::Secret {
                    network_index,
                    rpc_index,
                    source: error,
                })?;
            let endpoint = match network.id.namespace() {
                "eip155" => r402::evm::rpc::RpcEndpoint::parse(secret.as_str())
                    .map(RpcEndpoint::Evm)
                    .map_err(|_| RpcLoadError::Invalid {
                        network_index,
                        rpc_index,
                    })?,
                "solana" => r402::svm::rpc::RpcClient::new(
                    secret.as_str(),
                    r402::svm::rpc::RpcConfig {
                        timeout: network.rpc_timeout,
                        read_retries: 2,
                        max_response_bytes: 1024 * 1024,
                    },
                )
                .map(RpcEndpoint::Svm)
                .map_err(|_| RpcLoadError::Invalid {
                    network_index,
                    rpc_index,
                })?,
                _ => {
                    return Err(RpcLoadError::Invalid {
                        network_index,
                        rpc_index,
                    });
                }
            };
            endpoints.push(endpoint);
        }
        networks.push(NetworkRpc {
            network: network.id.clone(),
            endpoints,
        });
    }
    Ok(networks)
}
