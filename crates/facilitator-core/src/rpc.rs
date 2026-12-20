//! Loading and validating RPC endpoint secrets.

use std::sync::Arc;
use std::time::Duration;

use r402::core::entropy::Entropy;
use r402::core::network::Network;

use crate::config::Config;
use crate::secret::{SecretError, SecretStore};

pub(crate) const EVM_RPC_RETRIES: usize = 2;
pub(crate) const EVM_BACKOFF_INITIAL: Duration = Duration::from_millis(100);
pub(crate) const EVM_BACKOFF_MAX: Duration = Duration::from_secs(1);
pub(crate) const SVM_RPC_READ_RETRIES: u8 = 2;
pub(crate) const RPC_MAX_RESPONSE_BYTES: usize = 1024 * 1024;
pub(crate) const SVM_READ_BACKOFF_BASE_MAX: Duration = Duration::from_millis(249);

pub(crate) fn evm_rpc_config(
    timeout: Duration,
    sleeper: Arc<dyn r402::core::time::Sleeper>,
    entropy: Arc<dyn Entropy>,
) -> r402::evm::rpc::RpcConfig {
    r402::evm::rpc::RpcConfig {
        timeout,
        retries: EVM_RPC_RETRIES,
        backoff_initial: EVM_BACKOFF_INITIAL,
        backoff_max: EVM_BACKOFF_MAX,
        max_response_bytes: RPC_MAX_RESPONSE_BYTES,
        sleeper,
        entropy,
    }
}

pub(crate) fn svm_rpc_config(
    timeout: Duration,
    sleeper: Arc<dyn r402::core::time::Sleeper>,
    entropy: Arc<dyn Entropy>,
) -> r402::svm::rpc::RpcConfig {
    r402::svm::rpc::RpcConfig {
        timeout,
        read_retries: SVM_RPC_READ_RETRIES,
        max_response_bytes: RPC_MAX_RESPONSE_BYTES,
        sleeper,
        entropy,
    }
}

pub(crate) fn evm_max_retry_backoff() -> Option<Duration> {
    let mut total = Duration::ZERO;
    for attempt in 0..EVM_RPC_RETRIES {
        let shift = u32::try_from(attempt).ok()?;
        let multiplier = 1u32.checked_shl(shift)?;
        let backoff = EVM_BACKOFF_INITIAL
            .saturating_mul(multiplier)
            .min(EVM_BACKOFF_MAX);
        total = total.checked_add(backoff)?;
    }
    Some(total)
}

pub(crate) fn svm_max_retry_backoff() -> Option<Duration> {
    let mut total = Duration::ZERO;
    for attempt in 0..u32::from(SVM_RPC_READ_RETRIES) {
        total = total.checked_add(SVM_READ_BACKOFF_BASE_MAX.checked_mul(attempt + 1)?)?;
    }
    Some(total)
}

/// Parsed endpoints of one network.
#[derive(Debug)]
pub enum NetworkRpc {
    /// EVM endpoints in configured failover order.
    Evm {
        /// Network identifier.
        network: Network,
        /// Parsed endpoints.
        endpoints: Vec<r402::transport::Endpoint>,
    },
    /// Solana endpoints in configured failover order.
    Svm {
        /// Network identifier.
        network: Network,
        /// Parsed endpoints.
        endpoints: Vec<r402::transport::Endpoint>,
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
    pub const fn endpoint_count(&self) -> usize {
        match self {
            Self::Evm { endpoints, .. } | Self::Svm { endpoints, .. } => endpoints.len(),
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

const fn invalid_endpoint(network_index: usize, rpc_index: usize) -> RpcLoadError {
    RpcLoadError::Invalid {
        network_index,
        rpc_index,
    }
}

/// Loads every RPC endpoint secret and parses it as a redacted transport endpoint.
///
/// # Errors
/// Returns [`RpcLoadError`] without echoing endpoint contents.
pub fn load(config: &Config, store: &dyn SecretStore) -> Result<Vec<NetworkRpc>, RpcLoadError> {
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
            let secret = store
                .load(&secret_source)
                .map_err(|error| RpcLoadError::Secret {
                    network_index,
                    rpc_index,
                    source: error,
                })?;
            match network.family {
                crate::config::Family::Evm(_) => {
                    let endpoint = r402::transport::Endpoint::parse(secret.as_str())
                        .map_err(|_| invalid_endpoint(network_index, rpc_index))?;
                    evm_endpoints.push(endpoint);
                }
                crate::config::Family::Svm(_) => {
                    let endpoint = r402::transport::Endpoint::parse(secret.as_str())
                        .map_err(|_| invalid_endpoint(network_index, rpc_index))?;
                    svm_endpoints.push(endpoint);
                }
            }
        }
        let item = match network.family {
            crate::config::Family::Evm(_) => NetworkRpc::Evm {
                network: network.id.clone(),
                endpoints: evm_endpoints,
            },
            crate::config::Family::Svm(_) => NetworkRpc::Svm {
                network: network.id.clone(),
                endpoints: svm_endpoints,
            },
        };
        networks.push(item);
    }
    Ok(networks)
}
