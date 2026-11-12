//! The `shadow` command: recorded blocks applied to one state carried from a snapshot, with no network.
//!
//! The state it ends in must equal a fresh import at the end block (`diff-snapshots`). A reducer error is
//! recorded and the run continues: stopping and re-seeding is the production policy, and a verification
//! run has to see everything that goes wrong.

use std::{collections::BTreeMap, path::PathBuf};

use eyre::{WrapErr, ensure};
use risex_indexer::run::{ErrorRow, InexactRow};
use risex_source::{BlockSource, FileSource};
use serde::Serialize;

use crate::replay::write_jsonl;

/// What a shadow run applied.
#[derive(Debug, Default, Serialize)]
pub struct ShadowReport {
    /// Blocks applied.
    pub blocks: u64,
    /// Transactions applied, those without logs included.
    pub txs: u64,
    /// Reducer errors.
    pub errors: u64,
    /// Positions reported as not exact, by reason.
    pub inexact: BTreeMap<String, u64>,
}

impl ShadowReport {
    /// Whether the command exits non-zero: the reducer reported an error, so the state written is not
    /// one to compare.
    pub const fn failed(&self) -> bool {
        self.errors != 0
    }
}

/// Arguments of the `shadow` command.
#[derive(Debug, clap::Args)]
pub struct ShadowArgs {
    /// The snapshot to start from, as of block `from - 1`.
    #[arg(long)]
    pub snapshot: PathBuf,
    /// Directory of recorded blocks (`<number>.json`).
    #[arg(long)]
    pub dir: PathBuf,
    /// First block applied.
    #[arg(long)]
    pub from: u64,
    /// Last block applied.
    #[arg(long)]
    pub to: u64,
    /// Where the state after block `to` is written as a snapshot.
    #[arg(long)]
    pub out_snapshot: PathBuf,
    /// Directory for `errors.jsonl` and `inexact.jsonl`.
    #[arg(long)]
    pub out: PathBuf,
}

/// Runs the `shadow` command.
pub async fn run(args: ShadowArgs) -> eyre::Result<ShadowReport> {
    let (header, mut state) = risex_store::read(&args.snapshot)
        .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    ensure!(
        header.block + 1 == args.from && args.from <= args.to,
        "the snapshot is as of block {}: the first block to apply is {}, not {}",
        header.block,
        header.block + 1,
        args.from
    );
    let mut source = FileSource::new(&args.dir);
    let mut report = ShadowReport::default();
    let (mut errors, mut inexact) = (Vec::new(), Vec::new());
    let mut end = (header.block_hash, header.timestamp);
    for number in args.from..=args.to {
        let block = source
            .block(number)
            .await
            .wrap_err_with(|| format!("recorded block {number}"))?;
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            errors.extend(state.apply_tx(&tx.logs).into_iter().map(|error| ErrorRow {
                block: number,
                tx_index: tx.tx_index,
                tx: tx.tx_hash,
                error: error.to_string(),
            }));
            for (market, user, why) in state.take_inexact() {
                let reason = format!("{why:?}");
                *report.inexact.entry(reason.clone()).or_default() += 1;
                inexact.push(InexactRow {
                    block: number,
                    tx: tx.tx_hash,
                    market,
                    user,
                    reason,
                });
            }
        }
        report.blocks += 1;
        report.txs += block.txs.len() as u64;
        end = (block.hash, block.timestamp);
    }
    report.errors = errors.len() as u64;

    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    write_jsonl(&args.out.join("errors.jsonl"), &errors)?;
    write_jsonl(&args.out.join("inexact.jsonl"), &inexact)?;
    risex_store::write(
        &args.out_snapshot,
        header.chain_id,
        args.to,
        end.0,
        end.1,
        &state,
    )?;
    Ok(report)
}
