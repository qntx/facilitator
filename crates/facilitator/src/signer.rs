//! Loading and parsing signer keys once per configured signer id.

use std::collections::BTreeMap;
use std::fmt;

use r402::evm::submitter::FacilitatorAccount;
use r402::svm::signer::{LocalSigner, Signer as _};
use zeroize::Zeroize;

use crate::config::Config;
use crate::secret::{Env, SecretError};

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

/// One loaded signer.
#[derive(Debug)]
pub enum Signer {
    /// An EVM facilitator account.
    Evm(Box<FacilitatorAccount>),
    /// A Solana local keypair signer.
    Svm(Box<LocalSigner>),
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
            Self::Evm(account) => format!("{:?}", account.address()),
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
    /// Configuration references the signer from both supported families.
    #[error("signer {id} is referenced by networks of two families")]
    MixedFamily {
        /// Signer id.
        id: String,
    },
    /// The signer is not referenced by a supported network family.
    #[error("signer {id} has no supported network family")]
    UnknownFamily {
        /// Signer id.
        id: String,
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
pub fn load(config: &Config, env: &dyn Env) -> Result<Signers, SignerError> {
    let families = signer_families(config)?;
    let mut inner = BTreeMap::new();
    for (id, source) in &config.signer {
        let Some(&family) = families.get(id.as_str()) else {
            return Err(SignerError::UnknownFamily { id: id.clone() });
        };
        let secret = source
            .load(env, std::path::Path::new(""))
            .map_err(|source| SignerError::Secret {
                id: id.clone(),
                source,
            })?;
        let signer = parse(secret.as_str(), family).map_err(|()| SignerError::Parse {
            id: id.clone(),
            family,
        })?;
        tracing::info!(signer = %id, family = %family, address = %signer.address(), "signer loaded");
        inner.insert(id.clone(), signer);
    }
    Ok(Signers { inner })
}

fn signer_families(config: &Config) -> Result<BTreeMap<&str, Family>, SignerError> {
    let mut families = BTreeMap::new();
    for network in &config.network {
        let family = match network.id.namespace() {
            "eip155" => Family::Evm,
            "solana" => Family::Svm,
            _ => continue,
        };
        for id in &network.signers {
            if let Some(previous) = families.insert(id.as_str(), family)
                && previous != family
            {
                return Err(SignerError::MixedFamily { id: id.clone() });
            }
        }
    }
    Ok(families)
}

fn parse(secret: &str, family: Family) -> Result<Signer, ()> {
    match family {
        Family::Evm => FacilitatorAccount::from_hex(secret)
            .map(|account| Signer::Evm(Box::new(account)))
            .map_err(|_| ()),
        Family::Svm => parse_svm(secret).map(|signer| Signer::Svm(Box::new(signer))),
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
