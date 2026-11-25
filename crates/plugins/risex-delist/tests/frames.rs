//! The worker over hand-built frames: which batches it raises for a delisted market's users, when, and what each says.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, keccak256},
    sol_types::SolValue,
};
use rise_plugin::{At, Effects, Frame, Intent, Worker};
use risex_delist::{DelistRecord, DelistWorker};

const PERPS: Address = Address::repeat_byte(0xa1);

fn record(market: u16, users: &[u32]) -> Frame<DelistRecord> {
    Frame::Record(DelistRecord {
        perps_manager: PERPS,
        market,
        users: users.to_vec(),
    })
}

const fn time(block: u64) -> Frame<DelistRecord> {
    Frame::Time { block, ts: 0 }
}

/// The frames, in order, and what the worker raised on the last of them.
fn raised(
    worker: &mut DelistWorker,
    frames: impl IntoIterator<Item = Frame<DelistRecord>>,
) -> Vec<Intent> {
    let mut fx = Effects::default();
    for frame in frames {
        fx.intents.clear();
        worker.on(frame, &mut fx);
    }
    fx.intents
}

/// `keccak256(abi.encode(market, users))`, by alloy's encoder.
fn key(market: u16, users: &[u32]) -> B256 {
    keccak256((market, users.to_vec()).abi_encode_params())
}

/// `settleDelisted(uint16,uint32[])`: the selector and the arguments, by alloy's encoder.
fn calldata(market: u16, users: &[u32]) -> Vec<u8> {
    let mut data = keccak256("settleDelisted(uint16,uint32[])")[..4].to_vec();
    data.extend((market, users.to_vec()).abi_encode_params());
    data
}

/// What the intents say: each one's users, in order, decoded from its calldata, for `market`.
fn batches(intents: &[Intent], market: u16) -> Vec<Vec<u32>> {
    intents
        .iter()
        .map(|intent| {
            let (named, users) = <(u16, Vec<u32>)>::abi_decode_params(&intent.data[4..]).unwrap();
            assert_eq!(named, market);
            users
        })
        .collect()
}

#[test]
fn n_users_are_one_batch_and_one_more_makes_a_second() {
    let mut worker = DelistWorker::new(3);
    let got = raised(&mut worker, [record(21, &[4, 5, 6]), time(10)]);
    assert_eq!(got.len(), 1);
    let intent = &got[0];
    assert_eq!(intent.key, key(21, &[4, 5, 6]));
    assert_eq!(intent.to, PERPS);
    assert_eq!(intent.data.to_vec(), calldata(21, &[4, 5, 6]));
    assert_eq!(intent.deadline_block, 10 + 600);
    assert_eq!(intent.priority, 0);

    // One user over the batch size: the first n, then the one left.
    let mut worker = DelistWorker::new(3);
    let got = raised(&mut worker, [record(21, &[4, 5, 6, 7]), time(10)]);
    assert_eq!(got.len(), 2);
    assert_eq!(got[0].key, key(21, &[4, 5, 6]));
    assert_eq!(got[1].key, key(21, &[7]));
    assert_eq!(got[1].data.to_vec(), calldata(21, &[7]));
    assert!(got.iter().all(|intent| intent.deadline_block == 610));
}

#[test]
fn users_come_out_in_batches_of_at_most_n_in_ascending_order() {
    let mut worker = DelistWorker::new(3);
    let users: Vec<u32> = (1..=7).collect();
    let got = raised(&mut worker, [record(21, &users), time(10)]);
    assert_eq!(batches(&got, 21), [vec![1, 2, 3], vec![4, 5, 6], vec![7]]);
    // A batch of one is a batch: the size is a ceiling.
    let mut worker = DelistWorker::new(1);
    let got = raised(&mut worker, [record(21, &[8, 9]), time(10)]);
    assert_eq!(batches(&got, 21), [vec![8], vec![9]]);
}

#[test]
fn a_batch_is_raised_once_until_its_deadline_passes_and_then_again() {
    let mut worker = DelistWorker::new(50);
    assert_eq!(raised(&mut worker, [record(21, &[4]), time(10)]).len(), 1);
    // In flight: the executor drops the key until block 610 has passed.
    for block in [11, 300, 610] {
        assert!(raised(&mut worker, [time(block)]).is_empty(), "{block}");
    }
    // Unsettled at 611: the same wish, a new deadline.
    let again = raised(&mut worker, [time(611)]);
    assert_eq!(again.len(), 1);
    assert_eq!(again[0].key, key(21, &[4]));
    assert_eq!(again[0].deadline_block, 611 + 600);
    assert!(raised(&mut worker, [time(612)]).is_empty());
}

#[test]
fn the_same_users_said_again_are_not_raised_again_and_other_users_are_a_new_wish() {
    let mut worker = DelistWorker::new(50);
    raised(&mut worker, [record(21, &[4, 5]), time(10)]);
    // The state said the same: nothing new.
    assert!(raised(&mut worker, [record(21, &[4, 5]), time(11)]).is_empty());
    // Some were settled: the rest is another key, raised at the next time without waiting for a deadline.
    let rest = raised(&mut worker, [record(21, &[5]), time(12)]);
    assert_eq!(rest.len(), 1);
    assert_eq!(rest[0].key, key(21, &[5]));
    assert_eq!(rest[0].deadline_block, 612);
}

#[test]
fn nothing_is_raised_for_a_market_with_no_users_or_one_that_was_settled_or_relisted() {
    let mut worker = DelistWorker::new(50);
    assert!(raised(&mut worker, [record(21, &[]), time(10)]).is_empty());
    raised(&mut worker, [record(21, &[4]), time(11)]);
    // The market's users are gone (settled, or the market was relisted): it is forgotten, however late the time is.
    let mut fx = Effects::default();
    worker.on(record(21, &[]), &mut fx);
    worker.on(time(99_999), &mut fx);
    worker.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
}

#[test]
fn nothing_is_raised_before_the_first_time_and_markets_come_in_ascending_order() {
    let mut worker = DelistWorker::new(50);
    let mut fx = Effects::default();
    worker.on(record(30, &[1]), &mut fx);
    worker.on(record(21, &[2]), &mut fx);
    // The block is not known yet, so neither is a deadline.
    worker.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
    worker.on(time(10), &mut fx);
    let keys: Vec<_> = fx.intents.iter().map(|intent| intent.key).collect();
    assert_eq!(keys, [key(21, &[2]), key(30, &[1])]);
}

#[test]
fn a_reset_forgets_every_market_and_keeps_the_batch_size() {
    let mut worker = DelistWorker::new(2);
    raised(&mut worker, [record(21, &[1, 2, 3]), time(10)]);
    let mut fx = Effects::default();
    worker.on(Frame::Reset, &mut fx);
    worker.on(time(11), &mut fx);
    worker.full_output(At::default(), &mut fx);
    assert!(fx.intents.is_empty());
    // The set that follows a reset is told again, in batches of the same size, and raised as if never raised.
    let again = raised(&mut worker, [record(21, &[1, 2, 3]), time(12)]);
    assert_eq!(again.len(), 2);
}

#[test]
fn the_full_output_raises_everything_held_at_the_last_time() {
    let mut worker = DelistWorker::new(2);
    raised(&mut worker, [record(21, &[1, 2, 3]), time(10)]);
    let mut fx = Effects::default();
    // An intent dropped on the way is raised again, in flight or not: the executor's dedup makes that safe.
    worker.full_output(At::default(), &mut fx);
    let keys: Vec<_> = fx.intents.iter().map(|intent| intent.key).collect();
    assert_eq!(keys, [key(21, &[1, 2]), key(21, &[3])]);
    assert!(fx.intents.iter().all(|intent| intent.deadline_block == 610));
}
