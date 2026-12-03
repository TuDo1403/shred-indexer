//! A toy reducer and a log directory for it: the state is the number of transactions applied, so the state
//! after block `b` of a log with an anchor at `a` is `b - a`.
#![allow(dead_code, missing_docs, unreachable_pub, clippy::unwrap_used)]

use std::{cell::Cell, path::Path};

use alloy::primitives::{Address, B256};
use rise_history::History;
use rise_log::{LoggedBlock, LoggedLog, LoggedTx, Meta, write_segment};
use rise_plugin::{Applied, Dapp};
use rise_source::TxLogs;

pub const LABEL: &str = "v1";
const TRACKED: Address = Address::repeat_byte(0xa1);

thread_local! {
    /// The crate version part of the toy's reducer string, which a "release" changes.
    pub static RELEASE: Cell<u32> = const { Cell::new(1) };
}

#[derive(Clone)]
pub struct Toy(u64);

impl Dapp for Toy {
    type State = u64;
    type Touched = ();

    fn reducer_version() -> String {
        format!("0.{}.0+toy", RELEASE.get())
    }
    fn new(state: u64) -> Self {
        Self(state)
    }
    fn state(&self) -> &u64 {
        &self.0
    }
    fn into_state(self) -> u64 {
        self.0
    }
    fn apply(&mut self, _: u64, _: u64, _: &TxLogs, _: Option<&str>) -> Applied {
        self.0 += 1;
        Applied::default()
    }
    fn begin_block(&mut self, _: u64, _: u64) {}
    fn stand_in(&self) -> Self {
        Self(0)
    }
    fn copy_for(&self, _: &Self) -> Self {
        self.clone()
    }
    fn report_touched(&mut self, _: bool) {}
    fn take_touched_into(&mut self, _: &mut ()) {}
}

pub fn meta() -> Meta {
    Meta {
        chain_id: 1,
        contracts: LABEL.into(),
        tracked: vec![TRACKED],
    }
}

fn block(number: u64) -> LoggedBlock {
    LoggedBlock {
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![LoggedTx {
            tx_index: 0,
            tx_hash: B256::ZERO,
            from: Address::ZERO,
            logs: vec![LoggedLog {
                log_index: 0,
                address: TRACKED,
                topics: vec![],
                data: Default::default(),
            }],
        }],
    }
}

/// Writes the anchor of block `block` (state 0) under the toy's current release.
pub fn anchor(dir: &Path, block: u64) {
    let path = dir.join(format!("anchors/{block}.snap"));
    let bytes = rise_store::encode(&Toy::reducer_version(), 1, block, B256::ZERO, 0, &0u64)
        .unwrap()
        .1;
    rise_store::write_atomic(&path, &bytes).unwrap();
}

/// Writes the anchor of block `block` as a build whose state means something else wrote it: the part of its
/// reducer string after the `+` differs, so this build's `read_compatible` refuses it.
pub fn anchor_of_another_reducer(dir: &Path, block: u64) {
    let path = dir.join(format!("anchors/{block}.snap"));
    let bytes = rise_store::encode("0.1.0+other", 1, block, B256::ZERO, 0, &0u64)
        .unwrap()
        .1;
    rise_store::write_atomic(&path, &bytes).unwrap();
}

/// Writes blocks `first ..= last` into the log directory `dir`, in segments of 100.
pub fn write_blocks(dir: &Path, first: u64, last: u64) {
    for from in (first..=last).step_by(100) {
        let blocks: Vec<_> = (from..=last.min(from + 99)).map(block).collect();
        write_segment(dir, &meta(), &blocks, 3).unwrap();
    }
}

/// A log directory holding blocks `anchor + 1 ..= last` in segments of 100, and the anchor at `anchor`.
pub fn log_dir(anchor_block: u64, last: u64) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    anchor(dir.path(), anchor_block);
    write_blocks(dir.path(), anchor_block + 1, last);
    dir
}

pub fn history(dir: &Path) -> History<Toy> {
    History::open(dir, &[LABEL]).unwrap()
}
