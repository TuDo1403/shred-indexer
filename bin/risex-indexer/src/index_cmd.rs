//! `shred-indexer index`: the account history index builder, its flags and its loop.

use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use clap::Args;
use rise_engine::service::counted;

use crate::{emit_report, signals};

#[derive(Debug, Args)]
pub(crate) struct IndexArgs {
    /// The log directory.
    #[arg(long)]
    log: PathBuf,
    /// One pass over what the index lacks, then exit; a `--log` that is no log is refused. Otherwise the log is
    /// listed again `--idle` seconds after a pass, until SIGTERM.
    #[arg(long)]
    once: bool,
    /// Seconds a standing builder waits between passes; at least 1.
    #[arg(long, default_value_t = risex_index::build::IDLE.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    idle: u64,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
}

pub(crate) async fn index(args: IndexArgs) -> eyre::Result<ExitCode> {
    // A pass over a mistyped `--log` would make `<typo>/index` and exit 0 with a report of zeros. Only `--once` asks:
    // the standing builder starts on an empty volume (compose, helm) before the run has made the log, and waits.
    if args.once {
        rise_log::require_log(&args.log)?;
    }
    // The build is blocking work: it runs on its own thread and looks at this flag between segments.
    let stop = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&stop);
    let signals = signals(None)?;
    tokio::spawn(async move {
        counted(signals, 1).await;
        flag.store(true, Ordering::Relaxed);
    });
    let (log, once, idle) = (args.log, args.once, Duration::from_secs(args.idle));
    let report =
        tokio::task::spawn_blocking(move || risex_index::build::build(&log, once, idle, &stop))
            .await??;
    emit_report(&report, args.out.as_deref())?;
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use clap::Parser;

    use crate::{Cli, Command};

    /// A `--once` pass over a `--log` that does not exist made `<typo>/index`, indexed nothing and printed zeros: it
    /// is refused as `rise_log::require_log` words it, and nothing is made. The standing builder is not asked
    /// (compose and helm start it on an empty volume, before the run has made the log).
    #[tokio::test]
    async fn a_once_pass_over_a_log_that_does_not_exist_is_refused_and_makes_nothing() {
        let parent = tempfile::tempdir().unwrap();
        let log = parent.path().join("mistyped");
        let words = format!("shred-indexer index --once --log {}", log.display());
        let Command::Index(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not an index")
        };
        let error = super::index(args).await.unwrap_err();
        assert_eq!(
            error.to_string(),
            format!(
                "{}: not a log: no such directory, or it holds neither segments nor open.rxl",
                log.display()
            )
        );
        assert!(!log.exists());
    }

    /// An idle of 0 lists the log again in a loop with no pause, on one core: the parser refuses it.
    #[test]
    fn an_idle_of_zero_is_refused() {
        let parse =
            |idle| Cli::try_parse_from(["shred-indexer", "index", "--log", "l", "--idle", idle]);
        assert_eq!(
            parse("0").unwrap_err().kind(),
            clap::error::ErrorKind::ValueValidation
        );
        assert!(parse("1").is_ok());
    }
}
