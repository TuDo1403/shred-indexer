//! The ten cases of the speed gate (`DESIGN.md`).
//!
//! Each case is a whole pass over a committed input, on one thread. `setup` builds everything the pass
//! needs, including anything whose construction depends on a random hash seed; `run` is what the gate
//! counts, by instructions (`benches/instructions.rs`, Valgrind, Linux) and by allocations
//! (`src/bin/alloc-count.rs`, any system). The inputs are `fixtures/replay` and the frames of
//! `risex-source`'s parse benchmark.
#![allow(clippy::expect_used)]

mod count;

use std::{any::Any, fmt, hint::black_box, path::Path};

use alloy::primitives::Log;
use risex_order::Orderer;
use risex_source::{
    Block,
    shred::{self, Receipt, Shred, ShredTx, Tx},
};
use risex_state::{state::State, touched::Touched};
use risex_views::{At, Publisher, Shard, Update, record, sweep, unhealthy};
use serde::{
    Deserialize, Deserializer,
    de::{IgnoredAny, Visitor},
};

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

/// The first and last block of `fixtures/replay`.
const FIRST: u64 = 26_946_853;
const LAST: u64 = 26_946_952;

fn replay_dir() -> &'static Path {
    Path::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/replay"
    ))
}

/// The state before the first block of the fixture.
fn start_state() -> State {
    risex_store::read(&replay_dir().join("anchors/26946852.snap"))
        .expect("fixtures/replay holds its anchor")
        .1
}

/// The fixture's blocks. The first look-up of an event name builds the table of names, once per process: a
/// pass must not be the one to pay for it, in whichever case happens to run first.
fn blocks() -> Vec<Block> {
    black_box(risex_abi::event_name(&alloy::primitives::B256::ZERO));
    risex_log::Reader::open(replay_dir())
        .expect("fixtures/replay is a log")
        .blocks(FIRST, LAST)
        .map(|block| block.expect("the fixture's blocks read").to_block())
        .collect()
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

/// `Frame` of a shred frame, over the shred type `S`.
#[derive(Deserialize)]
struct Frame<S> {
    #[allow(dead_code)]
    error: Option<IgnoredAny>,
    params: Option<Params<S>>,
}

#[derive(Deserialize)]
struct Params<S> {
    result: S,
}

/// `wire::quantity` of `risex-source`, which is private: a JSON number or a `0x` hex string, read without
/// building a `Value`. Its error text is shorter; nothing reads it.
struct Quantity;

impl Visitor<'_> for Quantity {
    type Value = Option<u64>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a quantity")
    }

    fn visit_u64<E>(self, n: u64) -> Result<Self::Value, E> {
        Ok(Some(n))
    }

    fn visit_str<E>(self, s: &str) -> Result<Self::Value, E> {
        Ok(s.strip_prefix("0x")
            .and_then(|hex| u64::from_str_radix(hex, 16).ok()))
    }
}

fn quantity<'de, D: Deserializer<'de>, T: TryFrom<u64>>(d: D) -> Result<T, D::Error> {
    d.deserialize_any(Quantity)?
        .and_then(|n| T::try_from(n).ok())
        .ok_or_else(|| serde::de::Error::custom("not a quantity"))
}

/// A shred whose state changes are skipped, not built: what the stream reads when it is told to skip them.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ShredNoState {
    #[serde(deserialize_with = "quantity")]
    block_number: u64,
    #[serde(deserialize_with = "quantity")]
    block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    shred_idx: u32,
    #[serde(default)]
    transactions: Vec<ShredTx>,
    #[serde(default)]
    state_changes: IgnoredAny,
}

/// The shred stream's 200 recorded frames.
const FRAMES: &str = include_str!("../../risex-source/benches/frames/frames.jsonl");

/// Case 5's input: each block's transactions as one shred each, and the block.
type Sealed = Vec<(Vec<Shred>, Block)>;

/// The fixture's blocks with their transactions renumbered from 0 (the log keeps only the transactions with
/// a tracked log, and the orderer wants every index of a block), and each block's shreds.
fn shreds() -> Sealed {
    blocks()
        .into_iter()
        .map(|mut block| {
            for (tx, index) in block.txs.iter_mut().zip(0..) {
                tx.tx_index = index;
            }
            let shreds = block
                .txs
                .iter()
                .map(|tx| Shred {
                    block_number: block.number,
                    block_timestamp: block.timestamp,
                    shred_idx: tx.tx_index,
                    transactions: vec![ShredTx {
                        transaction: Tx {
                            from: Some(tx.from),
                            to: None,
                            input: Default::default(),
                            hash: tx.tx_hash,
                        },
                        receipt: Receipt {
                            status: Some(1),
                            logs: tx
                                .logs
                                .iter()
                                .map(|log| shred::Log {
                                    address: log.address,
                                    topics: log.topics().to_vec(),
                                    data: log.data.data.clone(),
                                })
                                .collect(),
                        },
                    }],
                    state_changes: Default::default(),
                })
                .collect();
            (shreds, block)
        })
        .collect()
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

fn downcast<T: 'static>(data: &mut dyn Any) -> &mut T {
    data.downcast_mut().expect("a case is run on its own setup")
}

/// The gate's ten cases, in the order of the gate's tables.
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
                black_box(frame.params.map(|params| params.result));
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
            let mut orderer = Orderer::new(FIRST);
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
];
