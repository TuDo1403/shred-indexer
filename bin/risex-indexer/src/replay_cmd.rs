//! `shred-indexer replay`: plugins over a past range of the recorded log (see `rise_engine::replay`).

use std::{path::PathBuf, process::ExitCode};

use clap::Args;
use eyre::WrapErr;
use risex_dapp::{Risex, history::LABELS};

/// What `replay` takes: no setting of a plugin, each runs as it does with no flags.
#[derive(Debug, Args)]
pub(crate) struct ReplayArgs {
    /// The log directory: its anchors, history snapshots and segments. Only read.
    #[arg(long)]
    log: PathBuf,
    /// The first block replayed. The state before it comes from the log's history, so it must be reachable
    /// there, and the log must hold every block of the range.
    #[arg(long)]
    from: u64,
    /// The last block replayed: the plugins end here.
    #[arg(long)]
    to: u64,
    /// A plugin to run, by name (repeatable): the same names as `run --plugin`, and `airdrop:token=ADDRESS`, which only a
    /// replay takes: each user's average balance of the token over the range, as a Merkle tree.
    #[arg(long = "plugin", value_name = "NAME", required = true, value_parser = risex_indexer::plugins::parse)]
    plugin: Vec<String>,
    /// Where everything is written, created if missing: `intents.jsonl` and `alerts.jsonl`, each when its first
    /// line is, what each plugin writes as its live run does (risk: `verdicts.jsonl`) and what each worker writes
    /// at the end (airdrop: `root.json` and `proofs.jsonl`).
    #[arg(long)]
    out: PathBuf,
}

/// Replays, prints the host's report as JSON, and exits 1 when an output did not reach its consumer.
pub(crate) fn replay(args: &ReplayArgs) -> eyre::Result<ExitCode> {
    let plugins = risex_indexer::plugins::for_replay(&args.plugin, &args.out)?;
    let report = rise_engine::replay::replay::<Risex>(
        &args.log, LABELS, args.from, args.to, plugins, &args.out,
    )
    .wrap_err_with(|| format!("replaying blocks {}..={}", args.from, args.to))?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(if report.healthy() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}
