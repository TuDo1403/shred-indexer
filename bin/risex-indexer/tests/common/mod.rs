//! Shreds and a sealed-block source built from the same blocks, shared by the follow and run tests, and
//! the state, blocks and run options of the run tests.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use rise_engine::{
    host::{Host, HostReport},
    options::DEFAULT_SEALED_QUEUE,
    run::{OnError, RunOptions, RunPaths, run},
};
use rise_log::LogHandle;
use rise_source::{
    Block, BlockSource, SourceError, TxLogs,
    shred::{Shred, StreamItem},
};
use risex_abi::RisexEvents::{DepositedCollateral, OpenMarket_0};
use risex_config::{Emitters, Versions};
use risex_dapp::Risex;
use risex_index::{INDEX_DIR, Index, build::index_pass};
use risex_indexer::{
    glue::{NodeReads, RisexGlue},
    import::{Next, start_or_import},
    monitor::{MONITOR_QUEUE, MonitorOptions, SHARD_QUEUE},
    start::{Start, find_start, locate},
};
use risex_risk::{RING_ID, Risk, RiskReport, RiskWorker, Unit};
use risex_rules::{Cost, Kind, Level, Owner, Rule, Verdict};
use risex_state::state::{Contracts, State};
use tokio::{
    runtime::{Builder, Runtime},
    sync::mpsc,
};

/// What a RISEx run reports.
pub type RunReport = risex_indexer::glue::Report;

pub const START: u64 = 100;
pub const POLL: Duration = Duration::from_millis(10);
pub const TOKEN: Address = Address::repeat_byte(0x70);
pub const ALICE: Address = Address::repeat_byte(0xaa);
pub const CM: Address = Address::repeat_byte(3);
pub const PM: Address = Address::repeat_byte(1);

/// What the snapshot under test says its block's hash is.
pub const SNAPSHOT_HASH: B256 = B256::repeat_byte(0xee);

/// One pass of the index builder over the log in `dir`, in the store `dir/index`, which it opens and closes again.
pub fn build_index(dir: &Path) {
    let index = Index::open(&dir.join(INDEX_DIR)).unwrap();
    index_pass(&index, dir, &AtomicBool::new(false), &mut None, &mut |_| {}).unwrap();
}

/// One registered account and a token with 6 decimals.
pub fn state() -> State {
    let contract = Address::repeat_byte;
    let mut state = State::new(Contracts {
        perps_manager: contract(1),
        orders_manager: contract(2),
        collateral_manager: CM,
        collateral_limit_keeper: Address::repeat_byte(0x9a),
        fee_manager: contract(4),
        funding: contract(5),
        account_registry: contract(6),
        oracle: contract(7),
        stork: contract(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    state
}

/// A deposit of 5 tokens to `receiver`.
pub fn deposit(seed: u8, receiver: Address) -> TxLogs {
    let event = DepositedCollateral {
        payer: receiver,
        receiver,
        token: TOKEN,
        amount: U256::from(5_000_000),
    };
    TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(seed),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: CM,
            data: event.encode_log_data(),
        }],
    }
}

/// `count` blocks from `START`, each with one deposit of 5 tokens to ALICE.
pub fn blocks(count: u8) -> Vec<Block> {
    (0..count)
        .map(|i| Block {
            parent_hash: None,
            number: START + u64::from(i),
            hash: B256::repeat_byte(i + 1),
            timestamp: 1_000 + u64::from(i),
            txs: vec![deposit(i + 1, ALICE)],
        })
        .collect()
}

/// Two blocks, the second opening market 2 on the grid `(5, 6)`.
pub fn blocks_opening_a_market() -> Vec<Block> {
    let mut event = OpenMarket_0 {
        marketId: 2,
        ..Default::default()
    };
    event.perpsConfig.stepSize = 5;
    event.perpsConfig.stepPrice = 6;
    let mut blocks = blocks(2);
    blocks[1].txs = vec![TxLogs {
        tx_index: 0,
        tx_hash: B256::repeat_byte(0x44),
        from: Default::default(),
        first_log_index: 0,
        logs: vec![Log {
            address: PM,
            data: event.encode_log_data(),
        }],
    }];
    blocks
}

/// The endpoint serves the snapshot's chain, errors stop the run, and the collateral manager is tracked.
pub const fn options() -> RunOptions {
    RunOptions {
        chain_id: 4153,
        on_error: OnError::Stop,
        snapshot_every: 0,
        history_every: 0,
        feed_full_every: 0,
        poll: POLL,
        sealed_queue: DEFAULT_SEALED_QUEUE,
        pending_thread: false,
    }
}

/// The collateral manager and the perps manager are tracked.
pub fn tracked() -> Emitters {
    Emitters::parse(&format!(
        "chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\nperps_manager = \"{PM}\""
    ))
    .unwrap()
}

/// [`tracked`] and [`TOKEN`], a collateral token of the `[tokens]` table (which `versions.toml` lists no
/// implementation for).
pub fn tracked_with_token() -> Emitters {
    Emitters::parse(&format!(
        "chain_id = 4153\n[emitters]\ncollateral_manager = \"{CM}\"\nperps_manager = \"{PM}\"\n\
         usdc_e = \"{TOKEN}\"\n[tokens]\n\"{TOKEN}\" = 6"
    ))
    .unwrap()
}

/// The glue of a run that reads the chain through `node`: [`tracked`] contracts, [`no_implementations`], no
/// monitor and no exact settling.
pub fn glue<B>(node: B) -> RisexGlue<B> {
    RisexGlue::new(node, tracked(), no_implementations())
}

/// A rule about the whole state, for a table of a test's own (`RisexGlue::with_rules`).
pub const fn global_rule(
    id: &'static str,
    kind: Kind,
    check: fn(&State, Owner) -> Verdict,
) -> Rule {
    Rule {
        id,
        alert: id,
        level: Level::Global,
        kind,
        cost: Cost::Full,
        alarm: true,
        cites: "",
        check,
    }
}

/// A versions file of one entry from block 0 that lists no implementation: any upgrade of a proxy of ours
/// stops the run.
pub fn no_implementations() -> Versions {
    Versions::parse(
        "[[version]]\nfrom = 0\ncontracts = \"test\"\nreducer = true\n",
        &Emitters::empty(),
    )
    .unwrap()
}

pub fn paths(dir: &Path) -> RunPaths {
    RunPaths {
        out_snapshot: dir.join("out.snap"),
        out: dir.join("run"),
        log: None,
    }
}

/// The snapshot the run starts from, unless a test starts it another way.
pub fn own_snapshot(dir: &Path) -> PathBuf {
    dir.join("in.snap")
}

/// The config [`state`] was imported under: its eleven contracts (`keeper` for the limit keeper, which a test moves)
/// and the collateral `tokens` with their decimals, which an import seeds exactly.
pub fn config(keeper: Address, tokens: &[(Address, u8)]) -> Emitters {
    let contracts = state().contracts();
    let mut text = format!(
        "chain_id = 4153\n[emitters]\nperps_manager = \"{}\"\norders_manager = \"{}\"\n\
         collateral_manager = \"{}\"\ncollateral_limit_keeper = \"{keeper}\"\nfee_manager = \"{}\"\n\
         funding = \"{}\"\naccount_registry = \"{}\"\noracle = \"{}\"\nstork = \"{}\"\n\
         spot_manager = \"{}\"\ntoken_manager = \"{}\"\n[tokens]\n",
        contracts.perps_manager,
        contracts.orders_manager,
        contracts.collateral_manager,
        contracts.fee_manager,
        contracts.funding,
        contracts.account_registry,
        contracts.oracle,
        contracts.stork,
        contracts.spot_manager,
        contracts.token_manager,
    );
    for (token, decimals) in tokens {
        text.push_str(&format!("\"{token}\" = {decimals}\n"));
    }
    Emitters::parse(&text).unwrap()
}

/// The config [`state`] was imported under.
pub fn imported_config() -> Emitters {
    config(state().contracts().collateral_limit_keeper, &[(TOKEN, 6)])
}

/// What `run` does about the disk under `emitters`: the start it finds, the refusal of a state it cannot use, or
/// the chain's import.
pub fn run_start(
    own: Option<&Path>,
    log: Option<&Path>,
    emitters: &Emitters,
    import: bool,
) -> Next {
    start_or_import(locate(own, log, emitters).unwrap(), import)
}

/// The state a test runs from: what `find_start` finds on the disk.
pub fn start_from(own: Option<&Path>, log: Option<&Path>) -> Start {
    find_start(own, log)
        .unwrap()
        .expect("a state to start from")
}

/// The stack of the thread that polls the engine: 8 MiB, what the main thread has, where production polls `run` and
/// `serve`. A test thread has 2 MiB (`RUST_MIN_STACK` sets it for every test at once), which the engine no longer fits
/// in: in a debug build the deepest test, `a_run_started_from_history_ends_equal_to_one_started_from_its_own_snapshot`,
/// needs about 4.4 MB (it passes on 4,456,448 bytes and overflows on 4,325,376), and 113 of the 148 tests of the
/// binaries that poll the engine overflow on 2 MiB. 8 MiB (8,388,608 bytes) leaves about 3.9 MB over that need, so that
/// a change that deepens a run or a service start overflows the test that checks it, and does not abort a whole binary
/// at the limit.
pub const ENGINE_STACK: usize = 8 << 20;

/// Runs `job` on a thread of [`ENGINE_STACK`] bytes that has the name of the test thread (an overflow then names
/// the test), waits for it, and gives its panic to the caller. The caller is blocked meanwhile: a test whose runtime
/// must go on (timers, spawned tasks) is `multi_thread`, and `job` blocks on a handle of it.
pub fn on_engine_stack<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .name(std::thread::current().name().unwrap_or("engine").to_owned())
        .stack_size(ENGINE_STACK)
        .spawn(job)
        .unwrap()
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// The body of a `#[tokio::test(start_paused = true)]`, run as that attribute runs it (one current-thread runtime
/// whose clock starts paused) on [`on_engine_stack`]. `test` is a closure so that the body's future is made, and
/// polled, on the thread of the runtime that runs it: every timer, task and clock the body makes belongs to that
/// runtime, so the paused clock crosses no thread. A `sleep` made on the test thread would be bound to a runtime
/// that never runs.
pub fn paused_test<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    runtime_test(
        || {
            Builder::new_current_thread()
                .enable_all()
                .start_paused(true)
                .build()
                .unwrap()
        },
        test,
    );
}

/// [`paused_test`] for a `#[tokio::test]`: the clock is the real one.
pub fn real_time_test<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    runtime_test(
        || Builder::new_current_thread().enable_all().build().unwrap(),
        test,
    );
}

/// [`paused_test`] for a `#[tokio::test(flavor = "multi_thread", worker_threads = 2)]`: the body is polled on the
/// engine's stack and the workers, which run what it spawns, have the default one.
pub fn threaded_test<F: Future<Output = ()>>(test: impl FnOnce() -> F + Send + 'static) {
    runtime_test(
        || {
            Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .build()
                .unwrap()
        },
        test,
    );
}

fn runtime_test<F: Future<Output = ()>>(
    build: impl FnOnce() -> Runtime + Send + 'static,
    test: impl FnOnce() -> F + Send + 'static,
) {
    on_engine_stack(move || build().block_on(test()));
}

/// Runs from a snapshot at `START - 1` over what `source` serves, which must include that block with
/// [`SNAPSHOT_HASH`]. `shreds` are all delivered up front and the channel is then closed. The event log is
/// written through `log`, when given.
#[allow(clippy::too_many_arguments)]
pub async fn run_from_logged(
    dir: &Path,
    source: impl BlockSource + Send + 'static,
    shreds: Vec<Shred>,
    options: &RunOptions,
    glue: RisexGlue<impl NodeReads + Send + Sync + 'static>,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
) -> eyre::Result<RunReport> {
    let snapshot = own_snapshot(dir);
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        START - 1,
        SNAPSHOT_HASH,
        999,
        &state(),
    )
    .unwrap();
    let start = start_from(Some(&snapshot), None);
    run_started(
        &paths(dir),
        start,
        source,
        shreds,
        options,
        glue,
        stop,
        hurry,
        log,
    )
    .await
}

/// Runs from `start` over what `source` serves, with `shreds` all delivered up front and the channel then
/// closed.
#[allow(clippy::too_many_arguments)]
pub async fn run_started(
    paths: &RunPaths,
    start: Start,
    source: impl BlockSource + Send + 'static,
    shreds: Vec<Shred>,
    options: &RunOptions,
    glue: RisexGlue<impl NodeReads + Send + Sync + 'static>,
    stop: impl Future<Output = ()>,
    hurry: impl Future<Output = ()>,
    log: Option<LogHandle>,
) -> eyre::Result<RunReport> {
    let (tx, rx) = mpsc::channel(256);
    for shred in shreds {
        let recv = Instant::now();
        tx.send(StreamItem::Shred {
            shred,
            recv,
            parsed: recv,
            storage: None,
        })
        .await
        .unwrap();
    }
    drop(tx);
    run(
        paths,
        options,
        start,
        rx,
        source,
        Arc::new(glue),
        stop,
        hurry,
        log,
    )
    .await
}

/// `blocks` and, unless the test put its own there, the snapshot's block.
pub fn with_snapshot_block(mut blocks: Vec<Block>) -> Vec<Block> {
    if !blocks.iter().any(|b| b.number == START - 1) {
        blocks.push(Block {
            parent_hash: None,
            number: START - 1,
            hash: SNAPSHOT_HASH,
            timestamp: 999,
            txs: Vec::new(),
        });
    }
    blocks
}

pub fn log_config(dir: &Path) -> rise_log::WriterConfig {
    rise_log::WriterConfig {
        dir: dir.join("log"),
        meta: rise_log::Meta {
            chain_id: 4153,
            contracts: "v0.1.30".into(),
            tracked: vec![CM, PM],
        },
        segment_blocks: rise_log::DEFAULT_SEGMENT_BLOCKS,
        queue: rise_log::DEFAULT_QUEUE_BLOCKS,
        // Not `DEFAULT_LEVEL`: a test writes a few blocks and wants them quickly.
        level: 3,
    }
}

/// Serves `blocks` and panics on any other: the fetch task dies, and `drive` returns the error.
pub struct PanicsPast(pub Vec<Block>);

impl BlockSource for PanicsPast {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        Ok(self
            .0
            .iter()
            .find(|b| b.number == number)
            .cloned()
            .unwrap_or_else(|| panic!("the source has no block {number}")))
    }
}

/// The shreds of `blocks`, one transaction per shred.
pub fn shreds(blocks: &[Block]) -> Vec<Shred> {
    blocks
        .iter()
        .flat_map(|block| risex_testkit::shreds_of(block, false))
        .collect()
}

/// Serves `blocks` after `latency`, and `NotYetAvailable` past their end.
pub struct VecSource {
    pub blocks: Vec<Block>,
    pub latency: Duration,
}

impl BlockSource for VecSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        tokio::time::sleep(self.latency).await;
        self.blocks
            .iter()
            .find(|b| b.number == number)
            .cloned()
            .ok_or(SourceError::NotYetAvailable(number))
    }
}

/// Serves the blocks up to the number in `open` at once, and `NotYetAvailable` past it.
pub struct GatedSource {
    pub blocks: Vec<Block>,
    pub open: Arc<AtomicU64>,
}

impl BlockSource for GatedSource {
    async fn block(&mut self, number: u64) -> Result<Block, SourceError> {
        self.blocks
            .iter()
            .find(|b| b.number == number && number <= self.open.load(Ordering::Relaxed))
            .cloned()
            .ok_or(SourceError::NotYetAvailable(number))
    }
}

/// Collects what the tracing subscriber writes.
#[derive(Clone, Default)]
pub struct Captured(Arc<Mutex<Vec<u8>>>);

impl Captured {
    pub fn log(&self) -> String {
        String::from_utf8(self.0.lock().unwrap().clone()).unwrap()
    }
}

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Captures this thread's log until the guard is dropped.
pub fn capture() -> (Captured, tracing::subscriber::DefaultGuard) {
    let captured = Captured::default();
    let writer = captured.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || writer.clone())
        .finish();
    (captured, tracing::subscriber::set_default(subscriber))
}

/// The lines of the monitor's `changes.jsonl` in `dir`, parsed.
pub fn lines(dir: &Path) -> Vec<serde_json::Value> {
    std::fs::read_to_string(dir.join("changes.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

/// The sealed state the run wrote.
pub fn written(dir: &Path) -> State {
    rise_store::read::<risex_state::state::State>(
        &dir.join("out.snap"),
        &risex_state::reducer_version(),
    )
    .unwrap()
    .1
}

/// An order book that stores every market on the grid `(5, 6)` and answers after `self.0`.
#[derive(Clone, Copy)]
pub struct SlowBook(pub Duration);

impl NodeReads for SlowBook {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        tokio::time::sleep(self.0).await;
        Ok((5, 6))
    }
}

/// The value of the environment variable `name`, when set.
pub fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// One shard, the wake filter on, batches of one, no output file and no hold. Tests that differ in a queue
/// size, the shard count, the batch or the output file say so with `..monitor_options()`.
pub const fn monitor_options() -> MonitorOptions {
    MonitorOptions {
        shards: 1,
        wake: true,
        queue: MONITOR_QUEUE,
        shard_queue: SHARD_QUEUE,
        batch: 1,
        out: None,
        hold: None,
        shard_hold: None,
        feed: None,
    }
}

/// The monitor started on `d`, as a run's glue starts it.
pub fn start_monitor(options: &MonitorOptions, d: &mut Risex) -> eyre::Result<Host<Risex>> {
    let plugins = options.plugins()?;
    Host::start(plugins.hosted, &plugins.options, d)
}

/// The units that are not healthy, over all shards, by `(user, market)`. Waits for the shard threads to take
/// what the loop has sent them.
pub fn units(host: &mut Host<Risex>) -> Vec<Unit> {
    let mut units: Vec<Unit> = host
        .probe::<Risk, _>(|worker: &RiskWorker| worker.shard().units())
        .into_iter()
        .flatten()
        .collect();
    units.sort_unstable_by_key(|&(user, market, _)| (user, market));
    units
}

/// How many units the shards have checked so far, once they have taken what was sent.
pub fn rechecks(host: &mut Host<Risex>) -> u64 {
    host.probe::<Risk, _>(|worker: &RiskWorker| worker.rechecks())
        .into_iter()
        .sum()
}

/// What the monitor says of itself in a report, beside the host's own.
pub fn risk(report: &HostReport) -> RiskReport {
    serde_json::from_value(serde_json::Value::Object(
        report.figures.clone().into_iter().collect(),
    ))
    .unwrap()
}

/// A transaction that emitted nothing, for a step that changed the state by hand.
pub fn no_logs(tx_index: u32) -> TxLogs {
    TxLogs {
        tx_index,
        tx_hash: B256::ZERO,
        from: Default::default(),
        first_log_index: 0,
        logs: Vec::new(),
    }
}

/// One transaction of `d` that changed the state by hand: noted, and published at once.
pub fn after_tx(
    host: &mut Host<Risex>,
    d: &mut Risex,
    failed: bool,
    at: rise_plugin::At,
    received: Option<Instant>,
) {
    host.note_tx(d, &no_logs(at.tx), failed, at, received);
    host.flush(d);
}

/// The full set of a fresh risk plugin over `state`, for the ring `run`.
pub fn write_full(path: &Path, run: u64, block: u64, state: &State) -> std::io::Result<u64> {
    rise_feed::full::write_full::<Risex, _>(
        path,
        RING_ID,
        run,
        block,
        &mut Risk::new(1, false),
        state,
        &rise_plugin::Keys::all(),
    )
}
