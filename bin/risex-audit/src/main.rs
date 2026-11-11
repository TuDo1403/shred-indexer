//! Event-completeness audit tooling.

use clap::{Parser, Subcommand};
use risex_audit::{
    collect::{self, CollectArgs},
    report::{self, ReportArgs},
    verify::{self, VerifyArgs},
};

#[derive(Debug, Parser)]
#[command(version, about)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

// Parsed once at startup, so the size gap between the argument structs costs nothing worth boxing for.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
enum Command {
    /// Sample transactions and write one row per storage slot each one wrote.
    Collect(CollectArgs),
    /// Aggregate `collect` rows into a per-field markdown report.
    Report(ReportArgs),
    /// Run the reducer over transactions and compare its state with the storage each one wrote.
    Verify(VerifyArgs),
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    match Cli::parse().command {
        Command::Collect(args) => collect::run(args).await,
        Command::Report(args) => report::run(&args),
        Command::Verify(args) => verify::run(args).await,
    }
}
