//! Cross-field configuration rules.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use super::{Config, ConfigError, Edition, Family, Ledger, Mode, NetworkConfig};
use crate::config::RpcSource;
use crate::rpc::{
    EVM_RPC_RETRIES, SVM_RPC_READ_RETRIES, evm_max_retry_backoff, svm_max_retry_backoff,
};
use crate::secret::SecretSource;

/// Validates every cross-field rule of the configuration schema.
///
/// # Errors
/// Returns the first [`ConfigError`] whose rule is violated.
pub fn validate(config: &Config, mode: Mode) -> Result<(), ConfigError> {
    validate_server_and_settle(config)?;
    validate_networks(config)?;
    validate_edition(config, mode)?;
    validate_auth(config, mode)?;
    validate_cors(config)?;
    validate_limits(config)?;
    validate_sponsorship(config, mode)
}

fn validate_server_and_settle(config: &Config) -> Result<(), ConfigError> {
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
    validate_shutdown_grace(config)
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
        let supported = match &network.family {
            Family::Evm(_) => matches!(scheme.as_str(), "exact" | "upto"),
            Family::Svm(_) => scheme.as_str() == "exact",
        };
        if !supported {
            let family = match &network.family {
                Family::Evm(_) => "evm",
                Family::Svm(_) => "svm",
            };
            return Err(ConfigError::UnsupportedScheme {
                index,
                scheme_index,
                scheme: scheme.as_str().to_owned(),
                family,
            });
        }
    }
    if network.rpc.is_empty() {
        return Err(ConfigError::EmptyRpc { index });
    }
    match &network.family {
        Family::Evm(_) if r402::evm::networks::chain_id(&network.id).is_none() => {
            return Err(ConfigError::NetworkReference { index });
        }
        Family::Svm(_) if network.id.reference().chars().count() != 32 => {
            return Err(ConfigError::NetworkReference { index });
        }
        _ => {}
    }
    if let Family::Evm(evm) = &network.family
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
            let namespace = match network.family {
                Family::Evm(_) => "eip155",
                Family::Svm(_) => "solana",
            };
            if let Some(previous) = families.insert(signer.as_str(), namespace)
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

fn rpc_call_budget(network: &NetworkConfig) -> Option<Duration> {
    let per_identity_read = network.rpc_timeout.checked_mul(2)?;
    let (retries, backoff) = match &network.family {
        Family::Evm(_) => (
            u32::try_from(EVM_RPC_RETRIES).ok()?,
            evm_max_retry_backoff()?,
        ),
        Family::Svm(_) => (u32::from(SVM_RPC_READ_RETRIES), svm_max_retry_backoff()?),
    };
    let read = per_identity_read.checked_mul(retries.checked_add(1)?)?;
    let read = read.checked_add(backoff)?;
    let endpoints = u32::try_from(network.rpc.len()).ok()?;
    let sends = network.rpc_timeout.checked_mul(2)?.checked_mul(endpoints)?;
    Some(read.max(sends))
}

fn validate_rpc_budget(
    config: &Config,
    index: usize,
    network: &NetworkConfig,
) -> Result<(), ConfigError> {
    if rpc_call_budget(network).is_none_or(|budget| config.settle.timeout <= budget) {
        return Err(ConfigError::RpcBudget { index });
    }
    Ok(())
}

fn validate_shutdown_grace(config: &Config) -> Result<(), ConfigError> {
    let mut largest: Option<(usize, Duration)> = None;
    for (index, network) in config.network.iter().enumerate() {
        let Some(budget) = rpc_call_budget(network) else {
            return Err(ConfigError::ShutdownGraceBelowRpcBudget { index });
        };
        if largest.is_none_or(|(_, current)| budget > current) {
            largest = Some((index, budget));
        }
    }
    if let Some((index, budget)) = largest
        && config.settle.shutdown_grace <= budget
    {
        return Err(ConfigError::ShutdownGraceBelowRpcBudget { index });
    }
    Ok(())
}

const LOCATION_HINTS: [&str; 11] = [
    "wnam", "enam", "sam", "weur", "eeur", "apac", "apac-ne", "apac-se", "oc", "afr", "me",
];

fn validate_edition(config: &Config, mode: Mode) -> Result<(), ConfigError> {
    for (index, network) in config.network.iter().enumerate() {
        if let Some(hint) = &network.location_hint {
            if !LOCATION_HINTS.contains(&hint.as_str()) {
                return Err(ConfigError::LocationHint { index });
            }
            if matches!(mode.edition, Edition::Native) {
                return Err(ConfigError::LocationHintRequiresWorkers { index });
            }
        }
    }
    match mode.edition {
        Edition::Native => {
            if matches!(config.ledger, Ledger::DurableObject { .. }) {
                return Err(ConfigError::DurableObjectLedgerRequiresWorkers);
            }
        }
        Edition::Workers => {
            if !matches!(config.ledger, Ledger::DurableObject { .. }) {
                return Err(ConfigError::WorkersLedgerBackend);
            }
            if config.limits.trusted_proxy_hops != 0 {
                return Err(ConfigError::WorkersTrustedProxyHops);
            }
            for (id, source) in &config.signer {
                if !matches!(source, SecretSource::Env { .. }) {
                    return Err(ConfigError::WorkersSignerSource { id: id.clone() });
                }
            }
            let invalid_rpc = config
                .network
                .iter()
                .enumerate()
                .find_map(|(index, network)| {
                    network
                        .rpc
                        .iter()
                        .enumerate()
                        .find(|(_, rpc)| !matches!(rpc, RpcSource::UrlEnv(_)))
                        .map(|(rpc_index, _)| (index, rpc_index))
                });
            if let Some((index, rpc_index)) = invalid_rpc {
                return Err(ConfigError::WorkersRpcSource { index, rpc_index });
            }
        }
    }
    Ok(())
}

fn validate_auth(config: &Config, mode: Mode) -> Result<(), ConfigError> {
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

fn validate_sponsorship(config: &Config, mode: Mode) -> Result<(), ConfigError> {
    let Some(sponsorship) = &config.limits.svm.ata_sponsorship else {
        return Ok(());
    };
    match mode.edition {
        Edition::Native if sponsorship.path.is_none() => {
            return Err(ConfigError::SponsorshipPathRequired);
        }
        Edition::Workers if sponsorship.path.is_some() => {
            return Err(ConfigError::WorkersSponsorshipPath);
        }
        _ => {}
    }
    if !config
        .network
        .iter()
        .any(|network| matches!(network.family, Family::Svm(_)))
    {
        return Err(ConfigError::SponsorshipWithoutSolana);
    }
    if let Ledger::Sqlite { path, .. } = &config.ledger
        && sponsorship.path.as_ref() == Some(path)
    {
        return Err(ConfigError::SponsorshipLedgerPath);
    }
    Ok(())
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
