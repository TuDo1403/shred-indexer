//! A small state, a log directory, and blocks of deposits to fill them with.
#![allow(dead_code, missing_docs, unreachable_pub, clippy::unwrap_used)]

use std::path::Path;

use alloy::{
    primitives::{Address, B256, I256, Log, U256},
    sol_types::SolEvent,
};
use rise_log::{LoggedBlock, Meta, OpenSegment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_dapp::Risex;
use risex_state::state::{Contracts, State};

pub const TOKEN: Address = Address::repeat_byte(0x70);
pub const ALICE: Address = Address::repeat_byte(0xaa);
pub const CM: Address = Address::repeat_byte(3);
pub const USER: u32 = 9;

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

/// The state before block 100's successor: one registered account and one token, as of block 100.
pub fn start() -> State {
    let mut state = State::new(CONTRACTS);
    state.register(ALICE, USER);
    state.set_token_decimals(TOKEN, 6);
    state
}

/// What block `number` deposits in its transaction `tx_index`: a number no other transaction deposits.
pub const fn amount(number: u64, tx_index: u32) -> u64 {
    number * 1_000 + tx_index as u64 + 1
}

/// A deposit of `amount` by `receiver`, as the collateral manager logs it.
pub fn deposit(receiver: Address, amount: u64) -> Log {
    let data = DepositedCollateral {
        payer: receiver,
        receiver,
        token: TOKEN,
        amount: U256::from(amount),
    }
    .encode_log_data();
    Log { address: CM, data }
}

/// Block `number` with a deposit of ALICE in each of the transactions `indexes`.
pub fn block(number: u64, indexes: &[u32]) -> Block {
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: indexes
            .iter()
            .map(|&tx_index| TxLogs {
                tx_index,
                tx_hash: B256::repeat_byte(tx_index as u8 + 0x40),
                from: ALICE,
                first_log_index: 0,
                logs: vec![deposit(ALICE, amount(number, tx_index))],
            })
            .collect(),
    }
}

/// The transactions every block of the log fixture holds: not consecutive, so that an index can fall
/// between two stored transactions.
pub const INDEXES: [u32; 3] = [0, 2, 5];

/// A token amount as the state holds it: the token has 6 decimals, the state counts in 18.
pub fn wad(amount: u64) -> I256 {
    I256::try_from(u128::from(amount) * 1_000_000_000_000).unwrap()
}

/// What ALICE's balance is after the whole blocks `whole` of [`INDEXES`] deposits and, in one more block,
/// the transactions up to an index.
pub fn balance_after(whole: std::ops::Range<u64>, partial: Option<(u64, u32)>) -> I256 {
    let mut total: u64 = 0;
    for number in whole {
        total += INDEXES.iter().map(|&i| amount(number, i)).sum::<u64>();
    }
    if let Some((number, upto)) = partial {
        total += INDEXES
            .iter()
            .filter(|&&i| i <= upto)
            .map(|&i| amount(number, i))
            .sum::<u64>();
    }
    wad(total)
}

pub fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

/// Appends blocks `first..=last` to the log of `dir` and seals them as one segment.
pub fn log_blocks(dir: &Path, first: u64, last: u64) {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for number in first..=last {
        open.append(&LoggedBlock::from_block(
            &block(number, &INDEXES),
            &meta().tracked,
        ))
        .unwrap();
    }
    open.seal(3).unwrap();
}

/// Writes `state` as the snapshot of block `number` at `path`, with the hash and time `block` gives.
pub fn snapshot(path: &Path, number: u64, state: &State) {
    let b = block(number, &[]);
    rise_store::write(
        path,
        &risex_state::reducer_version(),
        4153,
        number,
        b.hash,
        b.timestamp,
        state,
    )
    .unwrap();
}

/// The snapshot at `path` as another reducer build would have written it: `reducer` in the header and the
/// checksum made over that header, as the store makes it.
pub fn rewritten_by(path: &Path, reducer: &str) {
    let config = bincode::config::standard();
    let bytes = std::fs::read(path).unwrap();
    let len = u32::from_le_bytes(bytes[..4].try_into().unwrap()) as usize;
    let (mut header, _): (rise_store::Header, usize) =
        bincode::serde::decode_from_slice(&bytes[4..4 + len], config).unwrap();
    let body = &bytes[4 + len..];
    header.reducer = reducer.to_owned();
    header.checksum = B256::ZERO;
    let mut hashed = bincode::serde::encode_to_vec(&header, config).unwrap();
    hashed.extend(body);
    header.checksum = alloy::primitives::keccak256(&hashed);
    let header = bincode::serde::encode_to_vec(&header, config).unwrap();
    std::fs::write(
        path,
        [&(header.len() as u32).to_le_bytes(), &header[..], body].concat(),
    )
    .unwrap();
}

/// Writes `blocks`, which must be consecutive, to the log of `dir` as one sealed segment.
pub fn log_these(dir: &Path, blocks: &[Block]) {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for block in blocks {
        open.append(&LoggedBlock::from_block(block, &meta().tracked))
            .unwrap();
    }
    open.seal(3).unwrap();
}

/// A log directory of `first..=last` that has the anchor of block `first - 1`: the state [`start`] as of it.
pub fn history(first: u64, last: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    log_blocks(dir.path(), first, last);
    let anchor = dir.path().join("start.snap");
    snapshot(&anchor, first - 1, &start());
    rise_history::add_anchor::<Risex>(dir.path(), &anchor).unwrap();
    dir
}
