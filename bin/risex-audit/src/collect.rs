//! Samples transactions and attributes every storage slot each one wrote.
//!
//! For each sampled transaction the node is asked twice: once for the storage diff (which slots changed, and
//! from what to what) and once for an opcode trace (to learn the hash inputs behind those slots). Each written
//! slot of a tracked contract becomes one [`SlotRow`].

use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::PathBuf,
};

use alloy::{
    primitives::{Address, B256, Bytes, Log, U64, U256},
    providers::{Provider, RootProvider},
};
use clap::builder::RangedU64ValueParser;
use eyre::{WrapErr, bail};
use futures_util::{StreamExt, stream};
use rise_source::{BlockSource, FileSource, SourceError, TxLogs};
use risex_abi::{decode, event_name};
use risex_config::Emitters;
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    ctx::ChainArgs,
    resolve::{changed_members, name, resolve},
    trace::{Preimages, Step},
};
use risex_layout::layout::Layout;
use risex_layout::roots::Roots;

/// The node's `prestateTracer` output in diff mode: the changed storage of each touched account, before and
/// after. A slot set from zero appears only under `post`; a slot cleared to zero only under `pre`.
#[derive(Debug, Default, Deserialize)]
pub struct PrestateDiff {
    /// Values before the transaction.
    #[serde(default)]
    pub pre: BTreeMap<Address, Account>,
    /// Values after the transaction.
    #[serde(default)]
    pub post: BTreeMap<Address, Account>,
}

/// One account's side of a [`PrestateDiff`]. Balance, nonce and code are ignored.
#[derive(Debug, Default, Deserialize)]
pub struct Account {
    /// Slot to word.
    #[serde(default)]
    pub storage: BTreeMap<U256, U256>,
}

/// One storage slot written by one transaction.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotRow {
    /// The transaction.
    pub tx: B256,
    /// Its block.
    pub block: u64,
    /// The transaction's event class: see [`class_of`].
    pub class: String,
    /// Configured name of the contract whose storage this is.
    pub contract: String,
    /// The slot.
    pub slot: U256,
    /// Word before the transaction (zero when the slot was unset).
    pub pre: U256,
    /// Word after the transaction (zero when the slot was cleared).
    pub post: U256,
    /// The slot's path from its storage root; `None` when a hash input on the way was never seen.
    pub path: Option<String>,
    /// The struct holding the slot; `None` when the path has no layout.
    pub field: Option<String>,
    /// Members of that struct's slot whose bytes changed.
    pub changed: Vec<String>,
}

/// The transaction's tracked events as a sorted, comma-joined set of `emitter.Event`. Transactions with the
/// same class did the same kind of thing, so a few of each are enough to sample.
pub fn class_of(tx: &TxLogs, emitters: &Emitters) -> String {
    let events: BTreeSet<String> = tx
        .logs
        .iter()
        .filter_map(|log| {
            let emitter = emitters.name(&log.address)?;
            decode(log).ok()?;
            Some(format!("{emitter}.{}", event_name(log.topics().first()?)?))
        })
        .collect();
    events.into_iter().collect::<Vec<_>>().join(",")
}

/// The fixed inputs of attribution.
#[derive(Debug, Clone, Copy)]
pub struct Attributor<'a> {
    /// Storage roots.
    pub roots: &'a Roots,
    /// Namespace struct layouts.
    pub layout: &'a Layout,
    /// Tracked contracts.
    pub emitters: &'a Emitters,
}

impl Attributor<'_> {
    /// One row per slot in `pre ∪ post` of every tracked contract in `diff`.
    pub fn attribute(
        &self,
        tx: B256,
        block: u64,
        class: &str,
        diff: &PrestateDiff,
        pre: &Preimages,
    ) -> Vec<SlotRow> {
        let none = Account::default();
        let addresses: BTreeSet<&Address> = diff.pre.keys().chain(diff.post.keys()).collect();
        let mut rows = Vec::new();
        for address in addresses {
            let Some(contract) = self.emitters.name(address) else {
                continue;
            };
            let before = &diff.pre.get(address).unwrap_or(&none).storage;
            let after = &diff.post.get(address).unwrap_or(&none).storage;
            let slots: BTreeSet<&U256> = before.keys().chain(after.keys()).collect();
            for slot in slots {
                let word_before = before.get(slot).copied().unwrap_or_default();
                let word_after = after.get(slot).copied().unwrap_or_default();
                let path = resolve(*slot, pre, self.roots);
                let named = path.as_ref().and_then(|p| name(p, self.layout));
                rows.push(SlotRow {
                    tx,
                    block,
                    class: class.to_owned(),
                    contract: contract.to_owned(),
                    slot: *slot,
                    pre: word_before,
                    post: word_after,
                    path: path.map(|p| p.to_string()),
                    changed: named
                        .as_ref()
                        .map(|n| changed_members(n, word_before, word_after))
                        .unwrap_or_default(),
                    field: named.map(|n| n.label),
                });
            }
        }
        rows
    }
}

/// Arguments of the `collect` command.
#[derive(Debug, clap::Args)]
pub struct CollectArgs {
    /// The tracked contracts, the storage files and the node to read from.
    #[command(flatten)]
    pub chain: ChainArgs,
    /// Directory of recorded blocks to sample from.
    #[arg(long)]
    pub dir: PathBuf,
    /// First recorded block, inclusive; at most `--to`.
    #[arg(long)]
    pub from: u64,
    /// Last recorded block, inclusive; at least `--from`.
    #[arg(long)]
    pub to: u64,
    /// Transactions to take per event class, in chain order; at least 1.
    #[arg(long, default_value_t = 3, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub per_class: usize,
    /// Output file, one JSON row per line.
    #[arg(long)]
    pub out: PathBuf,
    /// Extra transactions to include whatever their class (rare events found elsewhere).
    #[arg(long = "tx")]
    pub txs: Vec<B256>,
}

/// A transaction chosen for attribution.
struct Sample {
    tx: B256,
    block: u64,
    class: String,
}

#[derive(Debug, Deserialize)]
struct RpcReceipt {
    #[serde(rename = "blockNumber")]
    block_number: U64,
    logs: Vec<RpcLog>,
}

#[derive(Debug, Deserialize)]
struct RpcLog {
    address: Address,
    topics: Vec<B256>,
    data: Bytes,
}

#[derive(Debug, Deserialize)]
struct Trace {
    #[serde(rename = "structLogs")]
    struct_logs: Vec<Step>,
}

/// The first `per_class` transactions of each event class in the recorded range.
async fn sample_recorded(args: &CollectArgs, emitters: &Emitters) -> eyre::Result<Vec<Sample>> {
    let mut source = FileSource::new(&args.dir);
    let mut taken: BTreeMap<String, usize> = BTreeMap::new();
    let mut samples = Vec::new();
    for number in args.from..=args.to {
        let block = match source.block(number).await {
            Ok(block) => block,
            Err(SourceError::NotYetAvailable(_)) => {
                bail!("block {number} is not recorded in {}", args.dir.display())
            }
            Err(e) => return Err(e).wrap_err_with(|| format!("block {number}")),
        };
        for tx in &block.txs {
            let class = class_of(tx, emitters);
            // A transaction with no tracked event tells the audit nothing about events.
            if class.is_empty() {
                continue;
            }
            let count = taken.entry(class.clone()).or_default();
            if *count < args.per_class {
                *count += 1;
                samples.push(Sample {
                    tx: tx.tx_hash,
                    block: number,
                    class,
                });
            }
        }
    }
    Ok(samples)
}

/// Traces requested from the node at once. Each response can run to hundreds of megabytes before it is reduced
/// to preimages, so this also bounds memory.
const CONCURRENT_TRACES: usize = 6;

/// Fetches one transaction's storage diff and the preimages from its trace. The preimages are `None` when the
/// node refuses the trace as too large.
async fn fetch(
    provider: &RootProvider,
    tx: B256,
) -> eyre::Result<(PrestateDiff, Option<(Preimages, u32)>)> {
    let diff: PrestateDiff = provider
        .raw_request(
            "debug_traceTransaction".into(),
            (
                tx,
                json!({ "tracer": "prestateTracer", "tracerConfig": { "diffMode": true } }),
            ),
        )
        .await
        .wrap_err_with(|| format!("storage diff of {tx}"))?;

    // Memory is left out: with it the node's response exceeds its size cap. `trace.rs` explains how the hash
    // inputs are recovered without it.
    let trace: Result<Trace, _> = provider
        .raw_request(
            "debug_traceTransaction".into(),
            (
                tx,
                json!({ "enableMemory": false, "disableStorage": true, "enableReturnData": false }),
            ),
        )
        .await;
    match trace {
        Ok(trace) => Ok((diff, Some(Preimages::from_steps(&trace.struct_logs)))),
        Err(e) if e.to_string().contains("Response is too big") => Ok((diff, None)),
        Err(e) => Err(e).wrap_err_with(|| format!("trace of {tx}")),
    }
}

/// One transaction's block number and logs, from its receipt.
pub(crate) async fn receipt_logs(
    provider: &RootProvider,
    tx: B256,
) -> eyre::Result<(u64, Vec<Log>)> {
    let receipt: Option<RpcReceipt> = provider
        .raw_request("eth_getTransactionReceipt".into(), (tx,))
        .await
        .wrap_err_with(|| format!("receipt of {tx}"))?;
    let Some(receipt) = receipt else {
        bail!("transaction {tx} has no receipt");
    };
    let logs = receipt
        .logs
        .into_iter()
        .map(|l| Log::new_unchecked(l.address, l.topics, l.data))
        .collect();
    Ok((receipt.block_number.to(), logs))
}

/// Runs the `collect` command.
pub async fn run(args: CollectArgs) -> eyre::Result<()> {
    if args.from > args.to {
        bail!("--from {} is after --to {}", args.from, args.to);
    }
    let (emitters, roots, layout) = args.chain.load()?;
    let provider = RootProvider::<alloy::network::Ethereum>::new_http(args.chain.rpc.clone());
    // Made before the reads of the recordings and the node, which take minutes: a path that cannot be made costs
    // nothing then.
    let file = std::fs::File::create(&args.out)
        .wrap_err_with(|| format!("creating {}", args.out.display()))?;
    let mut out = std::io::BufWriter::new(file);

    let mut samples = sample_recorded(&args, &emitters).await?;
    let classes = samples
        .iter()
        .map(|s| &s.class)
        .collect::<BTreeSet<_>>()
        .len();
    for &tx in &args.txs {
        let (block, logs) = receipt_logs(&provider, tx).await?;
        let class = class_of(
            &TxLogs {
                tx_index: 0,
                tx_hash: tx,
                from: Default::default(),
                first_log_index: 0,
                logs,
            },
            &emitters,
        );
        samples.push(Sample { tx, block, class });
    }
    eprintln!(
        "{} transactions: {classes} classes from recordings, {} given by hash",
        samples.len(),
        args.txs.len()
    );

    // Preimages learned from one transaction resolve slots of another (the same user and market recur), so all
    // traces are gathered first and attribution runs afterwards with everything known. That is also what lets
    // a transaction whose own trace the node refuses still be attributed.
    let mut preimages = Preimages::default();
    let mut diffs = Vec::with_capacity(samples.len());
    let (mut trace_too_big, mut discarded) = (0u32, 0u32);
    // A trace takes the node tens of seconds, nearly all of it waiting, so several are requested at once.
    // `buffered` keeps the results in sample order, which the zip with `samples` below relies on.
    let mut fetched = stream::iter(&samples)
        .map(|sample| fetch(&provider, sample.tx))
        .buffered(CONCURRENT_TRACES);
    while let Some(result) = fetched.next().await {
        let (diff, trace) = result?;
        diffs.push(diff);
        match trace {
            Some((found, bad)) => {
                preimages.merge(found);
                discarded += bad;
            }
            None => trace_too_big += 1,
        }
        if diffs.len().is_multiple_of(10) {
            eprintln!(
                "traced {}/{} ({} preimages)",
                diffs.len(),
                samples.len(),
                preimages.len()
            );
        }
    }

    let attributor = Attributor {
        roots: &roots,
        layout: &layout,
        emitters: &emitters,
    };
    let (mut rows, mut resolved, mut named) = (0u64, 0u64, 0u64);
    for (sample, diff) in samples.iter().zip(&diffs) {
        for row in attributor.attribute(sample.tx, sample.block, &sample.class, diff, &preimages) {
            rows += 1;
            resolved += u64::from(row.path.is_some());
            named += u64::from(row.field.is_some());
            serde_json::to_writer(&mut out, &row)?;
            out.write_all(b"\n")?;
        }
    }
    out.flush()?;
    println!(
        "transactions {} rows {rows} resolved {resolved} named {named} trace_too_big {trace_too_big} discarded_preimages {discarded}",
        samples.len()
    );
    Ok(())
}
