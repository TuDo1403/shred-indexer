//! Logs made by hand, sealed and indexed, and the store read back: what the builder's tests share.
#![allow(dead_code, missing_docs, unreachable_pub, clippy::expect_used)]

use std::{path::Path, sync::atomic::AtomicBool};

use alloy::{
    primitives::{Address, B256},
    sol_types::SolEvent,
};
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, write_segment};
use risex_abi::RisexEvents as E;
use risex_index::{
    INDEX_DIR, Index, IndexError, TABLES,
    build::{BuildReport, build_index_with},
};

pub const fn tracked() -> Address {
    Address::repeat_byte(0xee)
}

pub fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "test".into(),
        tracked: vec![tracked()],
    }
}

pub const fn addr(n: u8) -> Address {
    Address::repeat_byte(n)
}

pub fn log_of<T: SolEvent>(event: &T, log_index: u32) -> LoggedLog {
    let data = event.encode_log_data();
    LoggedLog {
        log_index,
        address: tracked(),
        topics: data.topics().to_vec(),
        data: data.data.clone(),
    }
}

pub fn registered(a: Address, user: u32) -> LoggedLog {
    log_of(
        &E::AccountRegistered {
            account: a,
            userId: user,
        },
        0,
    )
}

pub const fn tx(tx_index: u32, hash_byte: u8, logs: Vec<LoggedLog>) -> LoggedTx {
    LoggedTx {
        tx_index,
        tx_hash: B256::repeat_byte(hash_byte),
        from: addr(1),
        logs,
    }
}

pub const fn block(number: u64, txs: Vec<LoggedTx>) -> LoggedBlock {
    LoggedBlock {
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs,
    }
}

pub fn seal(dir: &Path, blocks: &[LoggedBlock]) {
    write_segment(dir, &meta(), blocks, 3).expect("segment");
}

/// One pass of the builder over the log in `dir`, in the store `dir/index`, which it opens and closes again.
pub fn build(dir: &Path, stop: &AtomicBool) -> Result<BuildReport, IndexError> {
    let index = Index::open(&dir.join(INDEX_DIR))?;
    build_index(&index, dir, stop)
}

/// One pass of the builder over `log`, in a store that is already open: no listing is kept, and no progress is told.
pub fn build_index(
    index: &Index,
    log: &Path,
    stop: &AtomicBool,
) -> Result<BuildReport, IndexError> {
    build_index_with(index, log, stop, &mut None, &mut |_| {})
}

pub fn open(dir: &Path) -> Index {
    Index::open_read_only(&dir.join("index")).expect("reader")
}

/// A table's name, a key and a value.
pub type Entry = (&'static str, Box<[u8]>, Box<[u8]>);

/// Every entry of every table, in key order, for comparing two stores.
pub fn dump(dir: &Path) -> Vec<Entry> {
    let index = open(dir);
    let mut out = Vec::new();
    for name in TABLES {
        index
            .visit(name, |k, v| out.push((name, k.into(), v.into())))
            .expect("visit");
    }
    out
}
