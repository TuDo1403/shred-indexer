//! `feed-watch`: follows the feed's ring and writes one JSON line for each unit whose verdict changed and each
//! account whose balance crossed zero (`DESIGN.md`).
//!
//! It starts from the ring's first frame when that is still there and otherwise joins from the full set the
//! sealed side writes beside the ring (`rise_feed::Mirror::open`); when the writer laps it, it rejoins the same
//! way, says so with one line `{"rejoined":{"block":..,"missed_blocks":..}}`, and goes on (`--no-rejoin` exits
//! 1 instead). After a join the units already below zero are the starting set and make no line; commits read
//! while catching up to the ring's head are not lag samples.
//!
//! Exit codes: 0 when `--until-idle-ms` ended the run (the ring was idle that long after at least one frame);
//! 1 when the ring says the reader cannot go on (lapped with `--no-rejoin`, nothing to join from, another run's, a
//! lost frame, malformed, not a ring, unreadable), with the reason on stderr; 2 for a usage error. The writer's end
//! is not visible in the ring: a service runs until it is stopped, and a signal ends it as it would any process
//! (every line is flushed as its commit is written). At the clean end one JSON line on stderr summarises the lag
//! of every commit read: how many, and the median, 99th and 99.9th percentile and maximum, in microseconds.

use clap::Parser;
use rise_feed::{Mirror, Opened, ReadError, Step};
use rise_plugin::At;
use risex_risk::Change;
use risex_risk::{RING_ID, RiskOut, mirror_worker};
use risex_watch::watch::{Lag, Watcher};
use std::{
    fs::File,
    io::{self, BufWriter, Write},
    path::PathBuf,
    process::ExitCode,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Follows the feed and reports health changes and accounts below zero.
#[derive(Debug, Parser)]
struct Args {
    /// The ring file the indexer writes (`shred-indexer run --monitor --feed <path>`).
    #[arg(long)]
    feed: PathBuf,
    /// Poll without sleeping: the lowest latency, one core fully used.
    #[arg(long, conflicts_with = "poll_us")]
    spin: bool,
    /// Microseconds to sleep when the ring has nothing new; at least 1 (`--spin` is no pause).
    #[arg(long, default_value_t = 200, value_parser = clap::value_parser!(u64).range(1..))]
    poll_us: u64,
    /// Where the lines go; standard output without it.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Exit 0 when the ring has had nothing new for this many milliseconds after at least one frame: for a
    /// ring that is complete (a test, a recorded run).
    #[arg(long)]
    until_idle_ms: Option<u64>,
    /// Exit 1 when the writer laps the reader, as a reader that cannot rejoin would, instead of rejoining from
    /// the full set.
    #[arg(long)]
    no_rejoin: bool,
    /// Milliseconds a join, at the start or after a lap, waits for a full set and a block entry it can join
    /// from (the indexer writes a full set every `--feed-full-every` blocks of `shred-indexer run`) before the
    /// program gives up and exits 1.
    #[arg(long, default_value_t = 60_000)]
    join_wait_ms: u64,
}

fn now_ns() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_nanos() as u64)
}

fn main() -> ExitCode {
    let args = Args::parse();
    match follow(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(why) => {
            eprintln!("feed-watch: {why}");
            ExitCode::from(1)
        }
    }
}

fn follow(args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    let patience = Duration::from_millis(args.join_wait_ms);
    let mut mirror = Mirror::open_within(&args.feed, RING_ID, patience, mirror_worker(true))?;
    let mut out: Box<dyn Write> = match &args.out {
        Some(path) => Box::new(BufWriter::new(File::create(path)?)),
        None => Box::new(BufWriter::new(io::stdout())),
    };
    let mut watcher = Watcher::default();
    // A join starts from the state it holds: what is below zero then is not news.
    let mut catching_up = matches!(mirror.opened(), Opened::Joined { .. });
    if catching_up {
        watcher.seed(mirror.worker().shard());
    }
    let mut lag = Lag::default();
    let mut changes: Vec<Change> = Vec::new();
    let (mut seen, mut idle_since) = (false, None::<Instant>);
    loop {
        let step = match mirror.step() {
            Ok(step) => step,
            Err(ReadError::Lapped { .. }) if !args.no_rejoin => {
                mirror.rejoin(patience)?;
                let Opened::Joined {
                    block,
                    missed_blocks,
                } = *mirror.opened()
                else {
                    unreachable!("a rejoin is a join");
                };
                writeln!(
                    out,
                    "{}",
                    serde_json::json!({"rejoined": {"block": block, "missed_blocks": missed_blocks}})
                )?;
                for line in watcher.reseed(mirror.worker().shard(), At { block, tx: 0 }) {
                    writeln!(out, "{}", line.json(0))?;
                }
                out.flush()?;
                (catching_up, seen, idle_since) = (true, true, None);
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        match step {
            Step::Idle => {
                catching_up = false;
                if let (Some(ms), true) = (args.until_idle_ms, seen)
                    && idle_since.get_or_insert_with(Instant::now).elapsed()
                        >= Duration::from_millis(ms)
                {
                    out.flush()?;
                    eprintln!("{}", lag.summary());
                    return Ok(());
                }
                if args.spin {
                    std::hint::spin_loop();
                } else {
                    std::thread::sleep(Duration::from_micros(args.poll_us));
                }
            }
            Step::Applied => (seen, idle_since) = (true, None),
            Step::Committed {
                at,
                wall_ns,
                out: rows,
            } => {
                // The lag at the moment the commit was read, before anything is computed from it.
                let lag_us = now_ns().saturating_sub(wall_ns) / 1_000;
                // The opening set's commit is read as the reader catches up, not as it follows: no lag.
                if at.block != 0 && !catching_up {
                    lag.record(lag_us);
                }
                (seen, idle_since) = (true, None);
                changes.clear();
                changes.extend(rows.iter().filter_map(|row| match row {
                    RiskOut::Change { change, .. } => Some(*change),
                    RiskOut::Unit { .. } | RiskOut::Bookless { .. } => None,
                }));
                let lines = watcher.commit(mirror.worker().shard(), &changes, at);
                if !lines.is_empty() {
                    for line in &lines {
                        writeln!(out, "{}", line.json(lag_us))?;
                    }
                    out.flush()?;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::Args;
    use clap::Parser;

    /// A sleep of 0 is `--spin` by another name, and the two flags conflict: the parser refuses it.
    #[test]
    fn a_poll_of_zero_microseconds_is_refused() {
        let parse = |us| Args::try_parse_from(["feed-watch", "--feed", "x", "--poll-us", us]);
        assert_eq!(
            parse("0").unwrap_err().kind(),
            clap::error::ErrorKind::ValueValidation
        );
        assert!(parse("1").is_ok());
    }
}
