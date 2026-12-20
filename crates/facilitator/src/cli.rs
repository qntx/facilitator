//! Command-line parsing and execution.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::error::ErrorKind;
use clap::{CommandFactory, Parser, Subcommand, ValueEnum};
use facilitator_core::config::{Config, Edition, Mode};
use facilitator_core::rpc::{self, NetworkRpc, RpcLoadError};
use facilitator_core::signer::{self, SignerError, Signers};

use crate::config;
use crate::secret::SystemEnv;

/// The facilitator command-line interface.
#[derive(Clone, Debug, Parser)]
#[command(name = "facilitator", version, about, propagate_version = true)]
pub struct Cli {
    /// Command to execute.
    #[command(subcommand)]
    pub command: Command,
}

/// Product edition selected for validation.
#[derive(Clone, Copy, Debug, Default, ValueEnum)]
pub enum EditionArg {
    /// Native edition rules.
    #[default]
    Native,
    /// Cloudflare Workers edition rules.
    Workers,
}

impl From<EditionArg> for Edition {
    fn from(value: EditionArg) -> Self {
        match value {
            EditionArg::Native => Self::Native,
            EditionArg::Workers => Self::Workers,
        }
    }
}

/// Facilitator commands.
#[derive(Clone, Debug, Subcommand)]
pub enum Command {
    /// Load and validate configuration, signer keys and RPC endpoint secrets.
    Check {
        /// Path to the TOML configuration file.
        #[arg(long)]
        config: PathBuf,
        /// Run ledger and network probes.
        #[arg(long)]
        probe: bool,
        /// Edition rules to validate.
        #[arg(long, value_enum, default_value_t)]
        edition: EditionArg,
    },
    /// Run the facilitator HTTP service.
    Serve {
        /// Path to the TOML configuration file.
        #[arg(long)]
        config: PathBuf,
        /// Permit development-only settings.
        #[arg(long)]
        dev: bool,
    },
}

/// Why command execution failed.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// Configuration loading or validation failed.
    #[error("{0}")]
    Config(#[from] facilitator_core::config::ConfigError),
    /// Signer loading failed.
    #[error("{0}")]
    Signer(#[from] SignerError),
    /// RPC endpoint loading failed.
    #[error("{0}")]
    Rpc(#[from] RpcLoadError),
    /// The shared HTTP transport could not be built.
    #[error("{0}")]
    Transport(#[from] r402::transport::BuildError),
    /// Runtime wiring failed.
    #[error("wiring failed: {0}")]
    Wiring(#[from] crate::wiring::WiringError),
    /// A fatal startup probe failed.
    #[error("startup probe failed: {0}")]
    Startup(#[from] facilitator_core::ready::StartupError),
    /// Metrics installation failed.
    #[error("metrics failed: {0}")]
    Metrics(#[from] crate::metrics::MetricsError),
    /// A configured listener could not be bound.
    #[error("cannot bind {address}: {source}")]
    Bind {
        /// Listener address.
        address: SocketAddr,
        /// Operating-system bind error.
        source: std::io::Error,
    },
    /// One or more probes failed.
    #[error("probe failed")]
    ProbeFailed,
    /// Writing the human-readable check summary failed.
    #[error("failed to write check summary: {0}")]
    Output(#[from] std::io::Error),
}

/// Parses the process command line, applying cross-flag usage rules.
#[must_use]
pub fn parse() -> Cli {
    let cli = Cli::parse();
    if matches!(
        cli.command,
        Command::Check {
            probe: true,
            edition: EditionArg::Workers,
            ..
        }
    ) {
        Cli::command()
            .error(
                ErrorKind::ArgumentConflict,
                "--probe cannot be used with --edition workers",
            )
            .exit();
    }
    cli
}

/// Executes the parsed command.
///
/// # Errors
/// Returns [`CliError`] when loading, probing or serving fails.
pub async fn run(cli: Cli) -> Result<crate::lifecycle::Exit, CliError> {
    match cli.command {
        Command::Check {
            config,
            probe,
            edition,
        } => {
            check(&config, probe, edition.into()).await?;
            Ok(crate::lifecycle::Exit::Clean {
                pending: Vec::new(),
            })
        }
        Command::Serve { config, dev } => serve(&config, dev).await,
    }
}

fn load_all(
    path: &std::path::Path,
    mode: Mode,
) -> Result<(Config, Signers, Vec<NetworkRpc>), CliError> {
    let env = SystemEnv;
    let config = config::load(path, &env, mode)?;
    let store = crate::secret::HostSecrets(&env);
    let signers = signer::load(&config, &store)?;
    let rpc = rpc::load(&config, &store)?;
    Ok((config, signers, rpc))
}

async fn check(path: &std::path::Path, probe: bool, edition: Edition) -> Result<(), CliError> {
    let (config, signers, endpoints) = load_all(
        path,
        Mode {
            dev: false,
            edition,
        },
    )?;
    let mut output = vec!["configuration: ok\n".to_owned()];
    for (id, signer) in signers.iter() {
        output.push(format!(
            "signer {id}: family={} address={}\n",
            signer.family(),
            signer.address()
        ));
    }
    for network in &endpoints {
        output.push(format!(
            "network {}: rpc endpoints loaded={}\n",
            network.network(),
            network.endpoint_count()
        ));
    }
    if probe {
        if let Some(sponsorship) = &config.limits.svm.ata_sponsorship {
            let clock: std::sync::Arc<dyn r402::core::time::Clock> =
                std::sync::Arc::new(r402::http::runtime::SystemClock);
            let sponsorship_ok = sponsorship.path.as_ref().is_some_and(|sponsorship_path| {
                crate::sponsor::SponsorStore::open(
                    sponsorship_path,
                    sponsorship.max_per_payer_per_day,
                    clock,
                )
                .is_ok()
            });
            if !sponsorship_ok {
                output.push("sponsorship store: failed\n".to_owned());
                print_stdout(&output.concat())?;
                return Err(CliError::ProbeFailed);
            }
            output.push("sponsorship store: ok\n".to_owned());
        }
        let (transport, entropy) = command_services()?;
        let wired = crate::wiring::build(
            &config,
            &signers,
            endpoints,
            &transport,
            entropy,
            std::sync::Arc::new(facilitator_core::metrics::MetricsObserver),
        )?;
        let readiness = facilitator_core::ready::Readiness::new(
            wired.ledger,
            wired.probes,
            std::process::id().to_string(),
        );
        let snapshot = readiness.snapshot().await;
        output.push(format!(
            "ledger probe: {}\n",
            if snapshot.ledger { "ok" } else { "failed" }
        ));
        let mut failed = !snapshot.ledger;
        for network in &snapshot.networks {
            let chain = network.chain.as_str();
            if network
                .endpoints
                .iter()
                .any(|endpoint| !matches!(endpoint, facilitator_core::ready::Check::Ok))
            {
                failed = true;
            }
            let signer_text = network
                .signers
                .iter()
                .map(|signer| {
                    let state = match signer.balance {
                        None => "unavailable".to_owned(),
                        Some(balance) if balance < signer.minimum => "low".to_owned(),
                        Some(_) => "ok".to_owned(),
                    };
                    format!(
                        "{} balance={} minimum={} {}",
                        signer.address,
                        signer
                            .balance
                            .map_or_else(|| "unknown".to_owned(), |value| value.to_string()),
                        signer.minimum,
                        state
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            let endpoint_text = network
                .endpoints
                .iter()
                .map(|endpoint| endpoint.as_str())
                .collect::<Vec<_>>()
                .join(",");
            output.push(format!(
                "network {}: chain={} endpoints={} {}\n",
                network.id, chain, endpoint_text, signer_text
            ));
        }
        if failed {
            print_stdout(&output.concat())?;
            return Err(CliError::ProbeFailed);
        }
    }
    output.push("check: ok\n".to_owned());
    print_stdout(&output.concat())
}

type SharedTransport = std::sync::Arc<dyn r402::transport::HttpTransport>;
type SharedEntropy = std::sync::Arc<dyn r402::core::entropy::Entropy>;

fn command_services() -> Result<(SharedTransport, SharedEntropy), CliError> {
    let transport: SharedTransport = std::sync::Arc::new(r402::transport::ReqwestTransport::new()?);
    let entropy: SharedEntropy = std::sync::Arc::new(r402::core::entropy::OsEntropy);
    Ok((transport, entropy))
}

fn print_stdout(output: &str) -> Result<(), CliError> {
    use std::io::Write as _;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    out.write_all(output.as_bytes())?;
    Ok(())
}

async fn serve(path: &std::path::Path, dev: bool) -> Result<crate::lifecycle::Exit, CliError> {
    let (config, signers, endpoints) = load_all(
        path,
        Mode {
            dev,
            ..Mode::default()
        },
    )?;
    let metrics_handle = crate::metrics::install()?;
    let (transport, entropy) = command_services()?;
    let wired = crate::wiring::build(
        &config,
        &signers,
        endpoints,
        &transport,
        entropy,
        std::sync::Arc::new(facilitator_core::metrics::MetricsObserver),
    )?;
    let readiness = std::sync::Arc::new(facilitator_core::ready::Readiness::new(
        std::sync::Arc::clone(&wired.ledger),
        wired.probes.clone(),
        std::process::id().to_string(),
    ));
    let first = readiness.snapshot().await;
    facilitator_core::ready::startup_check(&first)?;
    let api_listener = tokio::net::TcpListener::bind(config.server.listen)
        .await
        .map_err(|source| CliError::Bind {
            address: config.server.listen,
            source,
        })?;
    let metrics_listener = tokio::net::TcpListener::bind(config.server.metrics_listen)
        .await
        .map_err(|source| CliError::Bind {
            address: config.server.metrics_listen,
            source,
        })?;
    let (receiver, refresher) = crate::ready::start(
        std::sync::Arc::clone(&readiness),
        wired.facilitator.clone(),
        first,
    );
    let draining = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ready = crate::http::ReadyHandle::new(receiver, draining);
    let settings = facilitator_core::http::HttpSettings::from(&config);
    if settings.anonymous {
        tracing::warn!("anonymous access enabled; bearer authentication is not required");
    }
    let request_timeout = settings.request_timeout;
    let app = crate::http::router(wired.facilitator.clone(), settings, ready.clone());
    let metrics_app = crate::metrics::router(metrics_handle, wired.facilitator.clone());
    let sweep = wired.sqlite.map(crate::wiring::spawn_sweep);
    let plan = crate::lifecycle::ServePlan {
        app,
        metrics_app,
        api_listener,
        metrics_listener,
        facilitator: wired.facilitator,
        ready,
        refresher,
        sweep,
        shutdown_grace: config.settle.shutdown_grace,
        request_timeout,
    };
    Ok(crate::lifecycle::run(plan, crate::lifecycle::signals()).await)
}
