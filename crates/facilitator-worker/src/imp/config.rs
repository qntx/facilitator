//! Workers configuration and secret-source resolution.

use std::path::Path;

use facilitator_core::config::{Config, Edition, Mode};
use facilitator_core::secret::{
    self, Env as CoreEnv, Secret, SecretError, SecretSource, SecretStore,
};

/// Core environment access over Workers string bindings.
pub(crate) struct WorkerEnv<'a> {
    env: &'a worker::Env,
}

impl<'a> WorkerEnv<'a> {
    /// Creates environment access for one Workers environment.
    pub(crate) const fn new(env: &'a worker::Env) -> Self {
        Self { env }
    }
}

impl CoreEnv for WorkerEnv<'_> {
    fn var(&self, name: &str) -> Option<String> {
        self.env
            .secret(name)
            .ok()
            .map(|secret| secret.to_string())
            .filter(|value| !value.is_empty())
    }
}

/// Secret resolution through Workers secrets; file sources do not exist on Workers.
pub(crate) struct WorkerSecretStore<'a> {
    env: &'a worker::Env,
}

impl<'a> WorkerSecretStore<'a> {
    /// Creates a secret store for one Workers environment.
    pub(crate) const fn new(env: &'a worker::Env) -> Self {
        Self { env }
    }
}

impl SecretStore for WorkerSecretStore<'_> {
    fn load(&self, source: &SecretSource) -> Result<Secret, SecretError> {
        match source {
            SecretSource::File { .. } => Err(SecretError::FileUnsupported),
            SecretSource::Env { var } => secret::load_env(&WorkerEnv::new(self.env), var),
        }
    }
}

/// Loads and validates the facilitator configuration from `FACILITATOR_CONFIG`.
///
/// The returned error is validation text only; secret values are never included.
pub(crate) fn load_config(env: &worker::Env) -> Result<Config, String> {
    let access = WorkerEnv::new(env);
    let text = access
        .var("FACILITATOR_CONFIG")
        .ok_or_else(|| "environment variable FACILITATOR_CONFIG is not set".to_owned())?;
    facilitator_core::config::load_str(
        &text,
        Path::new("FACILITATOR_CONFIG"),
        &access,
        Mode {
            dev: false,
            edition: Edition::Workers,
        },
    )
    .map_err(|error| error.to_string())
}

/// Configuration error response for the Workers runtime: the product body with status 500.
///
/// # Errors
///
/// Returns a worker error when the response cannot be constructed.
pub(crate) fn configuration_response() -> worker::Result<worker::Response> {
    let body = serde_json::json!({"error":"configuration"});
    Ok(worker::Response::from_json(&body)?.with_status(500))
}
