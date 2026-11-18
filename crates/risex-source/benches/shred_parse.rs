//! Time to turn one text frame of the shred stream into a `Shred`, four ways, over the 200 consecutive
//! mainnet frames of `frames/frames.jsonl` (recorded by the ignored test `record_frames`). Each figure is
//! the time for all 200 frames; divide by 200 for one.
#![allow(clippy::unwrap_used, missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risex_source::shred::{
    Shred,
    wire::{Frame, ShredNoState, ShredRaw},
};
use serde::Deserialize;
use serde_json::Value;

fn bench(c: &mut Criterion) {
    let text = include_str!("frames/frames.jsonl");
    let frames: Vec<&str> = text.lines().collect();
    assert_eq!(frames.len(), 200);

    c.bench_function("two_pass", |b| {
        b.iter(|| {
            for frame in &frames {
                let v: Value = serde_json::from_str(frame).unwrap();
                let result = v.pointer("/params/result").unwrap();
                black_box(Shred::deserialize(result).unwrap());
            }
        });
    });
    c.bench_function("one_pass", |b| {
        b.iter(|| {
            for frame in &frames {
                let frame: Frame<Shred> = serde_json::from_str(frame).unwrap();
                black_box(frame.params.result);
            }
        });
    });
    c.bench_function("one_pass_no_state", |b| {
        b.iter(|| {
            for frame in &frames {
                let frame: Frame<ShredNoState> = serde_json::from_str(frame).unwrap();
                black_box(frame.params.result);
            }
        });
    });
    c.bench_function("one_pass_raw", |b| {
        b.iter(|| {
            for frame in &frames {
                let frame: Frame<ShredRaw<'_>> = serde_json::from_str(frame).unwrap();
                let shred = frame.params.result;
                // The copy the stream makes of the state changes' text.
                let text: std::sync::Arc<str> = shred.state_changes.unwrap().get().into();
                black_box((shred.transactions, text));
            }
        });
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
