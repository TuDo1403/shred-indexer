//! Event-completeness audit tooling.

use clap::{Parser, Subcommand};
use risex_audit::{
    collect::{self, CollectArgs},
    report::{self, ReportArgs},
};

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Sample transactions and write one row per storage slot each one wrote.
    Collect(CollectArgs),
    /// Aggregate `collect` rows into a per-field markdown report.
    Report(ReportArgs),
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    match Cli::parse().command {
        Command::Collect(args) => collect::run(args).await,
        Command::Report(args) => report::run(&args),
    }
}
