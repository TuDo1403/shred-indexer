//! Audit tooling: checks the indexer against the chain.

/// Parsing blocks and frames allocates heavily; mimalloc is faster at it than the system allocator and
/// uses less memory (`docs/audit/2026-11-build-and-profile.md`). Set here and not in a library crate, so
/// a consumer of the libraries keeps its own.
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

use clap::{Parser, Subcommand};
use risex_audit::{
    bootstrap::{self, BootstrapArgs},
    collect::{self, CollectArgs},
    dropbooks::{self, DropBooksArgs},
    history::{self, HistoryCommand},
    index::{self, IndexCommand},
    log::{self, LogCommand},
    mirror::{self, MirrorArgs},
    replay::{self, ReplayArgs},
    shadow::{self, ShadowArgs},
    shreds::{self, ShredsCommand},
    spot::{self, SpotArgs},
    statediff::{self, DiffArgs},
    verify::{self, VerifyArgs},
    views::{self, ViewsArgs},
    whois::{self, WhoisArgs},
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
    /// Run the reducer over transactions and compare its state with the storage each one wrote; exits
    /// with 1 on a mismatch, an error or an uncovered write, or when nothing was verified or compared.
    Verify(VerifyArgs),
    /// Import the whole state from storage at one block and write it as a snapshot; exits with 1, and writes
    /// no snapshot, when a book failed to import.
    Bootstrap(BootstrapArgs),
    /// Write a snapshot without the order books of the markets with the most open interest, and print
    /// their ids: a start from which the indexer marks what events do not determine.
    DropBooks(DropBooksArgs),
    /// Print the accounts that user ids stand for in a snapshot.
    Whois(WhoisArgs),
    /// Compare two snapshots of one block field by field; exits with 1 when they differ.
    DiffSnapshots(DiffArgs),
    /// Apply recorded blocks to a snapshot and write the state they end in as a snapshot; exits with 1
    /// on a reducer error or an undecodable log.
    Shadow(ShadowArgs),
    /// Shred commands: record the shred stream, and check that the storage words its shreds carry equal
    /// the state the reducer builds from their events.
    #[command(subcommand)]
    Shreds(ShredsCommand),
    /// Replay recorded blocks against the order-book mirror and compare it with storage and the views; exits
    /// with 1 when anything differs, a transaction has a reducer error or a missing slot, a book was dropped
    /// or a mark failed, a listed book was not held to the end, or no margin number was compared.
    Replay(ReplayArgs),
    /// Compare the views computed from a snapshot with the contract's views at its block; exits with 1
    /// when a number differs, one was skipped as unknown (a market with no book, or one that cannot be
    /// projected, included), an account has no address, or nothing was compared.
    Views(ViewsArgs),
    /// Compare the spot balances, locks and fees of a snapshot with the contracts' views and storage at its block, for
    /// every registered account, and each token's holdings with what is owed in it; exits with 1 when a number differs,
    /// a view reverted, a token's holdings are short, an account's amounts could not be computed, or no account
    /// held anything.
    Spot(SpotArgs),
    /// Check the `@sol` citations against a contracts checkout: at the pinned revision every citation
    /// must equal the lock; at another revision exits with 1 when a cited item changed or is gone.
    Mirror(MirrorArgs),
    /// Event log commands: pack recorded blocks into a log, report what a log holds.
    #[command(subcommand)]
    Log(LogCommand),
    /// History commands: keep an anchor, write history snapshots, ask for the state at a block or after a
    /// transaction, report what a log directory covers.
    #[command(subcommand)]
    History(HistoryCommand),
    /// Index commands: what the index store holds, an account or a transaction through it, and its
    /// comparison with a scan of the log and with the state engine's replay (exits with 1 on any difference,
    /// and for `index history` when nothing was compared).
    #[command(subcommand)]
    Index(IndexCommand),
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    // The libraries' warnings (a log that does not decode, a segment that could not be read) go to stderr.
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .init();
    // Each command has written its files and printed its summary by the time it says it did not pass.
    let passed = match Cli::parse().command {
        Command::Collect(args) => collect::run(args).await.map(|()| true),
        Command::Verify(args) => verify::run(args).await,
        Command::Replay(args) => replay::run(args).await,
        Command::Bootstrap(args) => bootstrap::run(args).await,
        Command::Shadow(args) => {
            let report = shadow::run(args).await?;
            println!("{}", serde_json::to_string_pretty(&report)?);
            Ok(!report.failed())
        }
        Command::Shreds(command) => match command {
            ShredsCommand::Record(args) => {
                let report = shreds::record(args).await?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                Ok(!report.failed())
            }
            ShredsCommand::Check(args) => {
                let report = shreds::check(&args)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                Ok(!report.failed())
            }
        },
        Command::DropBooks(args) => {
            println!("{}", serde_json::to_string(&dropbooks::run(&args)?)?);
            Ok(true)
        }
        Command::Whois(args) => {
            println!("{}", serde_json::to_string(&whois::run(&args)?)?);
            Ok(true)
        }
        Command::DiffSnapshots(args) => statediff::run(&args),
        Command::Views(args) => views::run(args).await,
        Command::Spot(args) => spot::run(args).await,
        Command::Mirror(args) => mirror::run(&args),
        Command::Log(command) => {
            let json = match command {
                LogCommand::Pack(args) => serde_json::to_string_pretty(&log::pack(args).await?),
                LogCommand::Stat(args) => serde_json::to_string_pretty(&log::stat(&args)?),
            };
            println!("{}", json?);
            Ok(true)
        }
        Command::History(command) => {
            let json = match command {
                HistoryCommand::Anchor(args) => {
                    serde_json::to_string_pretty(&history::anchor(&args)?)
                }
                HistoryCommand::Snapshots(args) => {
                    serde_json::to_string_pretty(&history::snapshots(&args)?)
                }
                HistoryCommand::StateAt(args) => {
                    serde_json::to_string_pretty(&history::state_at(&args)?)
                }
                HistoryCommand::Status(args) => {
                    serde_json::to_string_pretty(&history::status(&args)?)
                }
            };
            println!("{}", json?);
            Ok(true)
        }
        Command::Index(command) => match command {
            IndexCommand::Stat(args) => {
                println!("{}", serde_json::to_string_pretty(&index::stat(&args)?)?);
                Ok(true)
            }
            IndexCommand::Account(args) => {
                println!("{}", serde_json::to_string_pretty(&index::account(&args)?)?);
                Ok(true)
            }
            IndexCommand::Tx(args) => {
                println!("{}", serde_json::to_string_pretty(&index::tx(&args)?)?);
                Ok(true)
            }
            IndexCommand::History(args) => index::print_history(&index::history(&args)?),
            IndexCommand::Check(args) => {
                let report = index::check(&args)?;
                println!("{}", serde_json::to_string_pretty(&report)?);
                Ok(report.difference_count == 0)
            }
        },
    }?;
    if !passed {
        std::process::exit(1);
    }
    Ok(())
}
