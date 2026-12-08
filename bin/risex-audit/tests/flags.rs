//! The commands' flags: a count that does nothing at 0 is refused by the parser, as the page flags of `api` are.
#![allow(missing_docs)]

use std::time::{Duration, Instant};

use clap::{Args, Command, error::ErrorKind};
use risex_audit::{
    collect::CollectArgs,
    dropbooks::DropBooksArgs,
    index::{CheckArgs as IndexCheckArgs, HistoryArgs},
    log::PackArgs,
    shreds::RecordArgs,
};

/// Whether the parser refuses `value` for `flag` of `A`'s command: a failed range, not a missing required flag. The
/// value is joined to the flag (`--flag=value`), which is how a negative one is given.
fn refuses<A: Args>(flag: &str, value: &str) -> bool {
    let words = ["command", &format!("{flag}={value}")];
    let parsed = A::augment_args(Command::new("command")).try_get_matches_from(words);
    parsed.is_err_and(|error| error.kind() == ErrorKind::ValueValidation)
}

#[test]
fn collect_refuses_to_take_no_transactions_per_class() {
    assert!(refuses::<CollectArgs>("--per-class", "0"));
    assert!(!refuses::<CollectArgs>("--per-class", "1"));
}

#[test]
fn drop_books_refuses_to_drop_no_book() {
    assert!(refuses::<DropBooksArgs>("--largest", "0"));
    assert!(!refuses::<DropBooksArgs>("--largest", "1"));
}

#[test]
fn shreds_record_refuses_to_record_for_no_time() {
    assert!(refuses::<RecordArgs>("--seconds", "0"));
    assert!(!refuses::<RecordArgs>("--seconds", "1"));
}

/// The recording's end is an `Instant` plus the seconds, which panics where the clock cannot count it: the parser stops
/// at 2^62, a value the clock adds.
#[test]
fn shreds_record_refuses_a_duration_the_clock_cannot_add() {
    let longest = 1u64 << 62;
    assert!(
        Instant::now()
            .checked_add(Duration::from_secs(longest))
            .is_some()
    );
    assert!(
        Instant::now()
            .checked_add(Duration::from_secs(u64::MAX))
            .is_none()
    );
    assert!(!refuses::<RecordArgs>("--seconds", &longest.to_string()));
    assert!(refuses::<RecordArgs>(
        "--seconds",
        &(longest + 1).to_string()
    ));
    assert!(refuses::<RecordArgs>("--seconds", &u64::MAX.to_string()));
}

#[test]
fn index_history_refuses_to_compare_no_user_per_point() {
    assert!(refuses::<HistoryArgs>("--users-per-point", "0"));
    assert!(!refuses::<HistoryArgs>("--users-per-point", "1"));
}

#[test]
fn index_check_refuses_a_seed_it_would_run_as_another() {
    assert!(refuses::<IndexCheckArgs>("--seed", "0"));
    assert!(!refuses::<IndexCheckArgs>("--seed", "1"));
}

/// The levels zstd takes, whichever they are: its own range, one step outside either end, and the ends.
#[test]
fn log_pack_refuses_a_level_zstd_does_not_take() {
    let range = rise_log::level_range();
    let (low, high) = (*range.start(), *range.end());
    assert!(refuses::<PackArgs>(
        "--level",
        &(i64::from(low) - 1).to_string()
    ));
    assert!(refuses::<PackArgs>(
        "--level",
        &(i64::from(high) + 1).to_string()
    ));
    assert!(!refuses::<PackArgs>("--level", &low.to_string()));
    assert!(!refuses::<PackArgs>("--level", &high.to_string()));
}
