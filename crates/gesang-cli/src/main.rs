#![forbid(unsafe_code)]
//! Binary entrypoint for `gesang`.

use std::process::ExitCode;

use clap::Parser as _;
use gesang_cli::{Cli, run};

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if let Err(error) = run(cli).await {
        eprintln!("error: {error}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
