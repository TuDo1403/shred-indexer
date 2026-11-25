//! The sixteen cases of the speed gate (`DESIGN.md`).
//!
//! Each case is a whole pass over a committed input, on one thread. `setup` builds everything the pass
//! needs, including anything whose construction depends on a random hash seed; `run` is what the gate
//! counts, by instructions (`benches/instructions.rs`, Valgrind, Linux) and by allocations
//! (`src/bin/alloc-count.rs`, any system). The inputs are `fixtures/replay` and the frames of
//! `rise-source`'s parse benchmark.
#![allow(clippy::expect_used)]

mod count;

use std::{
    any::Any,
    hint::black_box,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData},
    sol_types::SolEvent,
};
use rise_feed::{Mirror, Step, Writer, frame::Frame as Framed};
use rise_order::Orderer;
use rise_plugin::{Keys, Plugin, TxView};
use rise_source::{
    Block, TxLogs,
    shred::{
        Shred,
        wire::{Frame, ShredNoState},
    },
};
use risex_abi::{
    RisexEvents::{SetMarketLock, SettleFundingRate, SnapshotPremiumIndex},
    ValueUpdate,
};
use risex_dapp::Risex;
use risex_delist::{Delist, DelistRecord};
use risex_drift::{Drift, DriftRecord};
use risex_funding::{Funding, FundingRecord};
use risex_risk::{Publisher, Shard, Update, record};
use risex_risk::{RING_ID, RiskItem, RiskWorker, mirror_worker};
use risex_stale::{Stale, StaleRecord};
use risex_state::{state::State, touched::Touched};
use risex_views::{At, sweep, unhealthy};

pub use count::{Counting, counts};

/// A gate case.
#[derive(Debug)]
pub struct Case {
    /// The name the gate's tables and trailers use.
    pub name: &'static str,
    /// Builds the input of one pass; not counted.
    pub setup: fn() -> Box<dyn Any>,
    /// One whole pass over the input `setup` built; counted.
    pub run: fn(&mut dyn Any),
}

/// The state before the first block of the fixture.
fn start_state() -> State {
    risex_testkit::replay_state()
}

/// The fixture's blocks. The first look-up of an event name builds the table of names, once per process: a
/// pass must not be the one to pay for it, in whichever case happens to run first.
fn blocks() -> Vec<Block> {
    black_box(risex_abi::event_name(&alloy::primitives::B256::ZERO));
    risex_testkit::replay_blocks(100)
}

/// One transaction as a replay applies it. Returns whether the reducer was clean.
fn apply(state: &mut State, logs: &[Log]) -> bool {
    let report = state.apply_tx(logs);
    state.opened_markets();
    state.take_inexact();
    report.is_clean()
}

/// Events of the price transactions of the oracle and of Stork.
const ORACLE_EVENTS: [&str; 4] = [
    "ValueUpdate",
    "FallbackPriceUpdated",
    "SetPrice",
    "OracleData",
];

fn is_oracle_only(logs: &[Log]) -> bool {
    !logs.is_empty()
        && logs.iter().all(|log| {
            log.topics()
                .first()
                .and_then(risex_abi::event_name)
                .is_some_and(|name| ORACLE_EVENTS.contains(&name))
        })
}

/// Cases 1 to 3: the reducer over the fixture's transactions.
#[derive(Debug)]
pub struct Reduce {
    /// The state the pass is applied to; after [`Reduce::run`], the state it ends in.
    pub state: State,
    blocks: Vec<Block>,
    /// `Some` when the pass reports what each transaction touched and drains it, as the monitor does.
    touched: Option<Touched>,
}

impl Reduce {
    /// Every transaction, reporting off.
    pub fn all() -> Self {
        Self {
            state: start_state(),
            blocks: blocks(),
            touched: None,
        }
    }

    /// Every transaction, reporting on.
    pub fn reporting() -> Self {
        let mut reduce = Self::all();
        reduce.state.report_touched(true);
        reduce.touched = Some(Touched::default());
        reduce
    }

    /// Only the transactions whose logs are all oracle or Stork price events, applied to the start state.
    pub fn oracle() -> Self {
        let mut reduce = Self::all();
        for block in &mut reduce.blocks {
            block.txs.retain(|tx| is_oracle_only(&tx.logs));
        }
        reduce
    }

    /// The transactions a pass applies.
    pub fn txs(&self) -> usize {
        self.blocks.iter().map(|block| block.txs.len()).sum()
    }

    /// One pass.
    pub fn run(&mut self) {
        for block in &self.blocks {
            self.state.begin_block(block.timestamp);
            for tx in &block.txs {
                black_box(apply(&mut self.state, &tx.logs));
                if let Some(touched) = &mut self.touched {
                    self.state.take_touched_into(touched);
                    black_box(&*touched);
                }
            }
        }
    }
}

/// The shred stream's 200 recorded frames.
const FRAMES: &str = include_str!("../../../rise/rise-source/benches/frames/frames.jsonl");

/// Case 5's input: each block's transactions as one shred each, and the block.
type Sealed = Vec<(Vec<Shred>, Block)>;

/// The fixture's blocks with their transactions renumbered from 0 (the log keeps only the transactions with
/// a tracked log, and the orderer wants every index of a block), and each block's shreds.
fn shreds() -> Sealed {
    risex_testkit::sealed_shreds(blocks())
}

/// Case 7: the fixture through the publisher and one shard, a flush after every transaction.
#[derive(Debug)]
pub struct MonitorReplay {
    /// The state the pass is applied to.
    pub state: State,
    /// The shard the publisher feeds; after [`MonitorReplay::run`], its units are those of the end state.
    pub shard: Shard,
    publisher: Publisher,
    blocks: Vec<Block>,
}

impl MonitorReplay {
    /// The start state, published whole to a shard with the wake filter on.
    pub fn new() -> Self {
        let mut state = start_state();
        state.report_touched(true);
        state.take_touched();
        let mut publisher = Publisher::new(1);
        let mut shard = Shard::with_wake(true);
        let mut changes = Vec::new();
        publisher.start(&state, &mut |_, update| shard.apply(update, &mut changes));
        Self {
            state,
            shard,
            publisher,
            blocks: blocks(),
        }
    }

    /// One pass.
    pub fn run(&mut self) {
        let mut changes = Vec::new();
        for block in &self.blocks {
            self.state.begin_block(block.timestamp);
            for (index, tx) in block.txs.iter().enumerate() {
                let clean = apply(&mut self.state, &tx.logs);
                let at = At {
                    block: block.number,
                    tx: u32::try_from(index).expect("a block has fewer than 2^32 transactions"),
                };
                self.publisher.note_tx(&mut self.state, !clean, at);
                let shard = &mut self.shard;
                self.publisher.flush(&self.state, &mut |_, update| {
                    shard.apply(update, &mut changes)
                });
                changes.clear();
            }
            self.publisher.sealed(block.number);
        }
    }
}

impl Default for MonitorReplay {
    fn default() -> Self {
        Self::new()
    }
}

/// Cases 11 and 12: [`MonitorReplay`] with every emission of the publisher also written to a feed ring, as the
/// monitor writes it. The ring is a file under the temporary directory named for this process, removed when
/// the case is dropped; it holds the whole pass, so it is sparse and large.
#[derive(Debug)]
pub struct FeedReplay {
    state: State,
    /// The shard the publisher feeds; after [`FeedReplay::run`], its units are those of the end state.
    pub shard: Shard,
    publisher: Publisher,
    blocks: Vec<Block>,
    writer: Writer,
    path: PathBuf,
}

/// The ring's size: more than the opening set and the pass write.
const FEED_BYTES: u64 = 256 << 20;

/// One emission into the ring, and the update back for the shard: a commit with the position and the clock, as
/// `rise-feed`'s writer writes it for the host.
fn feed(writer: &mut Writer, update: Update, at: At) -> Update {
    match RiskItem::of(update) {
        Ok(item) => {
            writer.push_record(&item);
            item.into_update()
        }
        Err(Update::Commit) => {
            let wall_ns = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos() as u64);
            writer.push_commit(at, wall_ns);
            Update::Commit
        }
        Err(marker) => {
            match marker {
                Update::Suspect(at) => writer.push(&Framed::<RiskItem>::Suspect(at)),
                Update::Settled => writer.push(&Framed::<RiskItem>::Settled),
                _ => writer.push(&Framed::<RiskItem>::Reset),
            };
            marker
        }
    }
}

impl FeedReplay {
    /// The start state published whole to a shard and to the ring.
    pub fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "risex-gate-feed-{}-{:?}.ring",
            std::process::id(),
            std::thread::current().id()
        ));
        let mut writer = Writer::create(&path, FEED_BYTES, RING_ID)
            .expect("the temporary directory is writable");
        let mut state = start_state();
        state.report_touched(true);
        state.take_touched();
        let mut publisher = Publisher::new(1);
        let mut shard = Shard::with_wake(true);
        let mut changes = Vec::new();
        let start = At { block: 0, tx: 0 };
        publisher.start(&state, &mut |_, update| {
            shard.apply(feed(&mut writer, update, start), &mut changes);
        });
        Self {
            state,
            shard,
            publisher,
            blocks: blocks(),
            writer,
            path,
        }
    }

    /// One pass: [`MonitorReplay::run`], each emission written to the ring before the shard gets it.
    pub fn run(&mut self) {
        let mut changes = Vec::new();
        for block in &self.blocks {
            self.state.begin_block(block.timestamp);
            for (index, tx) in block.txs.iter().enumerate() {
                // As the monitor does before a transaction: the ring's index gets one entry a block.
                self.writer.block_starts(block.number, None);
                let clean = apply(&mut self.state, &tx.logs);
                let at = At {
                    block: block.number,
                    tx: u32::try_from(index).expect("a block has fewer than 2^32 transactions"),
                };
                self.publisher.note_tx(&mut self.state, !clean, at);
                let (shard, writer) = (&mut self.shard, &mut self.writer);
                self.publisher.flush(&self.state, &mut |_, update| {
                    shard.apply(feed(writer, update, at), &mut changes)
                });
                changes.clear();
            }
            self.publisher.sealed(block.number);
        }
    }

    /// A mirror attached to the ring, at its first frame.
    pub fn mirror(&self) -> Mirror<RiskWorker> {
        Mirror::open(&self.path, RING_ID, mirror_worker(true))
            .expect("the ring holds the opening set and the pass")
    }

    /// The ring's file.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Default for FeedReplay {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for FeedReplay {
    fn drop(&mut self) {
        // The file is the case's own: nothing is left in the temporary directory.
        drop(std::fs::remove_file(&self.path));
    }
}

/// Case 12: a ring [`FeedReplay`] filled in `setup`, and a mirror that steps to its end.
#[derive(Debug)]
struct FeedRead {
    mirror: Mirror<RiskWorker>,
    /// Keeps the ring's file until the case is dropped.
    _ring: FeedReplay,
}

fn feed_read() -> FeedRead {
    let mut ring = FeedReplay::new();
    ring.run();
    FeedRead {
        mirror: ring.mirror(),
        _ring: ring,
    }
}

/// Case 8: the widest account's record into a shard that holds the start state.
#[derive(Debug)]
struct Flush {
    state: State,
    shard: Shard,
    user: u32,
}

fn flush_widest() -> Flush {
    let state = start_state();
    let user = sweep(&state)
        .iter()
        .max_by_key(|view| view.markets.len())
        .map(|view| view.user)
        .expect("the fixture's start state has accounts");
    let mut shard = Shard::with_wake(true);
    let mut changes = Vec::new();
    Publisher::new(1).start(&state, &mut |_, update| shard.apply(update, &mut changes));
    Flush { state, shard, user }
}

/// Case 13: the funding plugin noting a snapshot and a settlement of every market and extracting them, again and again over one
/// state. `setup` runs one round, which grows the plugin's and the output's buffers: what the gate counts is a
/// plugin in steady state, which allocates nothing.
#[derive(Debug)]
pub struct FundingExtract {
    state: State,
    funding: Funding,
    /// One transaction that logged a snapshot and a settlement of every market of the state.
    tx: TxLogs,
    touched: Touched,
    records: Vec<FundingRecord>,
}

/// Rounds in one pass of an extract case.
const FUNDING_ROUNDS: usize = 1_000;

impl FundingExtract {
    /// The start state's plugin, started as a run starts it, with a settlement of each market to note.
    pub fn new() -> Self {
        let state = start_state();
        let mut funding = Funding::new();
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut funding, &state, &Keys::all(), &mut records);
        let contract: Address = state.contracts().funding;
        // A premium snapshot of each market, which touches nothing (the common case: one every few seconds for each),
        // and a settlement, which is noted.
        let log_of = |signature: B256, market: u16| {
            let mut word = [0u8; 32];
            word[30..].copy_from_slice(&market.to_be_bytes());
            Log {
                address: contract,
                data: LogData::new_unchecked(vec![signature, B256::from(word)], Bytes::new()),
            }
        };
        let logs = state
            .markets()
            .flat_map(|(market, _)| {
                [
                    log_of(SnapshotPremiumIndex::SIGNATURE_HASH, market),
                    log_of(SettleFundingRate::SIGNATURE_HASH, market),
                ]
            })
            .collect();
        let mut case = Self {
            state,
            funding,
            tx: TxLogs {
                tx_index: 0,
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                first_log_index: 0,
                logs,
            },
            touched: Touched::default(),
            records,
        };
        case.round();
        case
    }

    /// One transaction noted and extracted: how many records came out.
    pub fn round(&mut self) -> usize {
        let view = TxView::<Risex> {
            at: At::default(),
            logs: &self.tx,
            touched: &self.touched,
            failed: false,
        };
        Plugin::<Risex>::note(&mut self.funding, &view);
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.funding, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for FundingExtract {
    fn default() -> Self {
        Self::new()
    }
}

/// Case 14: the staleness plugin noting a `ValueUpdate` of every feed a market reads and extracting them, again and
/// again over one state; `setup` runs one round, as for [`FundingExtract`], so that a pass is a plugin in steady state.
#[derive(Debug)]
pub struct StaleExtract {
    state: State,
    stale: Stale,
    /// One transaction that logged a `ValueUpdate` of every feed a market of the state reads.
    tx: TxLogs,
    touched: Touched,
    records: Vec<StaleRecord>,
}

impl StaleExtract {
    /// The start state's plugin, started as a run starts it, with an update of each feed to note.
    pub fn new() -> Self {
        let state = start_state();
        let mut stale = Stale::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut stale, &state, &Keys::all(), &mut records);
        let logs = records
            .iter()
            .filter_map(|record| match record {
                StaleRecord::Feed { id, .. } => Some(Log {
                    address: state.contracts().stork,
                    data: LogData::new_unchecked(
                        vec![ValueUpdate::SIGNATURE_HASH, *id],
                        Bytes::new(),
                    ),
                }),
                StaleRecord::Now(_) | StaleRecord::Unwatched(_) => None,
            })
            .collect();
        let mut case = Self {
            state,
            stale,
            tx: TxLogs {
                tx_index: 0,
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                first_log_index: 0,
                logs,
            },
            touched: Touched::default(),
            records,
        };
        case.round();
        case
    }

    /// One transaction noted and extracted: how many records came out.
    pub fn round(&mut self) -> usize {
        let view = TxView::<Risex> {
            at: At::default(),
            logs: &self.tx,
            touched: &self.touched,
            failed: false,
        };
        Plugin::<Risex>::note(&mut self.stale, &view);
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.stale, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for StaleExtract {
    fn default() -> Self {
        Self::new()
    }
}

/// Case 15: the drift plugin at a block's time, extracting every market's prices, again and again over one state.
/// `setup` runs one round, as for [`FundingExtract`].
#[derive(Debug)]
pub struct DriftExtract {
    state: State,
    drift: Drift,
    records: Vec<DriftRecord>,
}

impl DriftExtract {
    /// The start state's plugin, with the buffers grown by one round.
    pub fn new() -> Self {
        let mut case = Self {
            state: start_state(),
            drift: Drift::from_options(None).expect("the default options are valid"),
            records: Vec::new(),
        };
        case.round();
        case
    }

    /// One block's time and extract: how many records came out.
    pub fn round(&mut self) -> usize {
        Plugin::<Risex>::time(&mut self.drift, 1, self.state.now());
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.drift, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for DriftExtract {
    fn default() -> Self {
        Self::new()
    }
}

/// Case 16: the delist plugin noting a transaction with no delisting in it and extracting, again and again over one
/// state. The transaction holds, for every market, the manager's logs of other events and a lock from another
/// contract: what the plugin skips, which is nearly every log it is given. `setup` runs one round, as for
/// [`FundingExtract`]; a transaction with no lock and no settlement of the manager allocates nothing.
#[derive(Debug)]
pub struct DelistExtract {
    state: State,
    delist: Delist,
    tx: TxLogs,
    touched: Touched,
    records: Vec<DelistRecord>,
}

impl DelistExtract {
    /// The start state's plugin, started as a run starts it.
    pub fn new() -> Self {
        let state = start_state();
        let mut delist = Delist::from_options(None).expect("the default option is valid");
        let mut records = Vec::new();
        Plugin::<Risex>::full(&mut delist, &state, &Keys::all(), &mut records);
        let contracts = state.contracts();
        let log_of = |address: Address, signature: B256, market: u16| {
            let mut word = [0u8; 32];
            word[30..].copy_from_slice(&market.to_be_bytes());
            Log {
                address,
                data: LogData::new_unchecked(vec![signature, B256::from(word)], Bytes::new()),
            }
        };
        let logs = state
            .markets()
            .flat_map(|(market, _)| {
                [
                    log_of(
                        contracts.perps_manager,
                        SettleFundingRate::SIGNATURE_HASH,
                        market,
                    ),
                    log_of(contracts.funding, SetMarketLock::SIGNATURE_HASH, market),
                ]
            })
            .collect();
        let mut case = Self {
            state,
            delist,
            tx: TxLogs {
                tx_index: 0,
                tx_hash: B256::ZERO,
                from: Address::ZERO,
                first_log_index: 0,
                logs,
            },
            touched: Touched::default(),
            records,
        };
        case.round();
        case
    }

    /// One transaction noted and extracted: how many records came out.
    pub fn round(&mut self) -> usize {
        let view = TxView::<Risex> {
            at: At::default(),
            logs: &self.tx,
            touched: &self.touched,
            failed: false,
        };
        Plugin::<Risex>::note(&mut self.delist, &view);
        self.records.clear();
        Plugin::<Risex>::extract(&mut self.delist, &self.state, &mut self.records);
        black_box(&self.records);
        self.records.len()
    }

    /// How many logs the transaction holds.
    pub const fn logs(&self) -> usize {
        self.tx.logs.len()
    }

    /// One pass.
    pub fn run(&mut self) {
        for _ in 0..FUNDING_ROUNDS {
            self.round();
        }
    }
}

impl Default for DelistExtract {
    fn default() -> Self {
        Self::new()
    }
}

fn downcast<T: 'static>(data: &mut dyn Any) -> &mut T {
    data.downcast_mut().expect("a case is run on its own setup")
}

/// The gate's sixteen cases, in the order of the gate's tables.
pub const CASES: &[Case] = &[
    Case {
        name: "reduce_all",
        setup: || Box::new(Reduce::all()),
        run: |data| downcast::<Reduce>(data).run(),
    },
    Case {
        name: "reduce_reporting",
        setup: || Box::new(Reduce::reporting()),
        run: |data| downcast::<Reduce>(data).run(),
    },
    Case {
        name: "reduce_oracle",
        setup: || Box::new(Reduce::oracle()),
        run: |data| downcast::<Reduce>(data).run(),
    },
    Case {
        name: "parse_frames",
        setup: || Box::new(FRAMES.lines().collect::<Vec<&str>>()),
        run: |data| {
            for frame in downcast::<Vec<&str>>(data).iter() {
                let frame: Frame<ShredNoState> =
                    serde_json::from_str(frame).expect("the recorded frames parse");
                black_box(frame.params.result);
            }
        },
    },
    Case {
        name: "orderer",
        // `run` consumes the shreds, so it holds them until then.
        setup: || Box::new(Some(shreds())),
        run: |data| {
            let blocks = downcast::<Option<Sealed>>(data)
                .take()
                .expect("a pass runs once");
            let mut orderer = Orderer::new(risex_testkit::FIRST);
            let mut out = Vec::new();
            for (shreds, block) in blocks {
                for shred in shreds {
                    orderer.on_shred(shred, None, &mut out);
                }
                orderer
                    .on_sealed(block, &mut out)
                    .expect("the fixture's blocks seal in order");
                black_box(&out);
                out.clear();
            }
        },
    },
    Case {
        name: "decode_block",
        setup: || {
            let logs: Vec<Log> = blocks()
                .into_iter()
                .max_by_key(|block| block.txs.iter().map(|tx| tx.logs.len()).sum::<usize>())
                .expect("the fixture has blocks")
                .txs
                .into_iter()
                .flat_map(|tx| tx.logs)
                .collect();
            Box::new(logs)
        },
        run: |data| {
            for log in downcast::<Vec<Log>>(data).iter() {
                black_box(risex_abi::decode(black_box(log)).ok());
            }
        },
    },
    Case {
        name: "monitor_replay",
        setup: || Box::new(MonitorReplay::new()),
        run: |data| downcast::<MonitorReplay>(data).run(),
    },
    Case {
        name: "flush_widest",
        setup: || Box::new(flush_widest()),
        run: |data| {
            let flush = downcast::<Flush>(data);
            let mut changes = Vec::new();
            flush.shard.apply(
                Update::Record(record(&flush.state, flush.user)),
                &mut changes,
            );
            flush.shard.apply(Update::Commit, &mut changes);
            black_box(&changes);
        },
    },
    Case {
        name: "sweep",
        setup: || Box::new(start_state()),
        run: |data| {
            black_box(unhealthy(&sweep(black_box(downcast::<State>(data)))));
        },
    },
    Case {
        name: "state_clone",
        setup: || Box::new(start_state()),
        run: |data| {
            black_box(downcast::<State>(data).clone());
        },
    },
    Case {
        name: "feed_write",
        setup: || Box::new(FeedReplay::new()),
        run: |data| downcast::<FeedReplay>(data).run(),
    },
    Case {
        name: "feed_read",
        setup: || Box::new(feed_read()),
        run: |data| {
            let read = downcast::<FeedRead>(data);
            while !matches!(read.mirror.step().expect("the ring is whole"), Step::Idle) {}
            black_box(read.mirror.worker().shard().units().len());
        },
    },
    Case {
        name: "funding_extract",
        setup: || Box::new(FundingExtract::new()),
        run: |data| downcast::<FundingExtract>(data).run(),
    },
    Case {
        name: "stale_extract",
        setup: || Box::new(StaleExtract::new()),
        run: |data| downcast::<StaleExtract>(data).run(),
    },
    Case {
        name: "drift_extract",
        setup: || Box::new(DriftExtract::new()),
        run: |data| downcast::<DriftExtract>(data).run(),
    },
    Case {
        name: "delist_extract",
        setup: || Box::new(DelistExtract::new()),
        run: |data| downcast::<DelistExtract>(data).run(),
    },
];
