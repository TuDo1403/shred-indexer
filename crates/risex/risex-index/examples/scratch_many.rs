//! Scratch (not committed): one build over N one-block segments.
use std::{
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256};
use rise_log::{LoggedBlock, Meta, write_segment};

fn main() {
    let n: u64 = std::env::args().nth(1).map_or(1000, |n| n.parse().unwrap());
    let dir = tempfile::tempdir().unwrap();
    let meta = Meta {
        chain_id: 1,
        contracts: "t".into(),
        tracked: vec![Address::ZERO],
    };
    for b in 0..n {
        let block = LoggedBlock {
            number: b + 1,
            hash: B256::ZERO,
            timestamp: 1,
            txs: vec![],
        };
        write_segment(dir.path(), &meta, &[block], 3).unwrap();
    }
    let t = Instant::now();
    let r = risex_index::build::build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false))
        .unwrap();
    println!(
        "build of {n} segments: {:?} blocks {}",
        t.elapsed(),
        r.blocks
    );
    let t = Instant::now();
    risex_index::build::build(dir.path(), true, Duration::ZERO, &AtomicBool::new(false)).unwrap();
    println!("idle pass over {n} segments: {:?}", t.elapsed());
}
