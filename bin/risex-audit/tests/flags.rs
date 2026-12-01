//! The commands' flags: a count that does nothing at 0 is refused by the parser, as the page flags of `api` are.
#![allow(missing_docs)]

use clap::{Args, Command, error::ErrorKind};
use risex_audit::{
    collect::CollectArgs,
    dropbooks::DropBooksArgs,
    index::{CheckArgs as IndexCheckArgs, HistoryArgs},
    shreds::RecordArgs,
};

/// Whether the parser refuses `value` for `flag` of `A`'s command: a failed range, not a missing required flag.
fn refuses<A: Args>(flag: &str, value: &str) -> bool {
    let words = ["command", flag, value];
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
