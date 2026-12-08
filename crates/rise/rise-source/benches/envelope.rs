//! Time and allocations to turn one recorded block (`fixtures/26708390.json`: 39 transactions, 294 logs) into
//! a `Block`, through `parse_envelope`.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    hint::black_box,
    sync::atomic::{AtomicU64, Ordering},
};

use criterion::{Criterion, criterion_group, criterion_main};

/// Counts every allocation, so the bench can print how many one parse makes.
struct Counting(AtomicU64);

// SAFETY: forwards to the system allocator and only counts.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        self.0.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
}

#[global_allocator]
static ALLOC: Counting = Counting(AtomicU64::new(0));

fn bench(c: &mut Criterion) {
    let json = std::fs::read(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/26708390.json"
    ))
    .unwrap();
    let before = ALLOC.0.load(Ordering::Relaxed);
    black_box(rise_source::parse_envelope(26_708_390, &json).unwrap());
    eprintln!(
        "parse_envelope: {} allocations",
        ALLOC.0.load(Ordering::Relaxed) - before
    );
    c.bench_function("parse_envelope", |b| {
        b.iter(|| black_box(rise_source::parse_envelope(26_708_390, black_box(&json)).unwrap()));
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
