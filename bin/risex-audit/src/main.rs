//! Event-completeness audit tooling.

use clap::{Parser, Subcommand};
use risex_audit::{
    bootstrap::{self, BootstrapArgs},
    collect::{self, CollectArgs},
    import::{self, ImportArgs},
    replay::{self, ReplayArgs},
    report::{self, ReportArgs},
    shadow::{self, ShadowArgs},
    statediff::{self, DiffArgs},
    verify::{self, VerifyArgs},
    views::{self, ViewsArgs},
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
    /// Import order books from storage at one block and print what they hold.
    ImportBook(ImportArgs),
    /// Import the whole state from storage at one block and write it as a snapshot.
    Bootstrap(BootstrapArgs),
    /// Compare two snapshots of one block field by field; exits with 1 when they differ.
    DiffSnapshots(DiffArgs),
    /// Apply recorded blocks to a snapshot and write the state they end in as a snapshot.
    Shadow(ShadowArgs),
    /// Replay recorded blocks against the order-book mirror and compare it with storage and the views.
    Replay(ReplayArgs),
    /// Compare the views computed from a snapshot with the contract's views at its block; exits with 1
    /// when a number differs.
    Views(ViewsArgs),
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    match Cli::parse().command {
        Command::Collect(args) => collect::run(args).await,
        Command::Report(args) => report::run(&args),
        Command::Verify(args) => verify::run(args).await,
        Command::ImportBook(args) => import::run(&args),
        Command::Replay(args) => replay::run(args).await,
        Command::Bootstrap(args) => bootstrap::run(args).await,
        Command::Shadow(args) => {
            let report = shadow::run(args).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(())
        }
        Command::DiffSnapshots(args) => {
            if !statediff::run(&args)? {
                std::process::exit(1);
            }
            Ok(())
        }
        Command::Views(args) => {
            if !views::run(args).await? {
                std::process::exit(1);
            }
            Ok(())
        }
    }
}
