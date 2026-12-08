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
    /// The secret value for immediate parsing or use.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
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

/// The process environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemEnv;

impl Env for SystemEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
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

    /// Loads the secret.
    ///
    /// Files must be regular files after following symlinks, readable and have no
    /// group or other permission bits on Unix. A group-read bit is accepted only
    /// inside the systemd `$CREDENTIALS_DIRECTORY`, where systemd uses a confined
    /// per-service directory and ACLs rather than the group bits for access control.
    /// Non-Unix file sources are refused.
    /// Environment variables must be set and non-empty. Trailing CR/LF bytes are
    /// trimmed while the untrimmed buffer is zeroized.
    ///
    /// # Errors
    /// Returns a typed [`SecretError`] naming the file or variable, never the value.
    pub fn load(&self, env: &dyn Env) -> Result<Secret, SecretError> {
        match self {
            Self::File { path } => load_file(path, env),
            Self::Env { var } => load_env(env, var),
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

fn load_file(path: &Path, env: &dyn Env) -> Result<Secret, SecretError> {
    load_file_unix(path, env)
}

#[cfg(unix)]
fn systemd_credentials_file(path: &Path, env: &dyn Env) -> bool {
    let Some(directory) = env.var("CREDENTIALS_DIRECTORY") else {
        return false;
    };
    let Ok(directory) = std::fs::canonicalize(directory) else {
        return false;
    };
    let Ok(file) = std::fs::canonicalize(path) else {
        return false;
    };
    file.starts_with(directory)
}

#[cfg(unix)]
fn load_file_unix(path: &Path, env: &dyn Env) -> Result<Secret, SecretError> {
    use std::os::unix::fs::PermissionsExt;

    let metadata = match std::fs::metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(SecretError::FileMissing {
                path: path.to_path_buf(),
            });
        }
        Err(_) => {
            return Err(SecretError::FileUnreadable {
                path: path.to_path_buf(),
            });
        }
    };
    if !metadata.is_file() {
        return Err(SecretError::FileNotRegular {
            path: path.to_path_buf(),
        });
    }
    let mode = metadata.permissions().mode() & 0o777;
    let group_other = mode & 0o077;
    let systemd_credential = group_other == 0o040 && systemd_credentials_file(path, env);
    if group_other != 0 && !systemd_credential {
        return Err(SecretError::FilePermissions {
            path: path.to_path_buf(),
            mode,
        });
    }
    let mut file = std::fs::File::open(path).map_err(|_| SecretError::FileUnreadable {
        path: path.to_path_buf(),
    })?;
    let capacity = usize::try_from(metadata.len()).unwrap_or(usize::MAX);
    let mut raw = Zeroizing::new(Vec::with_capacity(capacity));
    std::io::Read::read_to_end(&mut file, &mut raw).map_err(|_| SecretError::FileUnreadable {
        path: path.to_path_buf(),
    })?;
    let text = std::str::from_utf8(&raw).map_err(|_| SecretError::FileUnreadable {
        path: path.to_path_buf(),
    })?;
    Ok(trim_secret(text.to_owned()))
}

#[cfg(not(unix))]
fn load_file_unix(_path: &Path, _env: &dyn Env) -> Result<Secret, SecretError> {
    Err(SecretError::FileUnsupported)
}

fn load_env(env: &dyn Env, var: &str) -> Result<Secret, SecretError> {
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
