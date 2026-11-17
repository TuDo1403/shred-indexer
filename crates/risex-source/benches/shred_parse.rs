//! Time to turn one text frame of the shred stream into a `Shred`, four ways, over the 200 consecutive
//! mainnet frames of `frames/frames.jsonl` (recorded by the ignored test `record_frames`). Each figure is
//! the time for all 200 frames; divide by 200 for one.
#![allow(clippy::unwrap_used, missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use risex_source::shred::{Shred, ShredTx};
use serde::{Deserialize, Deserializer, de::IgnoredAny};
use serde_json::Value;

#[derive(Deserialize)]
struct Frame<S> {
    #[allow(dead_code)]
    error: Option<IgnoredAny>,
    params: Option<Params<S>>,
}

#[derive(Deserialize)]
struct Params<S> {
    result: S,
}

/// `wire::quantity`, which is private: a JSON number or a `0x` hex string.
fn quantity<'de, D: Deserializer<'de>, T: TryFrom<u64>>(d: D) -> Result<T, D::Error> {
    let n = match Value::deserialize(d)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s
            .strip_prefix("0x")
            .and_then(|hex| u64::from_str_radix(hex, 16).ok()),
        _ => None,
    };
    n.and_then(|n| T::try_from(n).ok())
        .ok_or_else(|| serde::de::Error::custom("not a quantity"))
}

/// A `Shred` whose state changes are skipped, not built.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ShredNoState {
    #[serde(deserialize_with = "quantity")]
    block_number: u64,
    #[serde(deserialize_with = "quantity")]
    block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    shred_idx: u32,
    #[serde(default)]
    transactions: Vec<ShredTx>,
    #[serde(default)]
    state_changes: IgnoredAny,
}

/// A `Shred` whose state changes are kept as text: what `StateChanges::Raw` does.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(dead_code)]
struct ShredRaw<'a> {
    #[serde(deserialize_with = "quantity")]
    block_number: u64,
    #[serde(deserialize_with = "quantity")]
    block_timestamp: u64,
    #[serde(deserialize_with = "quantity")]
    shred_idx: u32,
    #[serde(default)]
    transactions: Vec<ShredTx>,
    #[serde(default, borrow)]
    state_changes: Option<&'a serde_json::value::RawValue>,
}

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
                black_box(frame.params.unwrap().result);
            }
        });
    });
    c.bench_function("one_pass_no_state", |b| {
        b.iter(|| {
            for frame in &frames {
                let frame: Frame<ShredNoState> = serde_json::from_str(frame).unwrap();
                black_box(frame.params.unwrap().result);
            }
        });
    });
    c.bench_function("one_pass_raw", |b| {
        b.iter(|| {
            for frame in &frames {
                let frame: Frame<ShredRaw<'_>> = serde_json::from_str(frame).unwrap();
                let shred = frame.params.unwrap().result;
                // The copy the stream makes of the state changes' text.
                let text: std::sync::Arc<str> = shred.state_changes.unwrap().get().into();
                black_box((shred.transactions, text));
            }
        });
    });
}

criterion_group!(benches, bench);
criterion_main!(benches);
