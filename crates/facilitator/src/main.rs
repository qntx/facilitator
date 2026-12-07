//! Thin binary entry point for the facilitator.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use facilitator::cli::{self, Cli};
use facilitator::lifecycle::Exit;

fn main() -> ExitCode {
    facilitator::telemetry::install();
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(error) => {
            tracing::error!(%error, "cannot create tokio runtime");
            return ExitCode::FAILURE;
        }
    };
    let result = runtime.block_on(cli::run(cli));
    match result {
        Ok(Exit::Clean { .. }) => ExitCode::SUCCESS,
        Ok(Exit::Forced) => {
            runtime.shutdown_background();
            ExitCode::FAILURE
        }
        Err(error) => {
            tracing::error!(error = %error, "facilitator command failed");
            runtime.shutdown_background();
            ExitCode::FAILURE
        }
    }
}
