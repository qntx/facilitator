//! Thin binary entry point for the facilitator.

#![forbid(unsafe_code)]

use std::process::ExitCode;

use clap::Parser;
use facilitator::cli::{self, Cli};

fn main() -> ExitCode {
    facilitator::telemetry::install();
    let cli = Cli::parse();
    match cli::run(cli) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            tracing::error!(error = %error, "facilitator command failed");
            ExitCode::FAILURE
        }
    }
}
