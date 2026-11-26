//! The gate's cases counted in instructions by Valgrind (`DESIGN.md`). Linux only: on other systems this
//! benchmark is an empty `main`, so that `cargo bench --workspace --no-run` still builds everywhere.
//!
//! One benchmark per case, in the order of `risex_gate::CASES`; the name of each is the case's name. The
//! setup is outside the measurement; the measurement is the case's `run`.
#![allow(missing_docs)]

#[cfg(target_os = "linux")]
use std::any::Any;

#[cfg(target_os = "linux")]
use gungraun::prelude::*;
#[cfg(target_os = "linux")]
use risex_gate::CASES;

#[cfg(target_os = "linux")]
fn setup(case: usize) -> (usize, Box<dyn Any>) {
    (case, (CASES[case].setup)())
}

// The input is returned, so that it is dropped after the measurement, not in it.
#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::reduce_all(args = (0), setup = setup)]
#[bench::reduce_reporting(args = (1), setup = setup)]
#[bench::reduce_oracle(args = (2), setup = setup)]
#[bench::parse_frames(args = (3), setup = setup)]
#[bench::orderer(args = (4), setup = setup)]
#[bench::decode_block(args = (5), setup = setup)]
#[bench::monitor_replay(args = (6), setup = setup)]
#[bench::flush_widest(args = (7), setup = setup)]
#[bench::sweep(args = (8), setup = setup)]
#[bench::state_clone(args = (9), setup = setup)]
#[bench::feed_write(args = (10), setup = setup)]
#[bench::feed_read(args = (11), setup = setup)]
#[bench::funding_extract(args = (12), setup = setup)]
#[bench::stale_extract(args = (13), setup = setup)]
#[bench::drift_extract(args = (14), setup = setup)]
#[bench::delist_extract(args = (15), setup = setup)]
#[bench::limits_extract(args = (16), setup = setup)]
#[bench::host_shred(args = (17), setup = setup)]
fn case((index, mut data): (usize, Box<dyn Any>)) -> Box<dyn Any> {
    (CASES[index].run)(&mut *data);
    data
}

#[cfg(target_os = "linux")]
library_benchmark_group!(name = gate, benchmarks = case);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = gate);

#[cfg(not(target_os = "linux"))]
fn main() {}
