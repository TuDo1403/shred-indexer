//! The worker over hand-built frames: when it raises the intent to sync the limits, and what the intent says.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, U256, keccak256},
    sol_types::SolValue,
};
use rise_plugin::{At, Effects, Frame, Intent, Worker};
use risex_limits::{DEADLINE_BLOCKS, LimitsRecord, LimitsWorker, derived_key, moved};

const KEEPER: Address = Address::repeat_byte(0x73);

/// A TVL of `units` million dollars, WAD.
fn wad(units: u64) -> U256 {
    U256::from(units) * U256::from(1_000_000_000_000_000_000_000_000_u128)
}

const fn record(tvl: U256, derived: Option<U256>) -> Frame<LimitsRecord> {
    Frame::Record(LimitsRecord {
        keeper: KEEPER,
        tvl,
        derived,
    })
}

const fn time(block: u64) -> Frame<LimitsRecord> {
    Frame::Time { block, ts: 0 }
}

/// The frames, in order, and what the worker raised on the last of them.
fn raised(
    worker: &mut LimitsWorker,
    frames: impl IntoIterator<Item = Frame<LimitsRecord>>,
) -> Vec<Intent> {
    let mut fx = Effects::default();
    for frame in frames {
        fx.intents.clear();
        worker.on(frame, &mut fx);
    }
    fx.intents
}

/// `keccak256(abi.encode(derived))`, by alloy's encoder.
fn key(derived: U256) -> B256 {
    keccak256(derived.abi_encode())
}

#[test]
fn a_move_of_exactly_the_share_is_not_more_and_one_wei_beyond_it_is() {
    // 5 % of 20 million is 1 million: the TVL may sit at 21 or at 19 million.
    let derived = wad(20);
    for (tvl, want) in [
        (derived, false),
        (wad(21), false),
        (wad(19), false),
        (wad(21) + U256::from(1), true),
        (wad(19) - U256::from(1), true),
    ] {
        assert_eq!(moved(tvl, derived, 500), want, "{tvl}");
    }
    // The share is in basis points of the derived TVL, and 1 is the least.
    assert!(!moved(wad(20) + wad(20) / U256::from(10_000), derived, 1));
    assert!(moved(
        wad(20) + wad(20) / U256::from(10_000) + U256::from(1),
        derived,
        1
    ));
    // Nothing to be a share of: any TVL moves it, and none does not.
    assert!(moved(U256::from(1), U256::ZERO, 500));
    assert!(!moved(U256::ZERO, U256::ZERO, 500));
    // The products do not wrap.
    assert!(moved(U256::MAX, U256::from(1), u32::MAX));
    assert!(!moved(U256::MAX, U256::MAX, 1));
}

#[test]
fn the_intent_is_raised_at_the_first_time_the_tvl_is_beyond_the_share_and_not_before() {
    let mut worker = LimitsWorker::new(500);
    let derived = wad(20);
    assert!(raised(&mut worker, [record(wad(21), Some(derived)), time(10)]).is_empty());
    assert!(
        raised(
            &mut worker,
            [record(wad(21) + U256::from(1), Some(derived))]
        )
        .is_empty()
    );
    let at = raised(&mut worker, [time(11)]);
    assert_eq!(at.len(), 1);
    let intent = &at[0];
    assert_eq!(intent.key, key(derived));
    assert_eq!(intent.key, derived_key(derived));
    assert_eq!(intent.to, KEEPER);
    assert_eq!(intent.deadline_block, 11 + DEADLINE_BLOCKS);
    assert_eq!(intent.priority, 0);
    // `sync()` takes nothing: the selector alone.
    assert_eq!(intent.data[..], keccak256("sync()")[..4]);
}

#[test]
fn it_is_raised_again_after_its_deadline_unsynced_and_not_before_it() {
    let mut worker = LimitsWorker::new(500);
    let derived = wad(20);
    let first = raised(&mut worker, [record(wad(30), Some(derived)), time(100)]);
    assert_eq!(first.len(), 1);
    // The deadline is block 700: at it and before it, the key is in flight.
    for block in [101, 400, 700] {
        assert!(raised(&mut worker, [time(block)]).is_empty(), "{block}");
    }
    let again = raised(&mut worker, [time(701)]);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].key, first[0].key);
    assert_eq!(again[0].deadline_block, 701 + DEADLINE_BLOCKS);
    // The same record said again is not a new wish.
    assert!(raised(&mut worker, [record(wad(30), Some(derived)), time(702)]).is_empty());
}

#[test]
fn a_sync_moves_the_derived_tvl_and_ends_the_wish_or_makes_a_new_one() {
    let mut worker = LimitsWorker::new(500);
    let old = wad(20);
    assert_eq!(
        raised(&mut worker, [record(wad(30), Some(old)), time(100)]).len(),
        1
    );
    // The sync landed: the buckets stand on the TVL again, and nothing is wanted.
    assert!(raised(&mut worker, [record(wad(30), Some(wad(30))), time(101)]).is_empty());
    // It moved again later: a new derived TVL, so a new key, raised at once, whatever the old one's deadline.
    let next = raised(&mut worker, [record(wad(40), Some(wad(30))), time(102)]);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].key, key(wad(30)));
    assert_ne!(next[0].key, key(old));
}

#[test]
fn nothing_is_wanted_while_the_derived_tvl_is_unknown_or_before_the_first_time() {
    let mut worker = LimitsWorker::new(500);
    assert!(raised(&mut worker, [record(wad(30), None), time(100)]).is_empty());
    // A derived TVL arrives: raised at the next time, not at the record.
    assert!(raised(&mut worker, [record(wad(30), Some(wad(1)))]).is_empty());
    assert_eq!(raised(&mut worker, [time(101)]).len(), 1);
    // A worker that has seen no time has no block to date an intent by.
    let mut fresh = LimitsWorker::new(500);
    let mut fx = Effects::default();
    fresh.on(record(wad(30), Some(wad(1))), &mut fx);
    fresh.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
}

#[test]
fn a_reset_forgets_everything_but_the_share_and_the_full_output_says_what_is_due() {
    let mut worker = LimitsWorker::new(500);
    assert_eq!(
        raised(&mut worker, [record(wad(30), Some(wad(20))), time(100)]).len(),
        1
    );
    // An intent that was dropped on the way is raised again by the full output, at the last time.
    let mut fx = Effects::default();
    worker.full_output(At::default(), &mut fx);
    assert_eq!(fx.intents.len(), 1);
    assert_eq!(fx.intents[0].key, key(wad(20)));
    assert_eq!(fx.intents[0].deadline_block, 100 + DEADLINE_BLOCKS);

    assert!(raised(&mut worker, [Frame::Reset]).is_empty());
    let mut fx = Effects::default();
    worker.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
    // It still wants 500: a TVL 4 % off raises nothing, 6 % does.
    assert!(raised(&mut worker, [record(wad(21), Some(wad(20))), time(200)]).is_empty());
    assert_eq!(
        raised(&mut worker, [record(wad(22), Some(wad(20))), time(201)]).len(),
        1
    );
}

#[test]
fn a_smaller_share_raises_where_a_larger_one_does_not() {
    let derived = wad(20);
    let tvl = wad(20) + wad(20) / U256::from(100);
    let mut tight = LimitsWorker::new(50);
    let mut loose = LimitsWorker::new(500);
    assert_eq!(
        raised(&mut tight, [record(tvl, Some(derived)), time(1)]).len(),
        1
    );
    assert!(raised(&mut loose, [record(tvl, Some(derived)), time(1)]).is_empty());
}
