//! The gate's cases counted in instructions by Valgrind (`DESIGN.md`). Linux only: on other systems this
//! benchmark is an empty `main`, so that `cargo bench --workspace --no-run` still builds everywhere.
//!
//! One benchmark per case; the name of each is the case's name, and it is also the argument, so the case is
//! found by name and a reordered `CASES` cannot move a count to another case (`tests/cases.rs` keeps the
//! names here equal to the cases'). The setup is outside the measurement; the measurement is the case's `run`.
#![allow(missing_docs)]

#[cfg(target_os = "linux")]
use std::any::Any;

#[cfg(target_os = "linux")]
use gungraun::prelude::*;
#[cfg(target_os = "linux")]
use risex_gate::{CASES, Case};

#[cfg(target_os = "linux")]
fn setup(name: &'static str) -> (&'static Case, Box<dyn Any>) {
    let case = CASES
        .iter()
        .find(|case| case.name == name)
        .unwrap_or_else(|| panic!("the bench names a case that does not exist: {name}"));
    (case, (case.setup)())
}

// The input is returned, so that it is dropped after the measurement, not in it.
#[cfg(target_os = "linux")]
#[library_benchmark]
#[bench::reduce_all(args = ("reduce_all"), setup = setup)]
#[bench::reduce_reporting(args = ("reduce_reporting"), setup = setup)]
#[bench::reduce_oracle(args = ("reduce_oracle"), setup = setup)]
#[bench::parse_frames(args = ("parse_frames"), setup = setup)]
#[bench::orderer(args = ("orderer"), setup = setup)]
#[bench::decode_block(args = ("decode_block"), setup = setup)]
#[bench::monitor_replay(args = ("monitor_replay"), setup = setup)]
#[bench::flush_widest(args = ("flush_widest"), setup = setup)]
#[bench::sweep(args = ("sweep"), setup = setup)]
#[bench::state_clone(args = ("state_clone"), setup = setup)]
#[bench::feed_write(args = ("feed_write"), setup = setup)]
#[bench::feed_read(args = ("feed_read"), setup = setup)]
#[bench::funding_extract(args = ("funding_extract"), setup = setup)]
#[bench::stale_extract(args = ("stale_extract"), setup = setup)]
#[bench::drift_extract(args = ("drift_extract"), setup = setup)]
#[bench::delist_extract(args = ("delist_extract"), setup = setup)]
#[bench::limits_extract(args = ("limits_extract"), setup = setup)]
#[bench::host_shred(args = ("host_shred"), setup = setup)]
#[bench::rules_extract(args = ("rules_extract"), setup = setup)]
fn case((case, mut data): (&'static Case, Box<dyn Any>)) -> Box<dyn Any> {
    (case.run)(&mut *data);
    data
}

#[cfg(target_os = "linux")]
library_benchmark_group!(name = gate, benchmarks = case);

#[cfg(target_os = "linux")]
main!(library_benchmark_groups = gate);

#[cfg(not(target_os = "linux"))]
fn main() {}
