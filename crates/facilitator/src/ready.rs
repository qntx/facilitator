//! Readiness snapshots, ledger sentinel probes and refresh tasks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use r402::core::BoxFuture;
use r402::core::network::Network;
use r402::core::settlement::{Reservation, SettlementKey, SettlementLedger};
use r402::facilitator::Facilitator;
use serde::Serialize;
use serde::Serializer;
use serde::ser::SerializeStruct as _;

use crate::metrics::{self, ProbeKind};

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const SENTINEL_TTL: Duration = Duration::from_secs(60);

/// One chain probe answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Check {
    /// The endpoint proved the configured chain identity.
    Ok,
    /// The endpoint answered a different chain identity.
    Mismatch,
    /// The endpoint could not be reached or answered unusably.
    Unreachable,
    /// The endpoint timed out.
    Timeout,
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
        }
    }
}

/// One signer balance probe answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignerStatus {
    /// Signer address.
    pub address: String,
    /// Native balance when the main endpoint set answered it.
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
    /// One result per configured endpoint, in configuration order.
    pub endpoints: Vec<Check>,
    /// Signer balance results.
    pub signers: Vec<SignerStatus>,
}

impl NetworkStatus {
    /// The network-level chain verdict: any mismatch wins, then one proven
    /// endpoint is sufficient, then a timeout is reported before unreachable.
    #[must_use]
    pub fn chain(&self) -> Check {
        if self.endpoints.contains(&Check::Mismatch) {
            Check::Mismatch
        } else if self.endpoints.contains(&Check::Ok) {
            Check::Ok
        } else if self.endpoints.contains(&Check::Timeout) {
            Check::Timeout
        } else {
            Check::Unreachable
        }
    }
}

/// A probe of one configured network.
pub trait NetworkProbe: Send + Sync {
    /// The configured network.
    fn network(&self) -> &Network;
    /// Runs the chain and signer probes; individual methods are already bounded.
    fn probe(&self) -> BoxFuture<'_, NetworkStatus>;
}

/// Readiness of one configured network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkSnapshot {
    /// CAIP-2 network identifier.
    pub id: String,
    /// Whether chain identity and every signer balance satisfy their minimums.
    pub ready: bool,
    /// Network-level chain verdict.
    pub chain: Check,
    /// One result per configured endpoint, in configuration order.
    pub endpoints: Vec<Check>,
    /// Signer balance results.
    pub signers: Vec<SignerStatus>,
}

/// One readiness snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    /// Whether the settlement ledger passed its sentinel probe.
    pub ledger: bool,
    /// Networks in configuration order.
    pub networks: Vec<NetworkSnapshot>,
}

/// Computes readiness from the ledger and network probes.
pub struct Readiness {
    ledger: Arc<dyn SettlementLedger>,
    probes: Vec<Arc<dyn NetworkProbe>>,
    counter: AtomicU64,
}

impl std::fmt::Debug for Readiness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Readiness")
            .field("probes", &self.probes.len())
            .finish_non_exhaustive()
    }
}

impl Readiness {
    /// Creates a readiness computer.
    #[must_use]
    pub fn new(ledger: Arc<dyn SettlementLedger>, probes: Vec<Arc<dyn NetworkProbe>>) -> Self {
        Self {
            ledger,
            probes,
            counter: AtomicU64::new(0),
        }
    }

    /// Runs the ledger probe, statistics sample and every network probe concurrently.
    pub async fn snapshot(&self) -> Snapshot {
        let ledger = self.probe_ledger().await;
        match self.ledger.stats().await {
            Ok(stats) => metrics::set_ledger_stats(&stats),
            Err(_) => metrics::record_ledger_error(metrics::LedgerErrorSource::Stats),
        }
        let mut set = tokio::task::JoinSet::new();
        for (index, probe) in self.probes.iter().enumerate() {
            let probe = Arc::clone(probe);
            let id = probe.network().to_string();
            set.spawn(async move { (index, id, probe.probe().await) });
        }
        let mut networks = Vec::new();
        while let Some(result) = set.join_next().await {
            if let Ok((index, id, status)) = result {
                networks.push((index, network_snapshot(id, status)));
            }
        }
        networks.sort_by_key(|(index, _)| *index);
        let networks = networks
            .into_iter()
            .map(|(_, snapshot)| snapshot)
            .collect::<Vec<_>>();
        let snapshot = Snapshot { ledger, networks };
        metrics::set_ready("ledger", snapshot.ledger);
        snapshot
    }

    /// Starts the five-second refresher with `first` as the initial published snapshot.
    pub fn start(
        self: Arc<Self>,
        engine: Facilitator,
        first: Snapshot,
    ) -> (
        tokio::sync::watch::Receiver<Arc<Snapshot>>,
        tokio::task::JoinHandle<()>,
    ) {
        metrics::set_ready("engine", engine.is_accepting());
        let (sender, receiver) = tokio::sync::watch::channel(Arc::new(first));
        let join = tokio::spawn(refresh_loop(self, engine, sender));
        (receiver, join)
    }

    async fn probe_ledger(&self) -> bool {
        let sequence = self.counter.fetch_add(1, Ordering::Relaxed);
        let key = SettlementKey::new(format!(
            "facilitator-readiness:{}:{sequence}",
            std::process::id()
        ));
        let reservation = self.ledger.reserve(&key, None, SENTINEL_TTL).await;
        let ready = match reservation {
            Ok(Reservation::Acquired(lease)) => self.ledger.release(&lease).await.is_ok(),
            _ => false,
        };
        if !ready {
            metrics::record_ledger_error(metrics::LedgerErrorSource::Probe);
        }
        metrics::set_ready("ledger", ready);
        ready
    }
}

async fn refresh_loop(
    readiness: Arc<Readiness>,
    engine: Facilitator,
    sender: tokio::sync::watch::Sender<Arc<Snapshot>>,
) {
    loop {
        tokio::time::sleep(REFRESH_INTERVAL).await;
        let snapshot = Arc::new(readiness.snapshot().await);
        metrics::set_ready("engine", engine.is_accepting());
        if sender.send(snapshot).is_err() {
            return;
        }
    }
}

fn network_snapshot(id: String, status: NetworkStatus) -> NetworkSnapshot {
    let chain = status.chain();
    let signers_ready = status.signers.iter().all(|signer| {
        signer
            .balance
            .is_some_and(|balance| balance >= signer.minimum)
    });
    let ready = matches!(chain, Check::Ok) && signers_ready;
    for endpoint in &status.endpoints {
        if !matches!(endpoint, Check::Ok) {
            metrics::record_probe_failure(&id, ProbeKind::ChainIdentity);
        }
    }
    for signer in &status.signers {
        if let Some(balance) = signer.balance {
            metrics::set_signer_balance(&id, &signer.address, balance);
        } else {
            metrics::record_probe_failure(&id, ProbeKind::Balance);
        }
    }
    metrics::set_ready(&id, ready);
    NetworkSnapshot {
        id,
        ready,
        chain,
        endpoints: status.endpoints,
        signers: status.signers,
    }
}

/// HTTP-style readiness answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadyStatus {
    /// HTTP 200.
    Ok,
    /// HTTP 503.
    ServiceUnavailable,
}

impl ReadyStatus {
    /// Numeric HTTP status code.
    #[must_use]
    pub const fn code(self) -> u16 {
        match self {
            Self::Ok => 200,
            Self::ServiceUnavailable => 503,
        }
    }
}

/// Computes the readiness status and JSON body without performing I/O.
#[must_use]
pub fn status(
    snapshot: &Snapshot,
    draining: bool,
    engine_accepting: bool,
) -> (ReadyStatus, serde_json::Value) {
    let any_network_ready = snapshot.networks.iter().any(|network| network.ready);
    let ready = !draining && snapshot.ledger && engine_accepting && any_network_ready;
    let body = serde_json::json!({
        "ready": ready,
        "draining": draining,
        "ledger": snapshot.ledger,
        "engine": engine_accepting,
        "networks": snapshot.networks,
    });
    (
        if ready {
            ReadyStatus::Ok
        } else {
            ReadyStatus::ServiceUnavailable
        },
        body,
    )
}

/// Why startup cannot continue.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum StartupError {
    /// A network endpoint answered the wrong chain identity.
    #[error("network {network} chain identity mismatch")]
    ChainIdentity {
        /// Network identifier.
        network: String,
    },
    /// No endpoint of a network proved its chain identity.
    #[error("network {network} has no usable RPC endpoint")]
    RpcUnavailable {
        /// Network identifier.
        network: String,
    },
}

/// Applies the fatal startup rules to one snapshot.
///
/// Low balances only log warnings and leave the network unready. An endpoint
/// that is individually down is a warning when another endpoint proved identity.
///
/// # Errors
/// Returns [`StartupError`] for chain mismatches and networks with no proven endpoint.
pub fn startup_check(snapshot: &Snapshot) -> Result<(), StartupError> {
    for network in &snapshot.networks {
        match network.chain {
            Check::Mismatch => {
                return Err(StartupError::ChainIdentity {
                    network: network.id.clone(),
                });
            }
            Check::Unreachable | Check::Timeout => {
                return Err(StartupError::RpcUnavailable {
                    network: network.id.clone(),
                });
            }
            Check::Ok => {}
        }
        for (index, endpoint) in network.endpoints.iter().enumerate() {
            if !matches!(endpoint, Check::Ok) {
                tracing::warn!(
                    network = %network.id,
                    endpoint_index = index,
                    check = endpoint.as_str(),
                    "RPC endpoint did not prove chain identity at startup"
                );
            }
        }
        for signer in &network.signers {
            if signer
                .balance
                .is_some_and(|balance| balance < signer.minimum)
            {
                tracing::warn!(
                    network = %network.id,
                    signer = %signer.address,
                    "signer native balance below readiness minimum"
                );
            }
        }
    }
    Ok(())
}
