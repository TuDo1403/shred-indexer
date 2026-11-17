//! Runs each gate case once and prints its allocations: one JSON line `{"name", "allocs", "bytes"}` per case.
//! The counts are those of `run` alone, after `setup`.

use risex_gate::{CASES, Counting, counts};

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn main() {
    for case in CASES {
        let mut data = (case.setup)();
        let (allocs, bytes) = counts();
        (case.run)(&mut *data);
        let (after_allocs, after_bytes) = counts();
        println!(
            "{{\"name\":\"{}\",\"allocs\":{},\"bytes\":{}}}",
            case.name,
            after_allocs - allocs,
            after_bytes - bytes
        );
    }
}
