//! The `shadow` command: recorded blocks applied to one state carried from a snapshot, with no network.
//!
//! The state it ends in must equal a fresh import at the end block (`diff-snapshots`). A reducer error is
//! recorded and the run continues: stopping and re-seeding is the production policy, and a verification
//! run has to see everything that goes wrong.

use std::{
    collections::BTreeMap,
    path::PathBuf,
    time::{Duration, Instant},
};

use alloy::primitives::B256;
use eyre::{WrapErr, bail, ensure};
use rise_log::Reader;
use rise_source::{Block, BlockSource, FileSource};
use risex_dapp::{ErrorRow, InexactRow, Risex, write_jsonl};
use risex_history::apply_block_with;
use serde::Serialize;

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
    /// Time in the reducer's apply of every transaction, summed. Reading and decoding are not in it.
    pub apply_micros_total: u64,
    /// The transactions whose apply took longest, slowest first, at most 16.
    pub slowest_txs: Vec<SlowTx>,
}

/// One of the slowest transactions of a shadow run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlowTx {
    /// Block of the transaction.
    pub block: u64,
    /// Its index in that block.
    pub tx_index: u32,
    /// Its hash.
    pub tx_hash: B256,
    /// Logs it emitted.
    pub logs: u32,
    /// How long the reducer took to apply it.
    pub micros: u64,
}

const SLOWEST: usize = 16;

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
    /// Directory of recorded blocks (`<number>.json`). Give this or `--log`.
    #[arg(long, conflicts_with = "log", required_unless_present = "log")]
    pub dir: Option<PathBuf>,
    /// An event log directory (see the `log` command) to read the blocks from instead. The log holds only
    /// the transactions that have a log of a tracked contract, so `txs` in the report counts those.
    #[arg(long)]
    pub log: Option<PathBuf>,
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

/// Where the blocks come from.
enum Blocks<'a> {
    Files(FileSource),
    Log(rise_log::Blocks<'a>),
}

impl Blocks<'_> {
    /// Block `number`, which for a log must be the next one of the range it was opened for.
    async fn next(&mut self, number: u64) -> eyre::Result<Block> {
        match self {
            Self::Files(source) => Ok(source.block(number).await?),
            Self::Log(blocks) => Ok(blocks
                .next()
                .ok_or_else(|| eyre::eyre!("the log ended before block {number}"))??
                .to_block()),
        }
    }
}

/// Runs the `shadow` command.
pub async fn run(args: ShadowArgs) -> eyre::Result<ShadowReport> {
    let (header, state) = rise_store::read::<risex_state::state::State>(
        &args.snapshot,
        &risex_state::reducer_version(),
    )
    .wrap_err_with(|| format!("reading {}", args.snapshot.display()))?;
    let mut risex = Risex::new(state);
    ensure!(
        header.block + 1 == args.from && args.from <= args.to,
        "the snapshot is as of block {}: the first block to apply is {}, not {}",
        header.block,
        header.block + 1,
        args.from
    );
    // The reader outlives the iterator that borrows it.
    let reader;
    let mut blocks = match (&args.dir, &args.log) {
        (Some(dir), None) => Blocks::Files(FileSource::new(dir)),
        (None, Some(log)) => {
            reader =
                Reader::open(log).wrap_err_with(|| format!("opening the log {}", log.display()))?;
            Blocks::Log(reader.blocks(args.from, args.to))
        }
        _ => bail!("give --dir or --log, not both"),
    };
    let mut report = ShadowReport::default();
    let (mut errors, mut inexact) = (Vec::new(), Vec::new());
    let mut end = (header.block_hash, header.timestamp);
    let mut applying = Duration::ZERO;
    for number in args.from..=args.to {
        let block = blocks
            .next(number)
            .await
            .wrap_err_with(|| format!("recorded block {number}"))?;
        // The order of block time and transactions is `risex-history`'s, shared with the state engine; what
        // is done around each transaction is this command's.
        apply_block_with(&mut risex, &block, None, |risex, tx| {
            let state = &mut risex.state;
            let began = Instant::now();
            let failed = state.apply_tx(&tx.logs);
            let took = began.elapsed();
            applying += took;
            let micros = u64::try_from(took.as_micros()).unwrap_or(u64::MAX);
            let at = report.slowest_txs.partition_point(|t| t.micros >= micros);
            if at < SLOWEST {
                report.slowest_txs.truncate(SLOWEST - 1);
                report.slowest_txs.insert(
                    at,
                    SlowTx {
                        block: number,
                        tx_index: tx.tx_index,
                        tx_hash: tx.tx_hash,
                        logs: u32::try_from(tx.logs.len()).unwrap_or(u32::MAX),
                        micros,
                    },
                );
            }
            errors.extend(failed.errors.into_iter().map(|error| ErrorRow {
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
        });
        report.blocks += 1;
        report.txs += block.txs.len() as u64;
        end = (block.hash, block.timestamp);
    }
    report.errors = errors.len() as u64;
    report.apply_micros_total = u64::try_from(applying.as_micros()).unwrap_or(u64::MAX);

    std::fs::create_dir_all(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    write_jsonl(&args.out.join("errors.jsonl"), &errors)?;
    write_jsonl(&args.out.join("inexact.jsonl"), &inexact)?;
    rise_store::write(
        &args.out_snapshot,
        &risex_state::reducer_version(),
        header.chain_id,
        args.to,
        end.0,
        end.1,
        &risex.state,
    )?;
    Ok(report)
}
