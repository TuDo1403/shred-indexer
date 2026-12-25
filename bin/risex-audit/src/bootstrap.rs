//! The `bootstrap` command: the whole reducer state read out of raw storage at one block, written as a
//! snapshot (`docs/audit/bootstrap-fields.md`). The import itself is `risex-import`.

use std::{
    path::{Path, PathBuf},
    time::Instant,
};

use alloy::{eips::BlockId, primitives::B256};
use eyre::WrapErr;
use rise_source::{BlockSource, RpcSource};
use risex_config::{DEFAULT_VERSIONS, Versions};
pub use risex_import::state::{BootstrapCtx, ImportReport, import_state};
use risex_import::{
    import::Route,
    state::{Patient, check_and_import_state, read_relayers},
};
use risex_state::state::State;

use crate::ctx::ChainArgs;

/// Arguments of the `bootstrap` command.
#[derive(Debug, clap::Args)]
pub struct BootstrapArgs {
    /// The tracked contracts, the storage files and the node to read from.
    #[command(flatten)]
    pub chain: ChainArgs,
    /// Block whose end state is read.
    #[arg(long)]
    pub block: u64,
    /// File of addresses, one per line, that may hold a relayer fee tier.
    #[arg(long)]
    pub relayers: Option<PathBuf>,
    /// The contract versions file: a block it does not list, or one whose proxies run an implementation it does
    /// not list, is refused.
    #[arg(long, default_value = DEFAULT_VERSIONS)]
    pub versions: PathBuf,
    /// Where the snapshot is written.
    #[arg(long)]
    pub out: PathBuf,
    /// Read storage by `eth_getStorageAt` batches only: the route before the `eth_call` override, kept to
    /// compare the two (the snapshots must not differ) and for a node that has no overrides.
    #[arg(long)]
    pub http_batches: bool,
}

/// Runs the `bootstrap` command: imports the state at one block, writes it as a snapshot and prints the
/// [`ImportReport`] as JSON. `Ok(false)`, and no snapshot, when the report [`ImportReport::failed`].
pub async fn run(args: BootstrapArgs) -> eyre::Result<bool> {
    // First: the import takes minutes, and a service may be writing `--out` meanwhile (`operations.md` points it at
    // the service's own snapshot).
    let _lock = rise_store::lock_snapshot(&args.out)?;
    let (emitters, roots, layout) = args.chain.load()?;
    let relayers = match &args.relayers {
        Some(path) => read_relayers(path)?,
        None => Vec::new(),
    };
    let header = RpcSource::new(args.chain.rpc.clone())
        .block(args.block)
        .await
        .wrap_err_with(|| format!("header of block {}", args.block))?;

    let started = Instant::now();
    let versions = Versions::load(&args.versions, &emitters)?;
    let route = if args.http_batches {
        Route::Batches
    } else {
        Route::Override
    };
    let mut storage =
        Patient::new(args.chain.rpc, BlockId::hash_canonical(header.hash)).with_route(route);
    let (state, mut report) = check_and_import_state(
        &mut storage,
        &emitters,
        &versions,
        (&roots, &layout),
        &relayers,
        args.block,
    )?;
    report.requests = storage.requests();
    report.seconds = started.elapsed().as_secs();
    write_if_passed(
        &report,
        &state,
        &args.out,
        emitters.chain_id(),
        args.block,
        header.hash,
        header.timestamp,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(!report.failed())
}

/// Writes `state` to `out` as the snapshot of `(chain id, block, hash, timestamp)` only if the import passed: the state
/// of one that failed lacks a book, and a file left by a command that exited 1 can still be started from by a caller
/// that ignored the exit. Apart from `run` so that a test can give it a failed report, which only a node gives `run`.
fn write_if_passed(
    report: &ImportReport,
    state: &State,
    out: &Path,
    chain_id: u64,
    block: u64,
    hash: B256,
    timestamp: u64,
) -> eyre::Result<()> {
    if report.failed() {
        return Ok(());
    }
    rise_store::write(
        out,
        &risex_state::reducer_version(),
        chain_id,
        block,
        hash,
        timestamp,
        state,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use alloy::primitives::{Address, B256};
    use risex_state::state::{Contracts, State};

    use super::{ImportReport, write_if_passed};

    #[test]
    fn a_failed_import_writes_no_snapshot_and_a_passed_one_does() -> eyre::Result<()> {
        let c = Address::repeat_byte;
        let state = State::new(Contracts {
            perps_manager: c(1),
            orders_manager: c(2),
            collateral_manager: c(3),
            collateral_limit_keeper: c(9),
            fee_manager: c(4),
            funding: c(5),
            account_registry: c(6),
            oracle: c(7),
            stork: c(8),
            spot_manager: Address::repeat_byte(0x5a),
            token_manager: Address::repeat_byte(0x5b),
        });
        let dir = tempfile::tempdir()?;
        let out = dir.path().join("out.snap");
        let write = |report: &ImportReport| {
            write_if_passed(report, &state, &out, 1, 2, B256::repeat_byte(3), 4)
        };
        let failed = ImportReport {
            books_failed: vec![(7, "no grid".to_owned())],
            ..ImportReport::default()
        };
        // The directory holds only what the test put there: no snapshot, and no temporary file of a write begun.
        let files = || -> eyre::Result<Vec<_>> {
            Ok(std::fs::read_dir(dir.path())?
                .map(|entry| entry.map(|e| e.file_name()))
                .collect::<Result<_, _>>()?)
        };
        write(&failed)?;
        assert!(files()?.is_empty(), "a failed import left {:?}", files()?);
        write(&ImportReport::default())?;
        assert_eq!(files()?, ["out.snap"]);
        Ok(())
    }
}
