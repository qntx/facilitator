//! Native configuration-file loading.

use std::path::Path;

use facilitator_core::config::{Config, ConfigError, Mode, load_str};
use facilitator_core::secret::Env;

/// Loads and validates configuration from `path`.
///
/// Relative file sources resolve against the configuration file's directory.
///
/// # Errors
/// Returns [`ConfigError`] for I/O, TOML, literal-secret or validation failures.
pub fn load(path: &Path, env: &dyn Env, mode: Mode) -> Result<Config, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_path_buf(),
        source,
    })?;
    load_str(&text, path, env, mode)
}
