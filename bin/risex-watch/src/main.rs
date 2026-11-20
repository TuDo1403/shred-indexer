//! `feed-watch`: follows the feed's ring and writes one JSON line for each unit whose verdict changed and each
//! account whose balance crossed zero (`DESIGN.md`).
//!
//! Exit codes: 0 when `--until-idle-ms` ended the run (the ring was idle that long after at least one frame);
//! 1 when the ring says the reader cannot go on (lapped, too late, another run's, a lost frame, malformed,
//! not a ring, unreadable), with the reason on stderr; 2 for a usage error. The writer's end is not visible in
//! the ring in this slice: a service runs until it is stopped, and a signal ends it as it would any process
//! (every line is flushed as its commit is written). At the clean end one JSON line on stderr summarises the lag
//! of every commit read: how many, and the median, 99th and 99.9th percentile and maximum, in microseconds.

use clap::Parser;
use risex_feed::{Mirror, Step};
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
    /// Microseconds to sleep when the ring has nothing new.
    #[arg(long, default_value_t = 200)]
    poll_us: u64,
    /// Where the lines go; standard output without it.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Exit 0 when the ring has had nothing new for this many milliseconds after at least one frame: for a
    /// ring that is complete (a test, a recorded run).
    #[arg(long)]
    until_idle_ms: Option<u64>,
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
    let mut mirror = Mirror::open(&args.feed, true)?;
    let mut out: Box<dyn Write> = match &args.out {
        Some(path) => Box::new(BufWriter::new(File::create(path)?)),
        None => Box::new(BufWriter::new(io::stdout())),
    };
    let mut watcher = Watcher::default();
    let mut lag = Lag::default();
    let (mut seen, mut idle_since) = (false, None::<Instant>);
    loop {
        match mirror.step()? {
            Step::Idle => {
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
                changes,
            } => {
                // The lag at the moment the commit was read, before anything is computed from it.
                let lag_us = now_ns().saturating_sub(wall_ns) / 1_000;
                // The opening set's commit is read as the reader catches up, not as it follows: no lag.
                if at.block != 0 {
                    lag.record(lag_us);
                }
                (seen, idle_since) = (true, None);
                let changes = changes.to_vec();
                let lines = watcher.commit(mirror.shard(), mirror.records(), &changes, at);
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
