//! Native secret storage: process environment variables and permission-checked files.

use std::path::Path;

pub use facilitator_core::secret::{Env, Secret, SecretError, SecretSource, SecretStore};

/// The process environment.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemEnv;

impl Env for SystemEnv {
    fn var(&self, name: &str) -> Option<String> {
        std::env::var(name).ok()
    }
}

/// The native secret store.
#[derive(Clone, Copy, Debug, Default)]
pub struct NativeSecretStore<E = SystemEnv> {
    env: E,
}

impl<E> NativeSecretStore<E> {
    /// Creates a store over one environment implementation.
    pub const fn new(env: E) -> Self {
        Self { env }
    }
}

impl<E: Env> SecretStore for NativeSecretStore<E> {
    fn load(&self, source: &SecretSource) -> Result<Secret, SecretError> {
        match source {
            SecretSource::File { path } => load_file(path, &self.env),
            SecretSource::Env { var } => facilitator_core::secret::load_env(&self.env, var),
        }
    }
}

fn load_file(path: &Path, env: &dyn Env) -> Result<Secret, SecretError> {
    load_file_platform(path, env)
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
fn load_file_platform(path: &Path, env: &dyn Env) -> Result<Secret, SecretError> {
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
    let mut raw = zeroize::Zeroizing::new(Vec::with_capacity(capacity));
    std::io::Read::read_to_end(&mut file, &mut raw).map_err(|_| SecretError::FileUnreadable {
        path: path.to_path_buf(),
    })?;
    let text = std::str::from_utf8(&raw).map_err(|_| SecretError::FileUnreadable {
        path: path.to_path_buf(),
    })?;
    Ok(Secret::from_untrimmed(text.to_owned()))
}

#[cfg(not(unix))]
fn load_file_platform(_path: &Path, _env: &dyn Env) -> Result<Secret, SecretError> {
    Err(SecretError::FileUnsupported)
}
