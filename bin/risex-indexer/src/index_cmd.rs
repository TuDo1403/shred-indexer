//! `shred-indexer index`: the account history index builder, its flags and its start.

use std::{
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use clap::Args;
use rise_engine::{
    serve::serve_index_on_thread,
    service::{Service, counted},
};
use risex_indexer::builder::passes;

use crate::{emit_report, signals};

/// The longest `--idle`, in seconds: a day. `wait` adds the idle to `Instant::now()`, which panics when the sum is out
/// of the clock's range (`u64::MAX` seconds is; where the range ends is the platform's), after the first pass, or after
/// the first look at a log that is not open yet, and outside what catches a pass's panic. A builder that leaves a day
/// between passes is no builder anyone runs, and the default is a minute.
const LONGEST_IDLE: u64 = 86_400;

#[derive(Debug, Args)]
pub(crate) struct IndexArgs {
    /// The log directory.
    #[arg(long)]
    log: PathBuf,
    /// One pass over what the index lacks, then exit, with 1 if a part of the pass failed (see the command's
    /// description); a `--log` that is no log is refused. Otherwise the log is listed again `--idle` seconds after a
    /// pass, until SIGTERM.
    #[arg(long)]
    once: bool,
    /// Seconds a standing builder waits between passes, and between looks at a log the writer has not opened yet (it
    /// starts up to this long after the log opens); from 1 to 86,400 (a day).
    #[arg(long, default_value_t = risex_index::build::IDLE.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..=LONGEST_IDLE))]
    idle: u64,
    /// Also write the JSON report to this file.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Serve `GET /metrics` (Prometheus text) on this address, for as long as the builder runs: the passes it finished
    /// and the ones that failed (`index_passes_total`, `index_failures_total`) and the block the index covers
    /// (`index_covered_block`), which `serve`'s own builder counts the same way. Off unless given; bind `127.0.0.1`
    /// unless something else must reach it. An address that cannot be bound ends the start.
    #[arg(long)]
    metrics: Option<SocketAddr>,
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
    let service = Arc::new(Service::default());
    // The guard ends the listener when it is dropped, with the process.
    let _metrics = args
        .metrics
        .map(|addr| {
            crate::serve_metrics("--metrics", addr, "/metrics", |listener| {
                serve_index_on_thread(listener, Arc::clone(&service))
            })
        })
        .transpose()?;
    let (log, once, idle) = (args.log, args.once, Duration::from_secs(args.idle));
    let report =
        tokio::task::spawn_blocking(move || passes(&log, once, idle, &stop, &service)).await??;
    emit_report(&report, args.out.as_deref())?;
    // The one pass of a script: the event index it built is in the report, and a part that failed (the inexact pass,
    // or the newest anchor's registry, which fails when the anchors cannot be listed too) is why it exits 1.
    Ok(if once && report.failed() {
        ExitCode::FAILURE
    } else {
        ExitCode::SUCCESS
    })
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::process::ExitCode;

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

    /// An address in use ends `index`'s start naming the flag and the address, as `serve`'s and `run`'s say theirs
    /// (`serve_metrics` owns the words): `binding --metrics <addr>`. Nothing is built.
    #[tokio::test]
    async fn a_metrics_address_in_use_ends_the_start_naming_the_flag_and_the_address() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap();
        let parent = tempfile::tempdir().unwrap();
        let log = parent.path().join("nowhere");
        let words = format!(
            "shred-indexer index --log {} --metrics {addr}",
            log.display()
        );
        let Command::Index(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not an index")
        };
        let said = format!("{:#}", super::index(args).await.unwrap_err());
        assert!(
            said.starts_with(&format!("binding --metrics {addr}")),
            "{said}"
        );
        assert!(!log.exists());
    }

    /// A log of one sealed segment, blocks 101 to 110, and an anchor at block 100 that `anchor` writes.
    fn log_with_anchor(anchor: impl FnOnce(&std::path::Path)) -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let meta = rise_log::Meta {
            chain_id: 4153,
            contracts: "v0.1.30".into(),
            tracked: Vec::new(),
        };
        let blocks: Vec<_> = (101..=110)
            .map(|number| rise_log::LoggedBlock {
                number,
                hash: alloy::primitives::B256::repeat_byte(number as u8),
                timestamp: 1_000 + number,
                txs: Vec::new(),
            })
            .collect();
        rise_log::write_segment(dir.path(), &meta, &blocks, 3).unwrap();
        anchor(&rise_history::anchor_path(dir.path(), 100));
        dir
    }

    /// What `index --once` exits with over `log`.
    async fn exit_of_once(log: &std::path::Path) -> ExitCode {
        let words = format!("shred-indexer index --once --log {}", log.display());
        let Command::Index(args) = Cli::try_parse_from(words.split(' ')).unwrap().command else {
            panic!("not an index")
        };
        super::index(args).await.unwrap()
    }

    /// The pass that could not be made is not a pass that was: the event index is built and the report printed,
    /// and the exit says the inexact pass failed, which a script that runs `--once` and goes on would not see. The
    /// damaged anchor is not the newest, which the seed reads: the inexact pass is the only part that fails.
    #[tokio::test]
    async fn a_once_pass_whose_inexact_pass_failed_exits_non_zero() {
        use risex_state::state::{Contracts, State};
        let log = log_with_anchor(|path| {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"not a snapshot").unwrap();
        });
        let contract = alloy::primitives::Address::repeat_byte;
        let state = State::new(Contracts {
            perps_manager: contract(1),
            orders_manager: contract(2),
            collateral_manager: contract(3),
            collateral_limit_keeper: contract(4),
            fee_manager: contract(5),
            funding: contract(6),
            account_registry: contract(7),
            oracle: contract(8),
            stork: contract(9),
        });
        let newest = rise_history::anchor_path(log.path(), 105);
        let (reducer, hash) = (
            risex_state::reducer_version(),
            alloy::primitives::B256::ZERO,
        );
        rise_store::write(&newest, &reducer, 4153, 105, hash, 0, &state).unwrap();
        assert_eq!(exit_of_once(log.path()).await, ExitCode::FAILURE);
    }

    /// A range whose anchor another state revision wrote is set aside, which is no failure: the pass built what it can.
    #[tokio::test]
    async fn a_once_pass_that_set_a_range_aside_exits_zero() {
        let log = log_with_anchor(|path| {
            let other = "0.0.1+contracts-v0.1.30+state-3";
            rise_store::write(path, other, 4153, 100, Default::default(), 0, &0u64).unwrap();
        });
        assert_eq!(exit_of_once(log.path()).await, ExitCode::SUCCESS);
    }

    /// An idle of 0 lists the log again in a loop with no pause, on one core, and one the clock cannot add to now
    /// (`u64::MAX` seconds) makes `wait` panic: the parser refuses both, and anything over a day, and takes the bounds.
    #[test]
    fn an_idle_of_zero_or_past_a_day_is_refused() {
        let parse =
            |idle| Cli::try_parse_from(["shred-indexer", "index", "--log", "l", "--idle", idle]);
        for refused in ["0", "86401", "18446744073709551615"] {
            assert_eq!(
                parse(refused).unwrap_err().kind(),
                clap::error::ErrorKind::ValueValidation,
                "{refused}"
            );
        }
        assert!(parse("1").is_ok());
        assert!(parse("86400").is_ok());
    }
}
