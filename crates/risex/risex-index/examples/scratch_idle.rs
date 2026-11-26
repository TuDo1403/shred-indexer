//! Scratch (not committed): the builder's passes over one open handle, as the serve companion runs them.
use std::{
    path::Path,
    sync::atomic::AtomicBool,
    time::{Duration, Instant},
};

use risex_index::{INDEX_DIR, Index, build::build_index_with};

fn main() {
    let log = std::env::args().nth(1).expect("log dir");
    let passes: usize = std::env::args().nth(2).map_or(4, |n| n.parse().unwrap());
    let index = Index::open(&Path::new(&log).join(INDEX_DIR)).unwrap();
    let stop = AtomicBool::new(false);
    for n in 0..passes {
        let t = Instant::now();
        let r = build_index_with(
            &index,
            Path::new(&log),
            true,
            Duration::ZERO,
            &stop,
            &mut |_| {},
        )
        .unwrap();
        println!(
            "pass {n}: {:?} blocks {} seeded {} inexact_blocks {} remaining {}",
            t.elapsed(),
            r.blocks,
            r.seeded,
            r.inexact_blocks,
            r.remaining_blocks
        );
    }
}
