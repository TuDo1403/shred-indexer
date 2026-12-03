//! `shred-indexer backfill`: fills the gaps of the event log from an archive node, or replays the log for its
//! history files.

use std::{path::PathBuf, process::ExitCode, time::Duration};

use clap::{Args, builder::RangedU64ValueParser};
use eyre::bail;
use rise_engine::service::counted;
use rise_source::{BlockSource, RpcSource, SourceError};
use risex_config::{DEFAULT_VERSIONS, Versions};
use risex_indexer::{node::RpcNode, waiting::LONGEST_INTERVAL};
use url::Url;

use crate::{emit_report, provider_of, signals};

/// How long the backfill waits for one block from the archive node before it counts as a failed try.
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Args)]
pub(crate) struct BackfillArgs {
    /// Config file naming the chain and the tracked contracts.
    #[arg(long)]
    config: PathBuf,
    /// The contract versions file: from which block which tracked list applies. A block it does not cover
    /// is not fetched. `--replay` reads it too: its implementations decide which upgrade is a stop.
    #[arg(long, default_value = DEFAULT_VERSIONS)]
    versions: PathBuf,
    /// The log directory, created if missing. `--replay` reads a log: it refuses a directory that is no log.
    #[arg(long)]
    log: PathBuf,
    /// The archive node's JSON-RPC endpoint.
    #[arg(long)]
    rpc: Url,
    /// The lowest block fetched, at most `--ceiling`. Default: the first entry of the versions file. With no
    /// `--ceiling`, a floor above the log's newest block fills nothing.
    #[arg(long)]
    floor: Option<u64>,
    /// The highest block fetched, at least `--floor`. Default: the last block the log holds; an empty log needs it.
    #[arg(long)]
    ceiling: Option<u64>,
    /// Blocks fetched at once within a segment; at least 1.
    #[arg(long, default_value_t = 32, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    concurrency: usize,
    /// The most blocks in a segment.
    #[arg(long, default_value_t = rise_log::DEFAULT_SEGMENT_BLOCKS, value_parser = clap::value_parser!(u64).range(1..))]
    segment_blocks: u64,
    /// One pass over what is missing, then exit. Otherwise the log is listed again `--idle` seconds after a
    /// pass that wrote nothing, until SIGTERM.
    #[arg(long)]
    once: bool,
    /// Seconds a standing backfill waits after a pass that wrote nothing; from 1 to 86,400 (a day).
    #[arg(long, default_value_t = 60, value_parser = clap::value_parser!(u64).range(1..=LONGEST_INTERVAL))]
    idle: u64,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Instead of fetching, replay the log from its anchors, write a history snapshot every
    /// `--history-every` blocks and stop a range on the causes the live run stops on: a reducer error, an
    /// undecodable log of a contract of ours, an upgrade to an implementation `--versions` does not list, and a
    /// market a block opens on a grid the node does not store at that block. Exits 1 if a range stopped.
    #[arg(long)]
    replay: bool,
    /// Blocks between the history snapshots of `--replay`; at least 1, since 0 would replay and check nothing.
    #[arg(long, default_value_t = rise_history::DEFAULT_HISTORY_EVERY)]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    history_every: u64,
}

pub(crate) async fn backfill(args: BackfillArgs) -> eyre::Result<ExitCode> {
    if !args.replay
        && let (Some(floor), Some(ceiling)) = (args.floor, args.ceiling)
        && floor > ceiling
    {
        bail!("--floor {floor} is after --ceiling {ceiling}");
    }
    // Before the locks, which make the directory: a mistyped path would get an empty log, replay nothing and exit 0.
    if args.replay {
        rise_log::require_log(&args.log)?;
    }
    // One backfill at a time per log directory; the live writer's own lock is another file, so a fetch runs beside it.
    let _lock = rise_store::FileLock::acquire(&args.log.join("backfill.lock"))?;
    // A replay writes the history files of the directory (snapshots, coverage, the checked ranges), which the live
    // run writes too: it takes the live run's lock, and is refused while that is held. A fetch writes segments only.
    let _live = args.replay.then(|| rise_log::lock(&args.log)).transpose()?;
    // Checks that the endpoint serves the chain the config is for, once.
    let (provider, emitters) = provider_of(&args.config, &args.rpc).await?;
    let versions = Versions::load(&args.versions, &emitters)?;
    if args.replay {
        let node = RpcNode::new(provider, &emitters)?;
        let report = risex_indexer::backfill::replay(
            &args.log,
            args.history_every,
            emitters,
            versions,
            node,
        )
        .await?;
        emit_report(&report, args.out.as_deref())?;
        return Ok(if report.stops.is_empty() {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        });
    }
    let config = risex_indexer::backfill::BackfillConfig {
        log: args.log,
        chain_id: emitters.chain_id(),
        versions,
        floor: args.floor,
        ceiling: args.ceiling,
        concurrency: args.concurrency,
        segment_blocks: args.segment_blocks,
        level: rise_log::DEFAULT_LEVEL,
        once: args.once,
        idle: Duration::from_secs(args.idle),
        attempts: 5,
    };
    let source = RpcSource::new(args.rpc);
    let fetch = move |number| {
        let mut source = source.clone();
        // A request the node accepts and never answers would hold its segment for ever. The limit is
        // longer than the live loop's: a loaded archive node took up to 15 s for a page of logs.
        async move {
            tokio::time::timeout(ARCHIVE_TIMEOUT, source.block(number))
                .await
                .unwrap_or(Err(SourceError::Timeout {
                    block: number,
                    seconds: ARCHIVE_TIMEOUT.as_secs(),
                }))
        }
    };
    let stop = counted(signals(None)?, 1);
    let report = risex_indexer::backfill::run(&config, fetch, stop).await?;
    emit_report(&report, args.out.as_deref())?;
    Ok(if report.failed_segments == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::Parser;

    use crate::{Cli, Command};

    const WORDS: &str = "shred-indexer backfill --config c --log l --rpc http://x";

    /// A period of 0 replays nothing, checks no grid and exits 0: the parser refuses it.
    #[test]
    fn a_history_period_of_zero_is_refused() {
        let words =
            "shred-indexer backfill --config c --log l --rpc http://x --replay --history-every";
        let parse = |every| Cli::try_parse_from(words.split(' ').chain([every]));
        assert_eq!(
            parse("0").unwrap_err().kind(),
            clap::error::ErrorKind::ValueValidation
        );
        assert!(parse("1").is_ok());
    }

    /// A concurrency of 0 runs as 1, and a standing backfill that waits 0 lists the log in a loop with no pause:
    /// the parser refuses both.
    #[test]
    fn a_concurrency_or_an_idle_of_zero_is_refused() {
        for flag in ["--concurrency", "--idle"] {
            let parse = |value| Cli::try_parse_from(WORDS.split(' ').chain([flag, value]));
            assert_eq!(
                parse("0").unwrap_err().kind(),
                clap::error::ErrorKind::ValueValidation
            );
            assert!(parse("1").is_ok());
        }
    }

    /// A standing backfill that waits more than a day between its lists is no setting anyone means: `index --idle`
    /// stops at a day, and so does this. The clock can count more (`tokio`'s sleep takes any period), so this is input
    /// validation, not a guard against a panic.
    #[test]
    fn an_idle_past_a_day_is_refused() {
        let parse = |idle| Cli::try_parse_from(WORDS.split(' ').chain(["--idle", idle]));
        for refused in ["86401", "18446744073709551615"] {
            assert_eq!(
                parse(refused).unwrap_err().kind(),
                clap::error::ErrorKind::ValueValidation,
                "{refused}"
            );
        }
        assert!(parse("86400").is_ok());
    }

    /// A floor above the ceiling fetches nothing and exits 0: refused at the start, before the lock is taken.
    #[tokio::test]
    async fn a_floor_above_the_ceiling_is_refused_at_start() {
        let words = format!("{WORDS} --floor 10 --ceiling 9");
        let Command::Backfill(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not a backfill")
        };
        let error = super::backfill(args).await.unwrap_err();
        assert_eq!(error.to_string(), "--floor 10 is after --ceiling 9");
    }

    /// The refusal of a directory that is no log, as `rise_log::require_log` words it.
    fn not_a_log(dir: &std::path::Path) -> String {
        format!(
            "{}: not a log: no such directory, or it holds neither segments nor open.rxl",
            dir.display()
        )
    }

    /// The replay's arguments for `log`.
    fn replay_of(log: &std::path::Path) -> super::BackfillArgs {
        let words = format!(
            "shred-indexer backfill --config c --log {} --rpc http://x --replay",
            log.display()
        );
        let Command::Backfill(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not a backfill")
        };
        args
    }

    /// A replay of a log that does not exist is refused before its locks would make the directory.
    #[tokio::test]
    async fn a_replay_of_a_log_that_does_not_exist_is_refused_and_makes_nothing() {
        let parent = tempfile::tempdir().unwrap();
        let log = parent.path().join("mistyped");
        let error = super::backfill(replay_of(&log)).await.unwrap_err();
        assert_eq!(error.to_string(), not_a_log(&log));
        assert!(!log.exists());
    }

    /// A directory that exists and holds no log (the data directory, for its `log/`) replays nothing and exited 0,
    /// leaving its locks in it: it is refused, and nothing is made in it.
    #[tokio::test]
    async fn a_replay_of_a_directory_that_is_no_log_is_refused_and_makes_nothing() {
        let log = tempfile::tempdir().unwrap();
        std::fs::write(log.path().join("state.snap"), b"").unwrap();
        let error = super::backfill(replay_of(log.path())).await.unwrap_err();
        assert_eq!(error.to_string(), not_a_log(log.path()));
        let names = std::fs::read_dir(log.path()).unwrap().count();
        assert_eq!(names, 1, "a lock was made in it");
    }

    /// A path that cannot be looked at (its parent is a file) is the disk's error naming it, not a log that does not
    /// exist.
    #[tokio::test]
    async fn a_replay_of_a_log_that_cannot_be_looked_at_says_so() {
        let parent = tempfile::NamedTempFile::new().unwrap();
        let log = parent.path().join("log");
        let error = super::backfill(replay_of(&log)).await.unwrap_err();
        let shown = error.to_string();
        assert!(
            shown.starts_with("io: ") && shown.contains(&log.display().to_string()),
            "{shown}"
        );
        assert!(!shown.contains("not a log"), "{shown}");
    }

    /// `--replay` never reads the floor or the ceiling, so an inverted pair is no reason to refuse it: the replay goes
    /// on (here, to the config it cannot read).
    #[tokio::test]
    async fn a_replay_does_not_check_the_floor_against_the_ceiling() {
        let log = tempfile::tempdir().unwrap();
        std::fs::create_dir(log.path().join(rise_log::SEGMENTS_DIR)).unwrap();
        let words = format!(
            "shred-indexer backfill --config c --log {} --rpc http://x --replay --floor 10 --ceiling 9",
            log.path().display()
        );
        let Command::Backfill(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not a backfill")
        };
        let error = super::backfill(args).await.unwrap_err();
        assert!(!error.to_string().contains("--floor"), "{error}");
    }
}
