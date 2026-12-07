//! Readiness snapshots, ledger sentinel probes and refresh tasks.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use r402::core::settlement::{Reservation, SettlementKey, SettlementLedger};
use r402::facilitator::Facilitator;
use serde::Serialize;

use crate::metrics::{self, ProbeKind};
use crate::probe::{Check, NetworkProbe, NetworkStatus, SignerStatus};

const REFRESH_INTERVAL: Duration = Duration::from_secs(5);
const SENTINEL_TTL: Duration = Duration::from_secs(60);

/// Readiness of one configured network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct NetworkSnapshot {
    /// CAIP-2 network identifier.
    pub id: String,
    /// Whether chain identity and every signer balance satisfy their minimums.
    pub ready: bool,
    /// Chain identity result.
    pub chain: Check,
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

    /// Runs the ledger probe and every network probe concurrently.
    pub async fn snapshot(&self) -> Snapshot {
        let ledger = self.probe_ledger().await;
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
        publish_metrics(&snapshot);
        snapshot
    }

    /// Starts the five-second refresher after computing one startup snapshot.
    pub async fn start(
        self: Arc<Self>,
        engine: Facilitator,
    ) -> (
        tokio::sync::watch::Receiver<Arc<Snapshot>>,
        tokio::task::JoinHandle<()>,
    ) {
        let first = Arc::new(self.snapshot().await);
        metrics::set_ready("engine", engine.is_accepting());
        let (sender, receiver) = tokio::sync::watch::channel(first);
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
    let signers_ready = status.signers.iter().all(|signer| {
        signer
            .balance
            .is_some_and(|balance| balance >= signer.minimum)
    });
    let ready = matches!(status.chain, Check::Ok) && signers_ready;
    for signer in &status.signers {
        if let Some(balance) = signer.balance {
            metrics::set_signer_balance(&id, &signer.address, balance);
        } else {
            metrics::record_probe_failure(&id, ProbeKind::Balance);
        }
    }
    if !matches!(status.chain, Check::Ok) {
        metrics::record_probe_failure(&id, ProbeKind::ChainIdentity);
    }
    metrics::set_ready(&id, ready);
    NetworkSnapshot {
        id,
        ready,
        chain: status.chain,
        signers: status.signers,
    }
}

fn publish_metrics(snapshot: &Snapshot) {
    metrics::set_ready("ledger", snapshot.ledger);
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
    /// A network endpoint did not answer a usable chain identity.
    #[error("network {network} RPC identity probe unavailable")]
    RpcUnavailable {
        /// Network identifier.
        network: String,
    },
}

/// Applies the fatal startup rules to one snapshot.
///
/// Low balances only log warnings and leave the network unready.
///
/// # Errors
/// Returns [`StartupError`] for chain mismatches and unavailable identity probes.
pub fn startup_check(snapshot: &Snapshot) -> Result<(), StartupError> {
    for network in &snapshot.networks {
        match network.chain {
            Check::Mismatch => {
                return Err(StartupError::ChainIdentity {
                    network: network.id.clone(),
                });
            }
            Check::Unreachable | Check::Timeout | Check::Malformed => {
                return Err(StartupError::RpcUnavailable {
                    network: network.id.clone(),
                });
            }
            Check::Ok => {}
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
