//! Typed configuration document, literal-secret scan and cross-field validation.

pub mod duration;
pub mod literal;
pub mod validate;

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::time::Duration;

use r402::core::network::{Network, NetworkPattern};
use r402::core::scheme::Scheme;
use serde::{Deserialize, Deserializer};

use crate::secret::{Env, SecretSource};

/// Product edition whose validation rules apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Edition {
    /// Native host process edition.
    #[default]
    Native,
    /// Cloudflare Workers edition.
    Workers,
}

/// Execution mode inputs to validation.
#[derive(Clone, Copy, Debug, Default)]
pub struct Mode {
    /// Whether development-only settings are allowed.
    pub dev: bool,
    /// Product edition being validated.
    pub edition: Edition,
}

/// The full configuration document.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    /// HTTP server settings.
    pub server: Server,
    /// Settlement engine settings.
    pub settle: Settle,
    /// Settlement ledger settings.
    pub ledger: Ledger,
    /// Bearer authentication settings.
    pub auth: Auth,
    /// Rate-limit settings.
    pub limits: Limits,
    /// Optional CORS settings. Absent means no CORS middleware.
    #[serde(default)]
    pub cors: Option<Cors>,
    /// Signer secret sources keyed by signer id.
    #[serde(default)]
    pub signer: BTreeMap<String, SecretSource>,
    /// Configured networks in order.
    #[serde(default)]
    pub network: Vec<NetworkConfig>,
}

/// HTTP server settings.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Server {
    /// x402 API listen address.
    pub listen: SocketAddr,
    /// Prometheus metrics listen address.
    pub metrics_listen: SocketAddr,
    /// End-to-end request timeout.
    #[serde(deserialize_with = "duration::deserialize")]
    pub request_timeout: Duration,
}

/// Settlement engine settings.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settle {
    /// Settlement budget; the verification timeout is the same value.
    #[serde(deserialize_with = "duration::deserialize")]
    pub timeout: Duration,
    /// Initial observation backoff.
    #[serde(deserialize_with = "duration::deserialize")]
    pub backoff_initial: Duration,
    /// Maximum observation backoff.
    #[serde(deserialize_with = "duration::deserialize")]
    pub backoff_max: Duration,
    /// Maximum concurrent settlements.
    pub max_in_flight: NonZeroU32,
    /// Grace period for draining settlements after the first signal.
    #[serde(deserialize_with = "duration::deserialize")]
    pub shutdown_grace: Duration,
}

/// Settlement ledger configuration, internally tagged by `backend`.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "backend", rename_all = "lowercase", deny_unknown_fields)]
pub enum Ledger {
    /// Durable SQLite ledger.
    Sqlite {
        /// Database path. Relative paths resolve against the configuration file's directory.
        path: PathBuf,
        /// Maximum live settlement keys.
        capacity: NonZeroU32,
        /// SQLite busy timeout.
        #[serde(deserialize_with = "duration::deserialize")]
        busy_timeout: Duration,
    },
    /// In-memory ledger for development.
    Memory {
        /// Maximum live settlement keys.
        capacity: NonZeroU32,
    },
    /// Cloudflare Durable Object SQLite ledger.
    #[serde(rename = "durable_object")]
    DurableObject {
        /// Maximum live settlement keys.
        capacity: NonZeroU32,
    },
}

impl Ledger {
    pub(crate) fn resolve_paths(&mut self, base: &Path) {
        if let Self::Sqlite { path, .. } = self {
            resolve_path(path, base);
        }
    }
}

/// Authentication settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Auth {
    /// Whether requests must carry a bearer token.
    pub required: bool,
    /// Whether unauthenticated requests are admitted when authentication is off.
    #[serde(default)]
    pub allow_anonymous: bool,
    /// Configured bearer-token digests.
    #[serde(default)]
    pub key: Vec<AuthKey>,
}

/// One bearer credential digest and its scope.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AuthKey {
    /// Stable key identifier used in logs and metrics.
    pub id: KeyId,
    /// Lowercase SHA-256 digest of the bearer token.
    #[serde(deserialize_with = "deserialize_digest")]
    pub sha256: [u8; 32],
    /// Networks this key may use.
    pub networks: Vec<NetworkPattern>,
    /// Requests permitted per minute.
    pub rate: NonZeroU32,
    /// Whether this key is enabled.
    #[serde(default = "default_true")]
    pub enabled: bool,
}

const fn default_true() -> bool {
    true
}

/// A validated authentication key identifier.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct KeyId(String);

impl KeyId {
    /// The identifier text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for KeyId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "KeyId({})", self.0)
    }
}

impl<'de> Deserialize<'de> for KeyId {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
        let valid = (1..=64).contains(&text.len())
            && text
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
        if valid {
            Ok(Self(text.into_owned()))
        } else {
            Err(serde::de::Error::custom(
                "key id must be 1-64 characters from [A-Za-z0-9._-]",
            ))
        }
    }
}

fn deserialize_digest<'de, D>(deserializer: D) -> Result<[u8; 32], D::Error>
where
    D: Deserializer<'de>,
{
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    if text.len() != 64
        || !text
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(serde::de::Error::custom(
            "sha256 must be 64 lowercase hexadecimal characters",
        ));
    }
    let bytes = hex::decode(&*text).map_err(|_| serde::de::Error::custom("invalid hex"))?;
    <[u8; 32]>::try_from(bytes.as_slice())
        .map_err(|_| serde::de::Error::custom("invalid digest length"))
}

fn deserialize_u128_decimal<'de, D>(deserializer: D) -> Result<u128, D::Error>
where
    D: Deserializer<'de>,
{
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(serde::de::Error::custom("expected a decimal u128 string"));
    }
    text.parse()
        .map_err(|_| serde::de::Error::custom("decimal u128 string is out of range"))
}

/// Rate-limit settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    /// Requests per minute per client IP prefix.
    pub ip_rate: NonZeroU32,
    /// IPv4 client prefix length.
    pub ip_prefix_v4: u8,
    /// IPv6 client prefix length.
    pub ip_prefix_v6: u8,
    /// Bound of the client-prefix limiter map.
    pub max_clients: NonZeroU32,
    /// Number of trusted proxy hops used to select an X-Forwarded-For entry.
    #[serde(default)]
    pub trusted_proxy_hops: u32,
    /// Solana-specific limits.
    #[serde(default)]
    pub svm: SvmLimits,
}

/// Solana-specific limits.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvmLimits {
    /// Associated-token-account sponsorship policy. Its presence enables sponsorship.
    #[serde(default)]
    pub ata_sponsorship: Option<AtaSponsorship>,
}

/// Associated-token-account sponsorship policy.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AtaSponsorship {
    /// Sponsored ATA creations per payer per UTC day.
    pub max_per_payer_per_day: NonZeroU32,
    /// Product-owned SQLite store path. Relative paths resolve against the configuration directory.
    /// Required by the native edition and refused by the Workers edition.
    pub path: Option<PathBuf>,
}

/// CORS settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Cors {
    /// Exact allowed origins.
    pub origins: Vec<String>,
}

/// One RPC endpoint secret source, externally tagged so exactly one key is present.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RpcSource {
    /// Environment variable containing the endpoint URL.
    UrlEnv(String),
    /// File containing the endpoint URL.
    UrlFile(PathBuf),
}

impl RpcSource {
    pub(crate) fn resolve_paths(&mut self, base: &Path) {
        if let Self::UrlFile(path) = self {
            resolve_path(path, base);
        }
    }
}

/// One configured network.
#[derive(Clone, Debug, Deserialize)]
#[serde(try_from = "RawNetwork")]
pub struct NetworkConfig {
    /// CAIP-2 network identifier.
    pub id: Network,
    /// Servable schemes.
    pub schemes: Vec<Scheme>,
    /// Signer ids used by this network.
    pub signers: Vec<String>,
    /// RPC endpoint sources in failover order.
    pub rpc: Vec<RpcSource>,
    /// Per-RPC-call timeout.
    pub rpc_timeout: Duration,
    /// Optional Cloudflare Durable Object location hint.
    pub location_hint: Option<String>,
    /// Family configuration matching the network namespace.
    pub family: Family,
}

/// Family-specific network configuration.
#[derive(Clone, Copy, Debug)]
pub enum Family {
    /// EVM network configuration.
    Evm(EvmConfig),
    /// Solana network configuration.
    Svm(SvmConfig),
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawNetwork {
    id: Network,
    schemes: Vec<Scheme>,
    signers: Vec<String>,
    rpc: Vec<RpcSource>,
    #[serde(deserialize_with = "duration::deserialize")]
    rpc_timeout: Duration,
    #[serde(default)]
    location_hint: Option<String>,
    #[serde(default)]
    evm: Option<EvmConfig>,
    #[serde(default)]
    svm: Option<SvmConfig>,
}

impl TryFrom<RawNetwork> for NetworkConfig {
    type Error = NetworkShapeError;

    fn try_from(raw: RawNetwork) -> Result<Self, Self::Error> {
        let namespace = raw.id.namespace();
        if !matches!(namespace, "eip155" | "solana") {
            return Err(NetworkShapeError::UnsupportedNamespace);
        }
        let family = match (namespace, raw.evm, raw.svm) {
            (_, Some(_), Some(_)) => return Err(NetworkShapeError::ConflictingFamilyTables),
            ("eip155", None, Some(_)) | ("solana", Some(_), None) => {
                return Err(NetworkShapeError::WrongFamilyTable);
            }
            ("eip155" | "solana", None, None) => {
                return Err(NetworkShapeError::MissingFamilyTable);
            }
            ("eip155", Some(evm), None) => Family::Evm(evm),
            ("solana", None, Some(svm)) => Family::Svm(svm),
            _ => return Err(NetworkShapeError::WrongFamilyTable),
        };
        Ok(Self {
            id: raw.id,
            schemes: raw.schemes,
            signers: raw.signers,
            rpc: raw.rpc,
            rpc_timeout: raw.rpc_timeout,
            location_hint: raw.location_hint,
            family,
        })
    }
}

#[derive(Clone, Copy, Debug, thiserror::Error)]
enum NetworkShapeError {
    #[error("network uses an unsupported namespace")]
    UnsupportedNamespace,
    #[error("network is missing its required family table")]
    MissingFamilyTable,
    #[error("network has both evm and svm family tables")]
    ConflictingFamilyTables,
    #[error("network family table does not match its namespace")]
    WrongFamilyTable,
}

/// EVM network configuration.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EvmConfig {
    /// Confirmations required before settlement success.
    pub confirmations: NonZeroU32,
    /// Whether to use legacy gas pricing.
    #[serde(default)]
    pub legacy: bool,
    /// Maximum total fee per gas in wei.
    #[serde(deserialize_with = "deserialize_u128_decimal")]
    pub max_fee_per_gas: u128,
    /// Maximum priority fee per gas in wei.
    #[serde(deserialize_with = "deserialize_u128_decimal")]
    pub max_priority_fee_per_gas: u128,
    /// Maximum gas limit the facilitator may sign.
    pub gas_cap: u64,
    /// Minimum signer native balance in wei.
    #[serde(deserialize_with = "deserialize_u128_decimal")]
    pub min_native_balance: u128,
}

/// Solana network configuration.
#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvmConfig {
    /// Commitment used for chain answers.
    #[serde(
        default = "default_commitment",
        deserialize_with = "deserialize_commitment"
    )]
    pub commitment: r402::svm::provider::Commitment,
    /// Maximum compute-unit price in micro-lamports.
    #[serde(default = "default_compute_unit_price")]
    pub max_compute_unit_price: u64,
    /// Minimum signer native balance in lamports.
    pub min_native_balance: u64,
}

const fn default_compute_unit_price() -> u64 {
    5_000_000
}

const fn default_commitment() -> r402::svm::provider::Commitment {
    r402::svm::provider::Commitment::Confirmed
}

fn deserialize_commitment<'de, D>(
    deserializer: D,
) -> Result<r402::svm::provider::Commitment, D::Error>
where
    D: Deserializer<'de>,
{
    let text = <std::borrow::Cow<'de, str>>::deserialize(deserializer)?;
    match &*text {
        "processed" => Ok(r402::svm::provider::Commitment::Processed),
        "confirmed" => Ok(r402::svm::provider::Commitment::Confirmed),
        "finalized" => Ok(r402::svm::provider::Commitment::Finalized),
        _ => Err(serde::de::Error::custom(
            "commitment must be processed, confirmed or finalized",
        )),
    }
}

fn resolve_path(path: &mut PathBuf, base: &Path) {
    if path.is_relative() {
        *path = base.join(&path);
    }
}

/// Why configuration loading or validation failed.
#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    /// The configuration file could not be read.
    #[error("failed to read configuration file {path}: {source}")]
    Read {
        /// Configuration file path.
        path: PathBuf,
        /// Underlying I/O error.
        source: std::io::Error,
    },
    /// The TOML document or a typed value is malformed.
    #[error("failed to parse configuration file {path}: {source}")]
    Parse {
        /// Configuration file path.
        path: PathBuf,
        /// TOML or serde parse error.
        source: Box<toml::de::Error>,
    },
    /// The literal-secret scan found a secret in the document.
    #[error("{0}")]
    LiteralSecret(#[from] literal::LiteralSecret),
    /// `server.request_timeout` must exceed `settle.timeout`.
    #[error("server.request_timeout must be greater than settle.timeout")]
    RequestTimeout,
    /// SQLite busy timeout must fit inside the settlement timeout.
    #[error("settle.timeout must be greater than ledger.busy_timeout")]
    SettleBusyTimeout,
    /// One network's RPC retry budget must fit inside the settlement timeout.
    #[error("settle.timeout must be greater than network[{index}].rpc call budget")]
    RpcBudget {
        /// Network array index.
        index: usize,
    },
    /// Backoff ordering is invalid.
    #[error("settle.backoff_initial must be <= settle.backoff_max < settle.timeout")]
    BackoffOrder,
    /// Shutdown grace does not exceed one network's RPC call budget.
    #[error("settle.shutdown_grace must be greater than network[{index}].rpc call budget")]
    ShutdownGraceBelowRpcBudget {
        /// Network array index.
        index: usize,
    },
    /// The memory ledger requires development mode.
    #[error("ledger.backend memory requires --dev")]
    MemoryLedgerRequiresDev,
    /// The Durable Object ledger is only valid for the Workers edition.
    #[error("ledger.backend durable_object requires edition workers")]
    DurableObjectLedgerRequiresWorkers,
    /// Workers signers must come from Workers secrets.
    #[error("signer.{id} must use kind env for edition workers")]
    WorkersSignerSource {
        /// Signer id.
        id: String,
    },
    /// Workers RPC endpoints must come from Workers secrets.
    #[error("network[{index}].rpc[{rpc_index}] must use url_env for edition workers")]
    WorkersRpcSource {
        /// Network array index.
        index: usize,
        /// RPC array index.
        rpc_index: usize,
    },
    /// Workers requires the Durable Object ledger backend.
    #[error("ledger.backend must be durable_object for edition workers")]
    WorkersLedgerBackend,
    /// Workers client addresses come from CF-Connecting-IP without proxy hops.
    #[error("limits.trusted_proxy_hops must be 0 for edition workers")]
    WorkersTrustedProxyHops,
    /// The native edition does not use Durable Object location hints.
    #[error("network[{index}].location_hint requires edition workers")]
    LocationHintRequiresWorkers {
        /// Network array index.
        index: usize,
    },
    /// A network location hint is not a documented Durable Object hint.
    #[error("network[{index}].location_hint is not a documented Durable Object location hint")]
    LocationHint {
        /// Network array index.
        index: usize,
    },
    /// Workers sponsorship state lives in the network object, not a file.
    #[error("limits.svm.ata_sponsorship.path is not used by edition workers")]
    WorkersSponsorshipPath,
    /// Native sponsorship accounting requires its product-owned file path.
    #[error("limits.svm.ata_sponsorship.path is required")]
    SponsorshipPathRequired,
    /// Disabled authentication requires development mode or anonymous access.
    #[error("auth.required false requires --dev or auth.allow_anonymous true")]
    AuthDisabledRequiresDevOrAnonymous,
    /// Anonymous access cannot be enabled while authentication is required.
    #[error("auth.allow_anonymous true is refused when auth.required is true")]
    AnonymousWithRequiredAuth,
    /// Required authentication needs at least one enabled key.
    #[error("auth.required true needs at least one enabled auth.key")]
    NoEnabledAuthKeys,
    /// Two authentication keys share an id.
    #[error("auth.key[{index}].id duplicates auth.key[{first}].id")]
    DuplicateKeyId {
        /// First index using the id.
        first: usize,
        /// Duplicate index.
        index: usize,
    },
    /// Two authentication keys share a bearer-token digest.
    #[error("auth.key[{index}].sha256 duplicates auth.key[{first}].sha256")]
    DuplicateKeyDigest {
        /// First index using the digest.
        first: usize,
        /// Duplicate index.
        index: usize,
    },
    /// A key has no network patterns.
    #[error("auth.key[{index}].networks must be non-empty")]
    EmptyKeyNetworks {
        /// Key array index.
        index: usize,
    },
    /// A key pattern matches no configured network.
    #[error("auth.key[{key_index}].networks[{pattern_index}] matches no configured network")]
    KeyNetworkUnmatched {
        /// Key array index.
        key_index: usize,
        /// Pattern array index.
        pattern_index: usize,
    },
    /// No network is configured.
    #[error("at least one [[network]] is required")]
    NoNetworks,
    /// Two networks share an id.
    #[error("network[{index}].id duplicates network[{first}].id")]
    DuplicateNetwork {
        /// First index using the id.
        first: usize,
        /// Duplicate index.
        index: usize,
    },
    /// A network has no schemes.
    #[error("network[{index}].schemes must be non-empty")]
    EmptySchemes {
        /// Network array index.
        index: usize,
    },
    /// A network repeats a scheme.
    #[error("network[{index}].schemes[{scheme_index}] is duplicated")]
    DuplicateScheme {
        /// Network array index.
        index: usize,
        /// Scheme array index.
        scheme_index: usize,
    },
    /// The scheme is not servable on this network family.
    #[error(
        "network[{index}].schemes[{scheme_index}] scheme {scheme} is not supported on {family}"
    )]
    UnsupportedScheme {
        /// Network array index.
        index: usize,
        /// Scheme array index.
        scheme_index: usize,
        /// Configured scheme.
        scheme: String,
        /// Network family.
        family: &'static str,
    },
    /// A network has no signers.
    #[error("network[{index}].signers must be non-empty")]
    EmptyNetworkSigners {
        /// Network array index.
        index: usize,
    },
    /// A network repeats a signer.
    #[error("network[{index}].signers[{signer_index}] is duplicated")]
    DuplicateNetworkSigner {
        /// Network array index.
        index: usize,
        /// Signer array index.
        signer_index: usize,
    },
    /// A network references an undefined signer.
    #[error("network[{index}].signers[{signer_index}] is not defined in signer")]
    UndefinedSigner {
        /// Network array index.
        index: usize,
        /// Signer array index.
        signer_index: usize,
    },
    /// A defined signer is never referenced.
    #[error("signer.{id} is not referenced by any network")]
    UnreferencedSigner {
        /// Signer id.
        id: String,
    },
    /// One signer is used by both families.
    #[error("signer.{id} is referenced by networks of two families")]
    MixedSignerFamily {
        /// Signer id.
        id: String,
    },
    /// A network has no RPC entries.
    #[error("network[{index}].rpc must be non-empty")]
    EmptyRpc {
        /// Network array index.
        index: usize,
    },
    /// A network reference is not valid for its family.
    #[error("network[{index}].id reference is not valid for its family")]
    NetworkReference {
        /// Network array index.
        index: usize,
    },
    /// EVM maximum fee must be nonzero.
    #[error("network[{index}].evm.max_fee_per_gas must be greater than zero")]
    EvmZeroMaxFee {
        /// Network array index.
        index: usize,
    },
    /// EVM priority fee exceeds the maximum fee.
    #[error("network[{index}].evm.max_priority_fee_per_gas exceeds max_fee_per_gas")]
    EvmPriorityFee {
        /// Network array index.
        index: usize,
    },
    /// EVM gas cap is below the transaction intrinsic gas minimum.
    #[error("network[{index}].evm.gas_cap must be at least 21000")]
    EvmGasCap {
        /// Network array index.
        index: usize,
    },
    /// A CORS origin is malformed.
    #[error("cors.origins[{index}] is not a well-formed http or https origin")]
    CorsOrigin {
        /// Origin array index.
        index: usize,
    },
    /// IPv4 prefix length is out of range.
    #[error("limits.ip_prefix_v4 must be at most 32")]
    Ipv4Prefix,
    /// IPv6 prefix length is out of range.
    #[error("limits.ip_prefix_v6 must be at most 128")]
    Ipv6Prefix,
    /// ATA sponsorship was configured without a Solana network.
    #[error("limits.svm.ata_sponsorship requires at least one solana network")]
    SponsorshipWithoutSolana,
    /// The sponsorship store path equals the ledger path.
    #[error("limits.svm.ata_sponsorship.path must differ from ledger.path")]
    SponsorshipLedgerPath,
    /// An environment overlay is not a socket address.
    #[error("{variable} must parse as a socket address")]
    EnvOverlay {
        /// Overlay variable name.
        variable: &'static str,
    },
}

/// Loads and validates configuration from a string, using `path` for diagnostics and base paths.
///
/// # Errors
/// Returns [`ConfigError`] for TOML, literal-secret or validation failures.
pub fn load_str(text: &str, path: &Path, env: &dyn Env, mode: Mode) -> Result<Config, ConfigError> {
    let raw: toml::Value = toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    literal::scan(&raw)?;
    let mut config: Config = toml::from_str(text).map_err(|source| ConfigError::Parse {
        path: path.to_path_buf(),
        source: Box::new(source),
    })?;
    apply_overlays(&mut config, env)?;
    let base = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    config.ledger.resolve_paths(base);
    for source in config.signer.values_mut() {
        source.resolve_paths(base);
    }
    if let Some(sponsorship) = &mut config.limits.svm.ata_sponsorship
        && let Some(store_path) = &mut sponsorship.path
    {
        resolve_path(store_path, base);
    }
    for network in &mut config.network {
        for rpc in &mut network.rpc {
            rpc.resolve_paths(base);
        }
    }
    validate::validate(&config, mode)?;
    Ok(config)
}

fn apply_overlays(config: &mut Config, env: &dyn Env) -> Result<(), ConfigError> {
    if let Some(address) = overlay(env, "FACILITATOR_LISTEN")? {
        config.server.listen = address;
    }
    if let Some(address) = overlay(env, "FACILITATOR_METRICS_LISTEN")? {
        config.server.metrics_listen = address;
    }
    Ok(())
}

fn overlay(env: &dyn Env, variable: &'static str) -> Result<Option<SocketAddr>, ConfigError> {
    env.var(variable)
        .map(|text| {
            text.parse::<SocketAddr>()
                .map_err(|_| ConfigError::EnvOverlay { variable })
        })
        .transpose()
}
