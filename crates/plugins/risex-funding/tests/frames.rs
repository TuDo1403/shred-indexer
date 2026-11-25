//! The worker over hand-built frames: when it raises the intent to settle a market, and what the intent says.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::primitives::{Address, B256, keccak256};
use rise_plugin::{At, Effects, Frame, Intent, Worker};
use risex_funding::{FundingRecord, FundingWorker};

const FUNDING: Address = Address::repeat_byte(0xf0);

const fn record(market: u16, last_updated_at: u32) -> Frame<FundingRecord> {
    Frame::Record(FundingRecord {
        funding: FUNDING,
        market,
        last_updated_at,
    })
}

/// The frames, in order, and what the worker raised on the last of them.
fn raised(
    worker: &mut FundingWorker,
    frames: impl IntoIterator<Item = Frame<FundingRecord>>,
) -> Vec<Intent> {
    let mut fx = Effects::default();
    for frame in frames {
        fx.intents.clear();
        worker.on(frame, &mut fx);
    }
    fx.intents
}

/// `abi.encode(market, interval_end)`, a word each, written out by hand.
fn key(market: u16, interval_end: u64) -> B256 {
    let mut words = [0u8; 64];
    words[30..32].copy_from_slice(&market.to_be_bytes());
    words[56..64].copy_from_slice(&interval_end.to_be_bytes());
    keccak256(words)
}

const fn time(block: u64, ts: u64) -> Frame<FundingRecord> {
    Frame::Time { block, ts }
}

#[test]
fn an_interval_is_raised_at_the_first_time_a_second_short_of_its_end_and_not_before() {
    let mut worker = FundingWorker::default();
    assert!(
        raised(
            &mut worker,
            [record(3, 1_000), Frame::Commit(At::default())]
        )
        .is_empty()
    );
    // The interval ends at 1,000 + 3,600. The next block is stamped a second later at the soonest, so the intent is
    // raised when `ts + 1` reaches the end: 3,599 after the cursor raises it and 3,598 does not.
    assert!(raised(&mut worker, [time(10, 1_000 + 3_598)]).is_empty());
    let at_the_end = raised(&mut worker, [time(11, 1_000 + 3_599)]);
    assert_eq!(at_the_end.len(), 1);
    let intent = &at_the_end[0];
    assert_eq!(intent.key, key(3, 4_600));
    assert_eq!(intent.to, FUNDING);
    assert_eq!(intent.deadline_block, 11 + 600);
    // `settleFundingRate(uint16)`: its selector and the market in a word.
    let selector = keccak256("settleFundingRate(uint16)");
    assert_eq!(intent.data.len(), 36);
    assert_eq!(intent.data[..4], selector[..4]);
    assert_eq!(intent.data[4..34], [0u8; 30]);
    assert_eq!(intent.data[34..], 3u16.to_be_bytes());
}

#[test]
fn an_interval_is_raised_once_however_many_times_the_time_moves() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, 1_000)]);
    assert_eq!(raised(&mut worker, [time(11, 4_599)]).len(), 1);
    for (block, ts) in [(12, 4_600), (13, 9_000), (14, 99_999)] {
        assert!(
            raised(&mut worker, [time(block, ts)]).is_empty(),
            "block {block}"
        );
    }
    // The same cursor said again is the same interval.
    assert!(raised(&mut worker, [record(3, 1_000), time(15, 100_000)]).is_empty());
}

#[test]
fn a_settlement_starts_the_next_interval_from_its_end() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, 1_000), time(11, 4_599)]);
    // Settled: the record carries the new end, and the next interval ends an hour after it.
    assert!(raised(&mut worker, [record(3, 4_600), time(12, 4_600)]).is_empty());
    assert!(raised(&mut worker, [time(13, 4_600 + 3_598)]).is_empty());
    let next = raised(&mut worker, [time(14, 4_600 + 3_599)]);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].key, key(3, 8_200));
}

#[test]
fn markets_are_judged_each_by_its_own_cursor_in_ascending_order() {
    let mut worker = FundingWorker::default();
    let frames = [
        record(9, 100),
        record(2, 100),
        record(5, 4_000),
        time(7, 3_699),
    ];
    let intents = raised(&mut worker, frames);
    let keys: Vec<_> = intents.iter().map(|intent| intent.key).collect();
    assert_eq!(keys, [key(2, 3_700), key(9, 3_700)]);
}

#[test]
fn a_full_output_raises_what_is_due_again_and_a_reset_forgets_it() {
    let mut worker = FundingWorker::default();
    raised(
        &mut worker,
        [record(3, 1_000), record(4, 2_000), time(11, 4_599)],
    );
    let mut fx = Effects::default();
    worker.full_output(At { block: 11, tx: 0 }, &mut fx);
    // Market 4 ends at 5,600: not due at 4,599. What went missing on the way is made up for the one that is.
    assert_eq!(
        fx.intents.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, 4_600)]
    );
    assert_eq!(fx.intents[0].deadline_block, 11 + 600);

    // A reset worker holds nothing, so it has nothing due until it is told the records and the time again.
    let mut fresh = Effects::default();
    worker.on(Frame::Reset, &mut fresh);
    worker.full_output(At { block: 12, tx: 0 }, &mut fresh);
    assert!(fresh.intents.is_empty());
    let again = raised(&mut worker, [record(3, 1_000), time(12, 4_600)]);
    assert_eq!(
        again.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, 4_600)]
    );
}
