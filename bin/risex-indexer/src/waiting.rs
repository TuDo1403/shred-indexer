//! What the loops that wait share: the longest period a setting may name ([`LONGEST_INTERVAL`]), the sleep that
//! sees a stop (`wait`) and whether the log is open to be waited for (`openable`). The builder (between passes)
//! and the API's refresher (between reopenings) wait a period; the builder and the history service wait for the
//! writer to open the log.

use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

/// The longest period a setting may name between two runs of its work, in seconds: a day. `index --idle` (between
/// passes), `backfill --idle` (between lists of the log) and `api --refresh-secs` (between reopenings) all end at it: a
/// builder, a backfill or a refresher that leaves a day between runs is none anyone means, and the defaults are a
/// minute for the first two and 2 s for the third. It is input validation, and no setting's value is what keeps a loop
/// from a panic: `wait`, which `index --idle` and `api --refresh-secs` go through, refuses by itself a period that ends
/// past the clock's range (`u64::MAX` seconds does; where the range ends is the platform's) as its own error, and
/// `backfill --idle` sleeps through tokio's `sleep`, which takes any period.
pub const LONGEST_INTERVAL: u64 = 86_400;

/// Sleeps `period`, in slices short enough to see `stop`, which it returns at once when it is set. A `period` that ends
/// past what the clock can count is an error, where `Instant + Duration` would panic, even when `stop` is set: the
/// deadline is computed first. This owns its limit, and a bound on the setting that gives `period` is input validation.
pub(crate) fn wait(period: Duration, stop: &AtomicBool) -> eyre::Result<()> {
    let until = Instant::now()
        .checked_add(period)
        .ok_or_else(|| eyre::eyre!("a wait of {period:?} ends past what the clock can count"))?;
    while !stop.load(Ordering::Relaxed) {
        let left = until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        std::thread::sleep(left.min(Duration::from_millis(100)));
    }
    Ok(())
}

/// Whether the builder and the history service may open `log` now: the writer has opened it ([`rise_log::is_log`]). A
/// directory that cannot be looked at is not "no log yet", which would wait for ever without a word: it is let through,
/// and the open says what the disk said (a pass that fails is logged and counted, an open that fails is reported and
/// tried again at a growing wait).
pub(crate) fn openable(log: &Path) -> bool {
    rise_log::is_log(log).unwrap_or(true)
}
