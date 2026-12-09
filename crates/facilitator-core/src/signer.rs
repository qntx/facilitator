//! Loading and parsing signer keys once per configured signer id.

use std::collections::BTreeMap;
use std::fmt;

use r402::evm::submitter::FacilitatorAccount;
use r402::svm::signer::{LocalSigner, Signer as _};
use zeroize::Zeroize;

use crate::config::Config;
use crate::secret::{Secret, SecretError, SecretStore};

/// A chain family supported by the facilitator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// EVM networks.
    Evm,
    /// Solana networks.
    Svm,
}

impl fmt::Display for Family {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Evm => "evm",
            Self::Svm => "svm",
        })
    }
}

/// A loaded EVM signer secret and its derived public address.
#[derive(Debug)]
pub struct EvmSigner {
    secret: Secret,
    address: String,
}

impl EvmSigner {
    pub(crate) fn account(&self) -> Result<FacilitatorAccount, ()> {
        FacilitatorAccount::from_hex(self.secret.as_str()).map_err(|_| ())
    }
}

/// One loaded signer.
#[derive(Debug)]
pub enum Signer {
    /// An EVM facilitator signer secret.
    Evm(EvmSigner),
    /// A Solana local keypair signer.
    Svm(std::sync::Arc<LocalSigner>),
}

impl Signer {
    /// The family this signer belongs to.
    #[must_use]
    pub const fn family(&self) -> Family {
        match self {
            Self::Evm(_) => Family::Evm,
            Self::Svm(_) => Family::Svm,
        }
    }

    /// The public signer address. This never includes key material.
    #[must_use]
    pub fn address(&self) -> String {
        match self {
            Self::Evm(signer) => signer.address.clone(),
            Self::Svm(signer) => signer.address().to_string(),
        }
    }
}

/// Loaded signers keyed by signer id.
#[derive(Debug, Default)]
pub struct Signers {
    inner: BTreeMap<String, Signer>,
}

impl Signers {
    /// Returns one loaded signer.
    #[must_use]
    pub fn get(&self, id: &str) -> Option<&Signer> {
        self.inner.get(id)
    }

    /// Iterates over signer ids and signers in sorted order.
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Signer)> {
        self.inner.iter()
    }

    /// Number of loaded signers.
    #[must_use]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    /// Whether no signers are loaded.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }
}

/// Why signer loading failed.
#[derive(Debug, thiserror::Error)]
pub enum SignerError {
    /// The signer secret could not be loaded.
    #[error("signer {id}: {source}")]
    Secret {
        /// Signer id.
        id: String,
        /// Secret loading error.
        source: SecretError,
    },
    /// The key bytes do not parse for the required family.
    #[error("signer {id} key does not parse for {family}")]
    Parse {
        /// Signer id.
        id: String,
        /// Required family.
        family: Family,
    },
}

/// Loads every configured signer once and logs its public address.
///
/// # Errors
/// Returns [`SignerError`] when a secret cannot be loaded, family usage is
/// inconsistent, or key material does not parse. Error text never contains a key.
pub fn load(config: &Config, store: &dyn SecretStore) -> Result<Signers, SignerError> {
    let mut inner = BTreeMap::new();
    for network in &config.network {
        let family = match network.family {
            crate::config::Family::Evm(_) => Family::Evm,
            crate::config::Family::Svm(_) => Family::Svm,
        };
        for id in &network.signers {
            if inner.contains_key(id) {
                continue;
            }
            let Some(source) = config.signer.get(id) else {
                continue;
            };
            let secret = store.load(source).map_err(|source| SignerError::Secret {
                id: id.clone(),
                source,
            })?;
            let signer = parse(secret, family).map_err(|()| SignerError::Parse {
                id: id.clone(),
                family,
            })?;
            tracing::info!(signer = %id, family = %family, address = %signer.address(), "signer loaded");
            inner.insert(id.clone(), signer);
        }
    }
    Ok(Signers { inner })
}

fn parse(secret: Secret, family: Family) -> Result<Signer, ()> {
    match family {
        Family::Evm => {
            let account = FacilitatorAccount::from_hex(secret.as_str()).map_err(|_| ())?;
            let address = format!("{:?}", account.address());
            Ok(Signer::Evm(EvmSigner { secret, address }))
        }
        Family::Svm => {
            parse_svm(secret.as_str()).map(|signer| Signer::Svm(std::sync::Arc::new(signer)))
        }
    }
}

fn parse_svm(secret: &str) -> Result<LocalSigner, ()> {
    if secret.starts_with('[') {
        let mut values: Vec<u8> = serde_json::from_str(secret).map_err(|_| ())?;
        if values.len() != 64 {
            values.zeroize();
            return Err(());
        }
        let mut bytes = [0u8; 64];
        bytes.copy_from_slice(&values);
        values.zeroize();
        LocalSigner::from_keypair_bytes(&mut bytes).map_err(|_| ())
    } else {
        LocalSigner::from_base58(secret).map_err(|_| ())
    }
}
