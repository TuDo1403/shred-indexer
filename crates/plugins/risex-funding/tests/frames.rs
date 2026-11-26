//! The worker over hand-built frames: when it raises the intent to settle a market, and what the intent says.
#![allow(clippy::unwrap_used, missing_docs)]

use alloy::{
    primitives::{Address, B256, U256, keccak256},
    sol_types::SolValue,
};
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

/// `keccak256(abi.encode(market, interval_end))`, by alloy's encoder.
fn key(market: u16, interval_end: u64) -> B256 {
    keccak256((U256::from(market), U256::from(interval_end)).abi_encode_params())
}

const fn time(block: u64, ts: u64) -> Frame<FundingRecord> {
    Frame::Time { block, ts }
}

/// A cursor on the hourly grid, and the end of the interval it begins.
const LAST: u32 = 3_600;
const END: u64 = 7_200;

#[test]
fn an_interval_is_raised_at_the_first_time_a_second_short_of_its_end_and_not_before() {
    let mut worker = FundingWorker::default();
    assert!(raised(&mut worker, [record(3, LAST), Frame::Commit(At::default())]).is_empty());
    // The next block is stamped a second later at the soonest, so the intent is raised when `ts + 1` reaches the
    // end: a second short of it raises, two seconds short does not.
    assert!(raised(&mut worker, [time(10, END - 2)]).is_empty());
    let at_the_end = raised(&mut worker, [time(11, END - 1)]);
    assert_eq!(at_the_end.len(), 1);
    let intent = &at_the_end[0];
    assert_eq!(intent.key, key(3, END));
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
fn a_cursor_off_the_grid_ends_at_the_next_hour_of_the_grid_and_not_an_hour_after_it() {
    let mut worker = FundingWorker::default();
    // A market's first call or a relist sets the cursor to the block's time: 1,000 is 2,600 s short of the hour.
    raised(&mut worker, [record(3, 1_000)]);
    assert!(raised(&mut worker, [time(10, 3_598)]).is_empty());
    let intents = raised(&mut worker, [time(11, 3_599)]);
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].key, key(3, 3_600));
}

#[test]
fn an_interval_is_raised_once_however_many_times_the_time_moves() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, LAST)]);
    assert_eq!(raised(&mut worker, [time(11, END - 1)]).len(), 1);
    for (block, ts) in [(12, END), (13, 9_000), (14, 99_999)] {
        assert!(
            raised(&mut worker, [time(block, ts)]).is_empty(),
            "block {block}"
        );
    }
    // The same cursor said again is the same interval.
    assert!(raised(&mut worker, [record(3, LAST), time(15, 100_000)]).is_empty());
}

#[test]
fn a_settlement_starts_the_next_interval_from_its_end() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, LAST), time(11, END - 1)]);
    // Settled: the record carries the new end, and the next interval ends an hour after it.
    assert!(raised(&mut worker, [record(3, END as u32), time(12, END)]).is_empty());
    assert!(raised(&mut worker, [time(13, END + 3_598)]).is_empty());
    let next = raised(&mut worker, [time(14, END + 3_599)]);
    assert_eq!(next.len(), 1);
    assert_eq!(next[0].key, key(3, END + 3_600));
}

#[test]
fn markets_are_judged_each_by_its_own_cursor_in_ascending_order() {
    let mut worker = FundingWorker::default();
    let frames = [
        record(9, LAST),
        record(2, LAST),
        record(5, END as u32),
        time(7, END - 1),
    ];
    let intents = raised(&mut worker, frames);
    let keys: Vec<_> = intents.iter().map(|intent| intent.key).collect();
    assert_eq!(keys, [key(2, END), key(9, END)]);
}

#[test]
fn a_full_output_raises_what_is_due_again_and_a_reset_forgets_it() {
    let mut worker = FundingWorker::default();
    raised(
        &mut worker,
        [record(3, LAST), record(4, END as u32), time(11, END - 1)],
    );
    let mut fx = Effects::default();
    worker.full_output(At { block: 11, tx: 0 }, &mut fx);
    // Market 4's interval ends an hour later: not due. What went missing on the way is made up for the one that is.
    assert_eq!(
        fx.intents.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, END)]
    );
    assert_eq!(fx.intents[0].deadline_block, 11 + 600);

    // A reset worker holds nothing, so it has nothing due until it is told the records and the time again.
    let mut fresh = Effects::default();
    worker.on(Frame::Reset, &mut fresh);
    worker.full_output(At { block: 12, tx: 0 }, &mut fresh);
    assert!(fresh.intents.is_empty());
    let again = raised(&mut worker, [record(3, LAST), time(12, END)]);
    assert_eq!(
        again.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, END)]
    );
}

/// The host ends a rebuild with the last `Time`, so what is due then is raised by the rebuilt worker, and the
/// next block does not raise it again before its deadline.
#[test]
fn a_rebuild_ends_with_the_last_time_and_raises_what_is_due_then() {
    let mut worker = FundingWorker::default();
    let mut fx = Effects::default();
    let commit = Frame::Commit(At { block: 11, tx: 0 });
    for frame in [Frame::Reset, record(3, LAST), time(11, END - 1), commit] {
        worker.on(frame, &mut fx);
    }
    let mut full = Effects::default();
    worker.full_output(At { block: 11, tx: 0 }, &mut full);
    assert_eq!(
        full.intents.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, END)]
    );
    assert_eq!(full.intents[0].deadline_block, 11 + 600);
    assert!(raised(&mut worker, [time(12, END)]).is_empty());
}

#[test]
fn a_record_that_says_nothing_is_due_drops_the_market_until_a_cursor_comes_back() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, LAST), record(4, LAST)]);
    // Market 3 is locked: it is not raised, and not made up for either.
    let intents = raised(&mut worker, [record(3, 0), time(11, END - 1)]);
    assert_eq!(
        intents.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(4, END)]
    );
    let mut fx = Effects::default();
    worker.full_output(At { block: 11, tx: 0 }, &mut fx);
    assert_eq!(
        fx.intents.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(4, END)]
    );
    // Unlocked: its cursor restarts at the block's time (7,500, 300 s into the hour), and its interval is a new one.
    let again = raised(&mut worker, [record(3, 7_500), time(12, 10_799)]);
    assert_eq!(
        again.iter().map(|i| i.key).collect::<Vec<_>>(),
        [key(3, 10_800)]
    );
}

#[test]
fn an_interval_unsettled_past_its_deadline_is_raised_again_and_a_settlement_ends_it() {
    let mut worker = FundingWorker::default();
    raised(&mut worker, [record(3, LAST)]);
    let first = raised(&mut worker, [time(11, END - 1)]);
    assert_eq!(first[0].deadline_block, 611);
    // In flight until the deadline, which the executor does not send again before.
    assert!(raised(&mut worker, [time(611, END + 600)]).is_empty());
    let again = raised(&mut worker, [time(612, END + 601)]);
    assert_eq!(again.len(), 1);
    assert_eq!(
        (again[0].key, again[0].deadline_block),
        (key(3, END), 1_212)
    );
    // Settled: no more for that interval.
    assert!(raised(&mut worker, [record(3, END as u32), time(1_213, END + 700)]).is_empty());
}
