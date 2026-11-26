//! The `bootstrap` command: the whole reducer state read out of raw storage at one block, written as a
//! snapshot (`docs/audit/bootstrap-fields.md`). The import itself is `risex-import`.

use std::{path::PathBuf, time::Instant};

use alloy::{eips::BlockId, primitives::Address};
use eyre::WrapErr;
use rise_source::{BlockSource, RpcSource};
use risex_config::Versions;
pub use risex_import::state::{BootstrapCtx, ImportReport, import_state};
use risex_import::{
    guard::check_import_block,
    import::{ImportCtx, Route},
    state::{Patient, read_relayers},
};

use crate::ctx::{ChainArgs, VerifyCtx};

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
    #[arg(long, default_value = "config/versions.toml")]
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
/// [`ImportReport`] as JSON. `Ok(false)` when the report [`ImportReport::failed`].
pub async fn run(args: BootstrapArgs) -> eyre::Result<bool> {
    let (emitters, roots, layout) = args.chain.load()?;
    let token_decimals = emitters.token_decimals();
    let contracts = VerifyCtx::new(&roots, &layout, &emitters, &token_decimals)?.contracts;
    let tokens: Vec<(Address, u8)> = token_decimals.iter().map(|(t, d)| (*t, *d)).collect();
    let balance_slots = emitters.token_balance_slots();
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
    let ctx = BootstrapCtx {
        import: ImportCtx {
            roots: &roots,
            layout: &layout,
            orders_manager: contracts.orders_manager,
            perps_manager: contracts.perps_manager,
            account_registry: contracts.account_registry,
        },
        contracts,
        tokens: &tokens,
        balance_slots: &balance_slots,
        relayers: &relayers,
    };
    check_import_block(&mut storage, (&emitters, &versions, &layout), args.block)?;
    let (state, mut report) = import_state(&mut storage, &ctx)?;
    report.requests = storage.requests();
    report.seconds = started.elapsed().as_secs();
    rise_store::write(
        &args.out,
        &risex_state::reducer_version(),
        emitters.chain_id(),
        args.block,
        header.hash,
        header.timestamp,
        &state,
    )?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(!report.failed())
}
