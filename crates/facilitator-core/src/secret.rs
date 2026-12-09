//! Secret values and the file or environment sources that provide them.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use zeroize::Zeroizing;

/// A secret string whose memory is zeroized on drop.
///
/// The type intentionally has no `Display` implementation; `Debug` is redacted.
pub struct Secret(Zeroizing<String>);

impl Secret {
    /// Creates a secret from an untrimmed buffer, trimming trailing CR/LF while
    /// the original buffer is zeroized.
    #[must_use]
    pub fn from_untrimmed(raw: String) -> Self {
        trim_secret(raw)
    }

    /// The secret value for immediate parsing or use.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Resolves configured secret sources. Each edition provides one.
pub trait SecretStore {
    /// Loads the secret named by `source`.
    ///
    /// # Errors
    /// Returns [`SecretError`] when the source cannot be resolved.
    fn load(&self, source: &SecretSource) -> Result<Secret, SecretError>;
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(<redacted>)")
    }
}

/// Access to environment variables, injected for tests.
pub trait Env {
    /// Reads one environment variable, or `None` when unset or not Unicode.
    fn var(&self, name: &str) -> Option<String>;
}

impl<T: Env + ?Sized> Env for &T {
    fn var(&self, name: &str) -> Option<String> {
        (**self).var(name)
    }
}

/// A source of one secret value.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum SecretSource {
    /// Read the secret from a regular file with owner-only permissions.
    File {
        /// The file path. Relative paths resolve against the configuration file's directory.
        path: PathBuf,
    },
    /// Read the secret from an environment variable.
    Env {
        /// The environment variable name.
        var: String,
    },
}

impl SecretSource {
    /// Resolves a relative file path against `base` in place.
    pub(crate) fn resolve_paths(&mut self, base: &Path) {
        if let Self::File { path } = self {
            resolve_path(path, base);
        }
    }
}

fn resolve_path(path: &mut PathBuf, base: &Path) {
    if path.is_relative() {
        *path = base.join(&path);
    }
}

/// Why a secret could not be loaded.
#[derive(Debug, thiserror::Error)]
pub enum SecretError {
    /// The file does not exist.
    #[error("secret file {path} does not exist")]
    FileMissing {
        /// The resolved file path.
        path: PathBuf,
    },
    /// The path is not a regular file after following symlinks.
    #[error("secret file {path} is not a regular file")]
    FileNotRegular {
        /// The resolved file path.
        path: PathBuf,
    },
    /// The file is readable by group or others.
    #[error("secret file {path} has permissive mode {mode:o}")]
    FilePermissions {
        /// The resolved file path.
        path: PathBuf,
        /// The Unix permission bits.
        mode: u32,
    },
    /// The file could not be read.
    #[error("secret file {path} could not be read")]
    FileUnreadable {
        /// The resolved file path.
        path: PathBuf,
    },
    /// File sources are unsupported on this platform.
    #[error("secret file sources are unsupported on this platform")]
    FileUnsupported,
    /// The environment variable is unset.
    #[error("environment variable {var} is not set")]
    EnvMissing {
        /// The variable name.
        var: String,
    },
    /// The environment variable is empty after line-ending trimming.
    #[error("environment variable {var} is empty")]
    EnvEmpty {
        /// The variable name.
        var: String,
    },
}

/// Loads one secret from an environment variable.
///
/// The variable must be set and non-empty after trailing CR/LF trimming.
///
/// # Errors
/// Returns [`SecretError`] when the variable is unset or empty.
pub fn load_env(env: &dyn Env, var: &str) -> Result<Secret, SecretError> {
    let Some(raw) = env.var(var) else {
        return Err(SecretError::EnvMissing {
            var: var.to_owned(),
        });
    };
    let secret = trim_secret(raw);
    if secret.as_str().is_empty() {
        return Err(SecretError::EnvEmpty {
            var: var.to_owned(),
        });
    }
    Ok(secret)
}

fn trim_secret(raw: String) -> Secret {
    let raw = Zeroizing::new(raw);
    Secret(Zeroizing::new(
        raw.trim_end_matches(['\r', '\n']).to_owned(),
    ))
}
