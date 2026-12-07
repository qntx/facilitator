//! Chain identity and signer-balance probes.

use std::time::Duration;

use r402::core::BoxFuture;
use r402::core::network::Network;
use serde::ser::SerializeStruct as _;
use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::secret::Secret;

const MAX_RESPONSE_BYTES: usize = 64 * 1024;

/// One chain probe answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    /// The chain answer matches the configured network.
    Ok,
    /// The endpoint answered a different chain identity.
    Mismatch,
    /// The endpoint could not be reached.
    Unreachable,
    /// The endpoint timed out.
    Timeout,
    /// The endpoint answer was malformed or refused.
    Malformed,
}

impl Check {
    /// Stable lowercase text used by the command-line probe report.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Mismatch => "mismatch",
            Self::Unreachable => "unreachable",
            Self::Timeout => "timeout",
            Self::Malformed => "malformed",
        }
    }
}

/// One signer balance probe answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerStatus {
    /// Signer address.
    pub address: String,
    /// Native balance when one endpoint answered it.
    pub balance: Option<u128>,
    /// Minimum required native balance.
    pub minimum: u128,
}

impl Serialize for SignerStatus {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let balance = self.balance.map(|value| value.to_string());
        let minimum = self.minimum.to_string();
        let mut state = serializer.serialize_struct("SignerStatus", 3)?;
        state.serialize_field("address", &self.address)?;
        state.serialize_field("balance", &balance)?;
        state.serialize_field("minimum", &minimum)?;
        state.end()
    }
}

/// Probe result for one network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkStatus {
    /// Chain identity result.
    pub chain: Check,
    /// Signer balance results.
    pub signers: Vec<SignerStatus>,
}

/// A probe of one configured network.
pub trait NetworkProbe: Send + Sync {
    /// The configured network.
    fn network(&self) -> &Network;
    /// Runs the chain and signer probes; individual methods are already bounded.
    fn probe(&self) -> BoxFuture<'_, NetworkStatus>;
}

/// Why one probe RPC failed. Transport errors are deliberately not carried as sources.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ProbeError {
    /// The endpoint could not be reached.
    #[error("probe endpoint unreachable")]
    Unreachable,
    /// The endpoint timed out.
    #[error("probe endpoint timed out")]
    Timeout,
    /// The endpoint answer was malformed.
    #[error("probe endpoint answer malformed")]
    Malformed,
    /// The endpoint returned a JSON-RPC error object.
    #[error("probe endpoint returned an error")]
    Rpc,
}

impl ProbeError {
    const fn check(self) -> Check {
        match self {
            Self::Unreachable => Check::Unreachable,
            Self::Timeout => Check::Timeout,
            Self::Rpc | Self::Malformed => Check::Malformed,
        }
    }
}

fn transport_error(error: &reqwest::Error) -> ProbeError {
    if error.is_timeout() {
        ProbeError::Timeout
    } else {
        ProbeError::Unreachable
    }
}

struct JsonRpc {
    http: reqwest::Client,
}

impl JsonRpc {
    fn new(timeout: Duration) -> Result<Self, ProbeError> {
        let http = reqwest::Client::builder()
            .timeout(timeout)
            .http1_only()
            .no_proxy()
            .build()
            .map_err(|_| ProbeError::Unreachable)?;
        Ok(Self { http })
    }

    async fn call(&self, url: &str, method: &str, params: Value) -> Result<Value, ProbeError> {
        let body = serde_json::json!({"jsonrpc":"2.0","id":1,"method":method,"params":params});
        let mut response = self
            .http
            .post(url)
            .json(&body)
            .send()
            .await
            .map_err(|error| transport_error(&error))?;
        if !response.status().is_success() {
            return Err(ProbeError::Unreachable);
        }
        let mut bytes = Vec::new();
        loop {
            let chunk = response
                .chunk()
                .await
                .map_err(|error| transport_error(&error))?;
            let Some(chunk) = chunk else { break };
            if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
                return Err(ProbeError::Malformed);
            }
            bytes.extend_from_slice(&chunk);
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| ProbeError::Malformed)?;
        if value.get("error").is_some() {
            return Err(ProbeError::Rpc);
        }
        value.get("result").cloned().ok_or(ProbeError::Malformed)
    }
}

fn hex_quantity(value: &Value) -> Result<u128, ProbeError> {
    let text = value.as_str().ok_or(ProbeError::Malformed)?;
    let digits = text.strip_prefix("0x").ok_or(ProbeError::Malformed)?;
    u128::from_str_radix(digits, 16).map_err(|_| ProbeError::Malformed)
}

fn combine_errors(errors: &[ProbeError]) -> Check {
    if errors.contains(&ProbeError::Timeout) {
        Check::Timeout
    } else if errors
        .iter()
        .all(|error| matches!(error, ProbeError::Malformed | ProbeError::Rpc))
    {
        Check::Malformed
    } else {
        Check::Unreachable
    }
}

/// EVM chain identity and signer balance probe.
pub struct EvmProbe {
    network: Network,
    endpoints: Vec<Secret>,
    chain_id: u64,
    signers: Vec<String>,
    minimum: u128,
    client: JsonRpc,
}

impl EvmProbe {
    /// Creates one EVM probe.
    ///
    /// # Errors
    /// Returns [`ProbeError`] when the HTTP client cannot be constructed.
    pub fn new(
        network: Network,
        endpoints: Vec<Secret>,
        chain_id: u64,
        signers: Vec<String>,
        minimum: u128,
        timeout: Duration,
    ) -> Result<Self, ProbeError> {
        let client = JsonRpc::new(timeout)?;
        Ok(Self {
            network,
            endpoints,
            chain_id,
            signers,
            minimum,
            client,
        })
    }

    async fn balance(&self, address: &str) -> Option<u128> {
        for endpoint in &self.endpoints {
            let result = self
                .client
                .call(
                    endpoint.as_str(),
                    "eth_getBalance",
                    serde_json::json!([address, "latest"]),
                )
                .await
                .and_then(|value| hex_quantity(&value));
            if let Ok(value) = result {
                return Some(value);
            }
        }
        None
    }

    async fn run(&self) -> NetworkStatus {
        let mut errors = Vec::new();
        let mut mismatched = false;
        let mut answered = 0usize;
        for endpoint in &self.endpoints {
            match self
                .client
                .call(endpoint.as_str(), "eth_chainId", serde_json::json!([]))
                .await
                .and_then(|value| hex_quantity(&value))
            {
                Ok(chain) if chain == u128::from(self.chain_id) => {
                    answered = answered.saturating_add(1);
                }
                Ok(_) => mismatched = true,
                Err(error) => errors.push(error),
            }
        }
        let chain = if mismatched {
            Check::Mismatch
        } else if answered == self.endpoints.len() && !self.endpoints.is_empty() {
            Check::Ok
        } else if errors.is_empty() {
            Check::Malformed
        } else {
            combine_errors(&errors)
        };
        let mut signers = Vec::with_capacity(self.signers.len());
        for address in &self.signers {
            signers.push(SignerStatus {
                address: address.clone(),
                balance: self.balance(address).await,
                minimum: self.minimum,
            });
        }
        NetworkStatus { chain, signers }
    }
}

impl std::fmt::Debug for EvmProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EvmProbe")
            .field("network", &self.network)
            .field("chain_id", &self.chain_id)
            .field("signers", &self.signers)
            .finish_non_exhaustive()
    }
}

impl NetworkProbe for EvmProbe {
    fn network(&self) -> &Network {
        &self.network
    }

    fn probe(&self) -> BoxFuture<'_, NetworkStatus> {
        Box::pin(async move { self.run().await })
    }
}

/// Solana genesis-hash and fee-payer balance probe.
pub struct SvmProbe {
    network: Network,
    endpoint: Secret,
    signers: Vec<String>,
    minimum: u128,
    client: JsonRpc,
}

impl SvmProbe {
    /// Creates one Solana probe.
    ///
    /// # Errors
    /// Returns [`ProbeError`] when the HTTP client cannot be constructed.
    pub fn new(
        network: Network,
        endpoint: Secret,
        signers: Vec<String>,
        minimum: u128,
        timeout: Duration,
    ) -> Result<Self, ProbeError> {
        let client = JsonRpc::new(timeout)?;
        Ok(Self {
            network,
            endpoint,
            signers,
            minimum,
            client,
        })
    }

    async fn run(&self) -> NetworkStatus {
        let chain = match self
            .client
            .call(
                self.endpoint.as_str(),
                "getGenesisHash",
                serde_json::json!([]),
            )
            .await
        {
            Ok(value) => {
                if value
                    .as_str()
                    .is_some_and(|hash| hash.starts_with(self.network.reference()))
                {
                    Check::Ok
                } else {
                    Check::Mismatch
                }
            }
            Err(error) => error.check(),
        };
        let mut signers = Vec::with_capacity(self.signers.len());
        for address in &self.signers {
            let result = self
                .client
                .call(
                    self.endpoint.as_str(),
                    "getBalance",
                    serde_json::json!([address, {"commitment":"confirmed"}]),
                )
                .await
                .and_then(|value| {
                    value
                        .get("value")
                        .and_then(Value::as_u64)
                        .map(u128::from)
                        .ok_or(ProbeError::Malformed)
                });
            signers.push(SignerStatus {
                address: address.clone(),
                balance: result.ok(),
                minimum: self.minimum,
            });
        }
        NetworkStatus { chain, signers }
    }
}

impl std::fmt::Debug for SvmProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SvmProbe")
            .field("network", &self.network)
            .field("signers", &self.signers)
            .finish_non_exhaustive()
    }
}

impl NetworkProbe for SvmProbe {
    fn network(&self) -> &Network {
        &self.network
    }

    fn probe(&self) -> BoxFuture<'_, NetworkStatus> {
        Box::pin(async move { self.run().await })
    }
}
