//! Command-line parsing and execution.

use std::io::Write as _;
use std::path::PathBuf;

use clap::{Parser, Subcommand};

use crate::config::{self, Mode};
use crate::rpc::{self, RpcLoadError};
use crate::secret::SystemEnv;
use crate::signer::{self, SignerError};

/// The facilitator command-line interface.
#[derive(Clone, Debug, Parser)]
#[command(name = "facilitator", version, about, propagate_version = true)]
pub struct Cli {
    /// Command to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Facilitator commands.
#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Load and validate configuration, signer keys and RPC endpoint secrets.
    Check {
        /// Path to the TOML configuration file.
        #[arg(long)]
        config: PathBuf,
    },
}

/// Why command execution failed.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// Configuration loading or validation failed.
    #[error("{0}")]
    Config(#[from] config::ConfigError),
    /// Signer loading failed.
    #[error("{0}")]
    Signer(#[from] SignerError),
    /// RPC endpoint loading failed.
    #[error("{0}")]
    Rpc(#[from] RpcLoadError),
    /// Writing the human-readable check summary failed.
    #[error("failed to write check summary: {0}")]
    Output(#[from] std::io::Error),
}

/// Executes the parsed command.
///
/// # Errors
/// Returns [`CliError`] when loading fails or the summary cannot be written.
pub fn run(cli: Cli) -> Result<(), CliError> {
    match cli.command {
        Command::Check { config } => check(&config),
    }
}

fn check(path: &std::path::Path) -> Result<(), CliError> {
    let env = SystemEnv;
    let mode = Mode::new(false, &env);
    let config = config::load(path, &env, &mode)?;
    let signers = signer::load(&config, &env)?;
    let rpc = rpc::load(&config, &env)?;

    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    writeln!(out, "configuration: ok")?;
    for (id, signer) in signers.iter() {
        writeln!(
            out,
            "signer {id}: family={} address={}",
            signer.family(),
            signer.address()
        )?;
    }
    for network in &rpc {
        writeln!(
            out,
            "network {}: rpc endpoints loaded={}",
            network.network,
            network.endpoints.len()
        )?;
    }
    writeln!(out, "check: ok")?;
    Ok(())
}
