//! Cross-field configuration rules.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddr;
use std::time::Duration;

use r402::core::limits::MAX_JSON_BYTES;

use super::{Config, ConfigError, Family, Ledger, Mode, NetworkConfig};

/// Validates every cross-field rule of the configuration schema.
///
/// # Errors
/// Returns the first [`ConfigError`] whose rule is violated.
pub fn validate(config: &Config, mode: &Mode) -> Result<(), ConfigError> {
    validate_server_and_settle(config)?;
    validate_networks(config)?;
    validate_auth(config, mode)?;
    validate_cors(config)?;
    validate_limits(config)?;
    validate_overlays(mode)?;
    Ok(())
}

fn validate_server_and_settle(config: &Config) -> Result<(), ConfigError> {
    let body_bytes = usize::try_from(config.server.max_body_bytes.get()).unwrap_or(usize::MAX);
    if body_bytes > MAX_JSON_BYTES {
        return Err(ConfigError::MaxBodyBytes);
    }
    if config.server.request_timeout <= config.settle.timeout {
        return Err(ConfigError::RequestTimeout);
    }
    if let Ledger::Sqlite { busy_timeout, .. } = &config.ledger
        && config.settle.timeout <= *busy_timeout
    {
        return Err(ConfigError::SettleBusyTimeout);
    }
    if config.settle.backoff_initial > config.settle.backoff_max
        || config.settle.backoff_max >= config.settle.timeout
    {
        return Err(ConfigError::BackoffOrder);
    }
    if config.settle.shutdown_grace < config.settle.timeout {
        return Err(ConfigError::ShutdownGrace);
    }
    Ok(())
}

fn validate_networks(config: &Config) -> Result<(), ConfigError> {
    if config.network.is_empty() {
        return Err(ConfigError::NoNetworks);
    }
    let mut ids = BTreeMap::new();
    for (index, network) in config.network.iter().enumerate() {
        if let Some(first) = ids.insert(network.id.clone(), index) {
            return Err(ConfigError::DuplicateNetwork { first, index });
        }
    }
    for (index, network) in config.network.iter().enumerate() {
        validate_network_shape(index, network)?;
    }
    validate_signer_use(config)?;
    for (index, network) in config.network.iter().enumerate() {
        validate_rpc_budget(config, index, network)?;
    }
    Ok(())
}

fn validate_network_shape(index: usize, network: &NetworkConfig) -> Result<(), ConfigError> {
    if network.schemes.is_empty() {
        return Err(ConfigError::EmptySchemes { index });
    }
    let mut schemes = BTreeSet::new();
    for (scheme_index, scheme) in network.schemes.iter().enumerate() {
        if !schemes.insert(scheme.as_str()) {
            return Err(ConfigError::DuplicateScheme {
                index,
                scheme_index,
            });
        }
        if scheme.as_str() != "exact" {
            return Err(ConfigError::UnsupportedScheme {
                index,
                scheme_index,
            });
        }
    }
    if network.rpc.is_empty() {
        return Err(ConfigError::EmptyRpc { index });
    }
    validate_family_table(index, network)?;
    if network.id.namespace() == "solana" && network.rpc.len() != 1 {
        return Err(ConfigError::SolanaRpcCount { index });
    }
    if let Some(Family::Evm(evm)) = &network.family
        && network.id.namespace() == "eip155"
    {
        if evm.max_fee_per_gas == 0 {
            return Err(ConfigError::EvmZeroMaxFee { index });
        }
        if evm.max_priority_fee_per_gas > evm.max_fee_per_gas {
            return Err(ConfigError::EvmPriorityFee { index });
        }
        if evm.gas_cap < 21_000 {
            return Err(ConfigError::EvmGasCap { index });
        }
    }
    Ok(())
}

fn validate_family_table(index: usize, network: &NetworkConfig) -> Result<(), ConfigError> {
    let namespace = network.id.namespace();
    if !matches!(namespace, "eip155" | "solana") {
        return Err(ConfigError::UnsupportedNamespace { index });
    }
    let (has_evm, has_svm) = network.table_presence();
    if has_evm && has_svm {
        return Err(ConfigError::ConflictingFamilyTables { index });
    }
    match namespace {
        "eip155" if has_svm => Err(ConfigError::WrongFamilyTable { index }),
        "solana" if has_evm => Err(ConfigError::WrongFamilyTable { index }),
        "eip155" if !has_evm => Err(ConfigError::MissingFamilyTable { index }),
        "solana" if !has_svm => Err(ConfigError::MissingFamilyTable { index }),
        _ => Ok(()),
    }
}

fn validate_signer_use(config: &Config) -> Result<(), ConfigError> {
    let mut referenced = BTreeSet::new();
    let mut families: BTreeMap<&str, &str> = BTreeMap::new();
    for (index, network) in config.network.iter().enumerate() {
        if network.signers.is_empty() {
            return Err(ConfigError::EmptyNetworkSigners { index });
        }
        let mut local = BTreeSet::new();
        for (signer_index, signer) in network.signers.iter().enumerate() {
            if !local.insert(signer) {
                return Err(ConfigError::DuplicateNetworkSigner {
                    index,
                    signer_index,
                });
            }
            if !config.signer.contains_key(signer) {
                return Err(ConfigError::UndefinedSigner {
                    index,
                    signer_index,
                });
            }
            referenced.insert(signer.clone());
            let namespace = network.id.namespace();
            if matches!(namespace, "eip155" | "solana")
                && let Some(previous) = families.insert(signer.as_str(), namespace)
                && previous != namespace
            {
                return Err(ConfigError::MixedSignerFamily { id: signer.clone() });
            }
        }
    }
    for id in config.signer.keys() {
        if !referenced.contains(id) {
            return Err(ConfigError::UnreferencedSigner { id: id.clone() });
        }
    }
    Ok(())
}

fn validate_rpc_budget(
    config: &Config,
    index: usize,
    network: &NetworkConfig,
) -> Result<(), ConfigError> {
    let calls = network.rpc_timeout.checked_mul(3);
    let budget = match &network.family {
        Some(Family::Evm(_)) => calls.and_then(|call| call.checked_add(Duration::from_secs(2))),
        Some(Family::Svm(_)) => calls,
        None => return Ok(()),
    };
    if budget.is_none_or(|budget| config.settle.timeout <= budget) {
        return Err(ConfigError::RpcBudget { index });
    }
    Ok(())
}

fn validate_auth(config: &Config, mode: &Mode) -> Result<(), ConfigError> {
    if matches!(config.ledger, Ledger::Memory { .. }) && !mode.dev {
        return Err(ConfigError::MemoryLedgerRequiresDev);
    }
    if config.auth.required && config.auth.allow_anonymous {
        return Err(ConfigError::AnonymousWithRequiredAuth);
    }
    if !config.auth.required && !mode.dev && !config.auth.allow_anonymous {
        return Err(ConfigError::AuthDisabledRequiresDevOrAnonymous);
    }
    if config.auth.required && !config.auth.key.iter().any(|key| key.enabled) {
        return Err(ConfigError::NoEnabledAuthKeys);
    }
    let mut ids = BTreeMap::new();
    let mut digests = BTreeMap::new();
    for (index, key) in config.auth.key.iter().enumerate() {
        if let Some(first) = ids.insert(key.id.clone(), index) {
            return Err(ConfigError::DuplicateKeyId { first, index });
        }
        if let Some(first) = digests.insert(key.sha256, index) {
            return Err(ConfigError::DuplicateKeyDigest { first, index });
        }
        if key.networks.is_empty() {
            return Err(ConfigError::EmptyKeyNetworks { index });
        }
        for (pattern_index, pattern) in key.networks.iter().enumerate() {
            if !config
                .network
                .iter()
                .any(|network| pattern.matches(&network.id))
            {
                return Err(ConfigError::KeyNetworkUnmatched {
                    key_index: index,
                    pattern_index,
                });
            }
        }
    }
    Ok(())
}

fn validate_cors(config: &Config) -> Result<(), ConfigError> {
    let Some(cors) = &config.cors else {
        return Ok(());
    };
    for (index, origin) in cors.origins.iter().enumerate() {
        if !well_formed_origin(origin) {
            return Err(ConfigError::CorsOrigin { index });
        }
    }
    Ok(())
}

fn well_formed_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    let no_credentials = url.username().is_empty() && url.password().is_none();
    let no_suffix = !origin.contains('?') && !origin.contains('#') && !path_after_authority(origin);
    matches!(url.scheme(), "http" | "https")
        && url.host_str().is_some()
        && no_credentials
        && no_suffix
}

fn path_after_authority(origin: &str) -> bool {
    let Some(scheme_end) = origin.find("://") else {
        return false;
    };
    origin
        .get(scheme_end + 3..)
        .is_some_and(|rest| rest.contains('/'))
}

const fn validate_limits(config: &Config) -> Result<(), ConfigError> {
    if config.limits.ip_prefix_v4 > 32 {
        return Err(ConfigError::Ipv4Prefix);
    }
    if config.limits.ip_prefix_v6 > 128 {
        return Err(ConfigError::Ipv6Prefix);
    }
    Ok(())
}

fn validate_overlays(mode: &Mode) -> Result<(), ConfigError> {
    if mode
        .listen_overlay()
        .is_some_and(|text| text.parse::<SocketAddr>().is_err())
    {
        return Err(ConfigError::EnvOverlay {
            variable: "FACILITATOR_LISTEN",
        });
    }
    if mode
        .metrics_listen_overlay()
        .is_some_and(|text| text.parse::<SocketAddr>().is_err())
    {
        return Err(ConfigError::EnvOverlay {
            variable: "FACILITATOR_METRICS_LISTEN",
        });
    }
    Ok(())
}
