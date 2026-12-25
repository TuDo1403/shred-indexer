//! A log directory made by hand: two sealed segments and an open one, an anchor, and the index built over the
//! sealed ones. ALICE (user 9) deposits in transactions 0 and 2 of every block; BOB (user 10) in transaction 1
//! of every fifth.
#![allow(dead_code, missing_docs, unreachable_pub, clippy::unwrap_used)]

use std::{path::Path, sync::atomic::AtomicBool};

use alloy::{
    primitives::{Address, B256, Bytes, Log, LogData, U256},
    sol_types::SolEvent,
};
use rise_log::{LoggedBlock, Meta, OpenSegment, write_segment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::{DepositedCollateral, PlaceOrder};
use risex_api::{Limits, Source};
use risex_index::{INDEX_DIR, Index, build::index_pass};
use risex_state::state::{Contracts, State};

pub const CM: Address = Address::repeat_byte(3);
pub const TOKEN: Address = Address::repeat_byte(0x70);
pub const ALICE: Address = Address::repeat_byte(0xaa);
pub const BOB: Address = Address::repeat_byte(0xbb);
pub const CAROL: Address = Address::repeat_byte(0xc0);
pub const ALICE_ID: u32 = 9;
pub const BOB_ID: u32 = 10;
pub const ANCHOR: u64 = 100;
pub const S1: (u64, u64) = (101, 110);
pub const S2: (u64, u64) = (111, 120);
pub const OPEN: (u64, u64) = (121, 125);

/// Two hashes that share their first 8 bytes, and a third with that prefix that no transaction has.
pub const H1: B256 = hash_with(1);
pub const H2: B256 = hash_with(2);
pub const H3: B256 = hash_with(3);
/// An amount that is past 2^53.
pub const BIG: u128 = 1_000_000_000_000_000_000_000_000_000_001;

const fn hash_with(last: u8) -> B256 {
    let mut h = [0x11u8; 32];
    let mut i = 0;
    while i < 8 {
        h[i] = 0xab;
        i += 1;
    }
    h[31] = last;
    B256::new(h)
}

pub const CONTRACTS: Contracts = Contracts {
    perps_manager: Address::repeat_byte(1),
    orders_manager: Address::repeat_byte(2),
    collateral_manager: CM,
    collateral_limit_keeper: alloy::primitives::Address::repeat_byte(0x9a),
    fee_manager: Address::repeat_byte(4),
    funding: Address::repeat_byte(5),
    account_registry: Address::repeat_byte(6),
    oracle: Address::repeat_byte(7),
    stork: Address::repeat_byte(8),
    spot_manager: Address::repeat_byte(0x5a),
    token_manager: Address::repeat_byte(0x5b),
};

pub fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

pub fn start() -> State {
    let mut state = State::new(CONTRACTS);
    state.register(ALICE, ALICE_ID);
    state.register(BOB, BOB_ID);
    state.set_token_decimals(TOKEN, 6);
    state
}

/// What block `number` deposits for ALICE in transaction `tx`: unique to the pair.
pub const fn amount(number: u64, tx: u32) -> u64 {
    number * 1_000 + tx as u64 + 1
}

pub fn deposit(who: Address, amount: U256) -> Log {
    let data = DepositedCollateral {
        payer: who,
        receiver: who,
        token: TOKEN,
        amount,
    }
    .encode_log_data();
    Log { address: CM, data }
}

pub fn tx_hash(number: u64, tx: u32) -> B256 {
    let mut h = [0x11u8; 32];
    h[..8].copy_from_slice(&number.to_be_bytes());
    h[8..12].copy_from_slice(&tx.to_be_bytes());
    B256::new(h)
}

const fn one(tx: u32, hash: B256, logs: Vec<Log>) -> TxLogs {
    TxLogs {
        tx_index: tx,
        tx_hash: hash,
        from: ALICE,
        first_log_index: 0,
        logs,
    }
}

/// Block `number`. With `extras`, a few transactions the plain fixture does not have: an account nobody
/// registered, two hashes with one prefix, a log no ABI decodes, an amount past 2^53 and a `PlaceOrder`.
pub fn block(number: u64, extras: bool) -> Block {
    let mut txs = Vec::new();
    for tx in [0, 2] {
        txs.push(one(
            tx,
            tx_hash(number, tx),
            vec![deposit(ALICE, U256::from(amount(number, tx)))],
        ));
    }
    if number.is_multiple_of(5) {
        txs.push(one(
            1,
            tx_hash(number, 1),
            vec![deposit(BOB, U256::from(amount(number, 1)))],
        ));
    }
    if extras {
        let unknown = Log {
            address: CM,
            data: LogData::new_unchecked(vec![B256::repeat_byte(0x77)], Bytes::new()),
        };
        let place = Log {
            address: CM,
            data: PlaceOrder {
                marketId: 3,
                ..Default::default()
            }
            .encode_log_data(),
        };
        match number {
            103 | 123 => txs.push(one(
                4,
                tx_hash(number, 4),
                vec![deposit(CAROL, U256::from(5))],
            )),
            105 => txs.push(one(7, H1, vec![deposit(ALICE, U256::from(7))])),
            106 => txs.push(one(7, H2, vec![deposit(ALICE, U256::from(8))])),
            107 => txs.push(one(8, tx_hash(number, 8), vec![unknown])),
            109 => {
                txs.push(one(
                    9,
                    tx_hash(number, 9),
                    vec![deposit(ALICE, U256::from(BIG))],
                ));
                txs.push(one(11, tx_hash(number, 11), vec![place]));
            }
            _ => {}
        }
        txs.sort_by_key(|t| t.tx_index);
    }
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs,
    }
}

/// A log directory and what it was made with.
pub struct Fixture {
    pub dir: tempfile::TempDir,
    pub extras: bool,
}

pub fn logged(number: u64, extras: bool) -> LoggedBlock {
    LoggedBlock::from_block(&block(number, extras), &meta().tracked)
}

/// Seals blocks `first..=last` as one segment.
pub fn seal_blocks(dir: &Path, first: u64, last: u64, extras: bool) {
    let blocks: Vec<_> = (first..=last).map(|n| logged(n, extras)).collect();
    write_segment(dir, &meta(), &blocks, 3).unwrap();
}

/// Writes the anchor of block `ANCHOR`: `start()` as of its end.
pub fn anchor(dir: &Path) {
    let path = dir.join("start.snap");
    let b = block(ANCHOR, false);
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        ANCHOR,
        b.hash,
        b.timestamp,
        &start(),
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir, &path).unwrap();
}

pub fn build_index(dir: &Path) {
    let index = Index::open(&dir.join(INDEX_DIR)).unwrap();
    index_pass(&index, dir, &AtomicBool::new(false), &mut None, &mut |_| {}).unwrap();
}

impl Fixture {
    /// Sealed `S1` and `S2`, an open segment holding `OPEN`, the anchor, the index over the sealed ones.
    pub fn new(extras: bool) -> Self {
        let dir = tempfile::tempdir().unwrap();
        seal_blocks(dir.path(), S1.0, S1.1, extras);
        seal_blocks(dir.path(), S2.0, S2.1, extras);
        let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
        for n in OPEN.0..=OPEN.1 {
            open.append(&logged(n, extras)).unwrap();
        }
        drop(open);
        anchor(dir.path());
        build_index(dir.path());
        Self { dir, extras }
    }

    pub fn path(&self) -> &Path {
        self.dir.path()
    }

    pub fn source(&self) -> Source {
        self.source_with(Limits::default())
    }

    pub fn source_with(&self, limits: Limits) -> Source {
        Source::open(self.path(), limits).unwrap()
    }

    /// Appends block `number` to the open segment.
    pub fn append(&self, number: u64) {
        let mut open = OpenSegment::open(self.path(), &meta()).unwrap();
        open.append(&logged(number, self.extras)).unwrap();
    }

    /// Seals the open segment where it stands.
    pub fn seal_open(&self) {
        OpenSegment::open(self.path(), &meta())
            .unwrap()
            .seal(3)
            .unwrap();
    }
}

/// The `(block, tx_index)` of each item of a page.
pub fn ids(items: &[risex_api::TxOut]) -> Vec<(u64, u32)> {
    items.iter().map(|t| (t.block, t.tx_index)).collect()
}

/// ALICE's whole timeline of the plain fixture, newest first.
pub fn alice_all() -> Vec<(u64, u32)> {
    let mut all = Vec::new();
    for n in (S1.0..=OPEN.1).rev() {
        all.push((n, 2));
        all.push((n, 0));
    }
    all
}
