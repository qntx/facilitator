//! Network probes implemented over r402's chain providers.

use r402::core::BoxFuture;
use r402::core::error::{Fault, FaultKind};
use r402::core::network::Network;

use crate::ready::{Check, NetworkProbe, NetworkStatus, SignerStatus};

const fn check(fault: &Fault) -> Check {
    match fault.kind() {
        FaultKind::ChainIdentity => Check::Mismatch,
        FaultKind::Timeout => Check::Timeout,
        FaultKind::Network
        | FaultKind::Ledger
        | FaultKind::LedgerFull
        | FaultKind::Task
        | FaultKind::Randomness => Check::Unreachable,
    }
}

/// EVM chain identity and signer-balance probe.
pub struct EvmNetworkProbe {
    network: Network,
    endpoints: Vec<r402::evm::rpc::RpcProvider>,
    main: std::sync::Arc<dyn r402::evm::provider::Provider>,
    signers: Vec<alloy_primitives::Address>,
    minimum: u128,
}

impl EvmNetworkProbe {
    /// Creates one EVM network probe from already constructed providers.
    #[must_use]
    pub fn new(
        network: Network,
        endpoints: Vec<r402::evm::rpc::RpcProvider>,
        main: std::sync::Arc<dyn r402::evm::provider::Provider>,
        signers: Vec<alloy_primitives::Address>,
        minimum: u128,
    ) -> Self {
        Self {
            network,
            endpoints,
            main,
            signers,
            minimum,
        }
    }

    async fn run(&self) -> NetworkStatus {
        use r402::evm::provider::Provider as _;

        let mut endpoints = Vec::with_capacity(self.endpoints.len());
        let expected = r402::evm::networks::chain_id(&self.network);
        for provider in &self.endpoints {
            endpoints.push(match provider.chain_id().await {
                Ok(id) if Some(id) == expected => Check::Ok,
                Ok(_) => Check::Mismatch,
                Err(fault) => check(&fault),
            });
        }
        let mut signers = Vec::with_capacity(self.signers.len());
        for address in &self.signers {
            let balance = self
                .main
                .balance(*address)
                .await
                .map(|value| value.saturating_to::<u128>())
                .ok();
            signers.push(SignerStatus {
                address: format!("{address:?}"),
                balance,
                minimum: self.minimum,
            });
        }
        NetworkStatus { endpoints, signers }
    }
}

impl std::fmt::Debug for EvmNetworkProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvmNetworkProbe")
            .field("network", &self.network)
            .field("endpoints", &self.endpoints.len())
            .field("signers", &self.signers)
            .finish_non_exhaustive()
    }
}

impl NetworkProbe for EvmNetworkProbe {
    fn network(&self) -> &Network {
        &self.network
    }

    fn probe(&self) -> BoxFuture<'_, NetworkStatus> {
        Box::pin(self.run())
    }
}

/// Solana genesis-hash and signer-balance probe.
pub struct SvmNetworkProbe {
    network: Network,
    endpoints: Vec<r402::svm::rpc::RpcClient>,
    main: std::sync::Arc<r402::svm::rpc::RpcClient>,
    signers: Vec<solana_address::Address>,
    minimum: u128,
}

impl SvmNetworkProbe {
    /// Creates one Solana network probe from already constructed clients.
    #[must_use]
    pub const fn new(
        network: Network,
        endpoints: Vec<r402::svm::rpc::RpcClient>,
        main: std::sync::Arc<r402::svm::rpc::RpcClient>,
        signers: Vec<solana_address::Address>,
        minimum: u128,
    ) -> Self {
        Self {
            network,
            endpoints,
            main,
            signers,
            minimum,
        }
    }

    async fn run(&self) -> NetworkStatus {
        use r402::svm::provider::Provider as _;

        let mut endpoints = Vec::with_capacity(self.endpoints.len());
        for client in &self.endpoints {
            endpoints.push(match client.genesis_hash().await {
                Ok(hash) if hash.to_string().starts_with(self.network.reference()) => Check::Ok,
                Ok(_) => Check::Mismatch,
                Err(fault) => check(&fault),
            });
        }
        let mut signers = Vec::with_capacity(self.signers.len());
        for address in &self.signers {
            let balance = self.main.balance(address).await.map(u128::from).ok();
            signers.push(SignerStatus {
                address: address.to_string(),
                balance,
                minimum: self.minimum,
            });
        }
        NetworkStatus { endpoints, signers }
    }
}

impl std::fmt::Debug for SvmNetworkProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SvmNetworkProbe")
            .field("network", &self.network)
            .field("endpoints", &self.endpoints.len())
            .field("signers", &self.signers)
            .finish_non_exhaustive()
    }
}

impl NetworkProbe for SvmNetworkProbe {
    fn network(&self) -> &Network {
        &self.network
    }

    fn probe(&self) -> BoxFuture<'_, NetworkStatus> {
        Box::pin(self.run())
    }
}
