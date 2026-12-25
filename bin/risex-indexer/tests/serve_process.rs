//! The process around the run: one listener that answers `/livez`, `/healthz` and `/metrics` in every phase, the
//! index builder on a thread of its own that a failure cannot end, and the history service whose port answers
//! `503 starting` until it has opened the log.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use rise_engine::{
    drive::DriveTick,
    latency::Histogram,
    phase::Event,
    progress::Progress,
    serve::serve_service,
    service::{Service, ServicePhase},
    status::{HealthLimits, Status, Ticked},
};
use rise_log::{LoggedBlock, Meta, OpenSegment, SEGMENTS_DIR};
use rise_source::shred::StreamStats;
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_api::Limits;
use risex_index::{INDEX_DIR, Index, Table};
use risex_indexer::{
    api::ApiConfig,
    builder::spawn_builder,
    history::{HistoryService, spawn_history},
};
use risex_state::CONTRACTS_TAG;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const CM: Address = Address::repeat_byte(3);
const TOKEN: Address = Address::repeat_byte(0x70);
const ALICE: Address = Address::repeat_byte(0xaa);

/// One request and the whole answer: the status line and the body.
async fn get(addr: SocketAddr, path: &str) -> (String, String) {
    let mut conn = TcpStream::connect(addr).await.unwrap();
    conn.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut text = String::new();
    conn.read_to_string(&mut text).await.unwrap();
    let (head, body) = text.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap().to_owned(), body.to_owned())
}

async fn listening(service: &Arc<Service>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(serve_service(
        listener,
        Arc::clone(service),
        HealthLimits::default(),
        std::future::pending(),
    ));
    addr
}

fn ticked() -> Ticked {
    Ticked {
        at: Instant::now(),
        drive: DriveTick {
            blocks: 10,
            pending_tip: 110,
            next_sealed: 110,
            orderer: rise_order::Stats {
                seals_from_shreds: 5,
                ..Default::default()
            },
            stream_gaps: 0,
            seconds_since_shred: 0,
            receipts_since_shreds: 0,
            applied: Histogram::default(),
            fetch_timeouts: 0,
            fetch_errors: 0,
            stalled_seconds_max: 0,
            seconds_since_sealed: 0,
        },
        sealed_backlog: 0,
        sealed_backlog_max: 0,
        pending_errors: 0,
        figures: Vec::new(),
        critical_dead: None,
    }
}

/// `/livez` is 200 in every phase, so that Kubernetes does not kill a pod that is importing or parked;
/// `/healthz` says which phase it is and is not 200 until the run is following.
#[tokio::test]
async fn livez_answers_in_every_phase_and_healthz_says_which() {
    let service = Arc::new(Service::default());
    let addr = listening(&service).await;
    let parked = ServicePhase::Parked("stopped on a cause at block 7: no user id".into());
    for (phase, code, says) in [
        (ServicePhase::Starting, "503", "starting"),
        (
            ServicePhase::Importing { reimport: None },
            "503",
            "importing the chain's state\n",
        ),
        (
            ServicePhase::Importing {
                reimport: Some("after a stop on a cause".into()),
            },
            "503",
            "importing the chain's state (after a stop on a cause)",
        ),
        (
            ServicePhase::Importing {
                reimport: Some("snapshot of reducer a, this binary is b".into()),
            },
            "503",
            "importing the chain's state (snapshot of reducer a, this binary is b)",
        ),
        (
            parked,
            "503",
            "parked: stopped on a cause at block 7: no user id",
        ),
    ] {
        service.set_phase(phase.clone());
        let (live, body) = get(addr, "/livez").await;
        assert!(live.contains(" 200 "), "{phase:?}: {live}");
        assert!(body.contains("alive"), "{body}");
        let (health, body) = get(addr, "/healthz").await;
        assert!(health.contains(&format!(" {code} ")), "{phase:?}: {health}");
        assert!(body.starts_with(says), "{phase:?}: {body}");
    }

    // Running: the run's own verdict, as today: starting while it catches up, ok once it follows.
    let status = Arc::new(Status::new(Arc::new(StreamStats::default()), CONTRACTS_TAG));
    service.attach(Arc::clone(&status));
    service.set_phase(ServicePhase::Running);
    let (health, body) = get(addr, "/healthz").await;
    assert!(
        health.contains(" 200 ") && body.starts_with("starting"),
        "{health} {body}"
    );
    let progress = Arc::new(Progress::new(0));
    progress.phase().apply(Event::Started);
    progress.phase().apply(Event::Sealed { from_shreds: true });
    status.attach(progress);
    status.tick(ticked());
    let (health, body) = get(addr, "/healthz").await;
    assert!(
        health.contains(" 200 ") && body == "ok\n",
        "{health} {body}"
    );
    let (live, _) = get(addr, "/livez").await;
    assert!(live.contains(" 200 "));
}

/// The metrics say the phase: importing and parked are 1 in their phases and 0 in the others, and the
/// re-imports and the index's passes are counted.
#[tokio::test]
async fn metrics_say_the_phase_and_count_what_the_process_did() {
    let service = Arc::new(Service::default());
    let addr = listening(&service).await;
    let value = |text: &str, name: &str| -> u64 {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{name} ")))
            .unwrap_or_else(|| panic!("{name} is not there"))
            .parse()
            .unwrap()
    };
    let (_, text) = get(addr, "/metrics").await;
    for name in [
        "shred_indexer_parked",
        "shred_indexer_importing",
        "shred_indexer_reimports_total",
    ] {
        assert_eq!(value(&text, name), 0, "{name}");
    }
    // No builder runs in this process: it publishes none of the index's figures.
    assert!(!text.contains("shred_indexer_index_"), "{text}");
    service.index_runs();
    let (_, text) = get(addr, "/metrics").await;
    for name in [
        "shred_indexer_index_passes_total",
        "shred_indexer_index_failures_total",
        "shred_indexer_index_covered_block",
    ] {
        assert_eq!(value(&text, name), 0, "{name}");
    }
    service.set_phase(ServicePhase::Importing {
        reimport: Some("after a stop on a cause".into()),
    });
    let (_, text) = get(addr, "/metrics").await;
    assert_eq!(value(&text, "shred_indexer_importing"), 1);
    service.set_phase(ServicePhase::Parked("x".into()));
    let (_, text) = get(addr, "/metrics").await;
    assert_eq!(value(&text, "shred_indexer_parked"), 1);
    assert_eq!(value(&text, "shred_indexer_importing"), 0);
}

/// The build-info metric names the contracts before any run has a status: through an import, and for a service
/// that parks at its start.
#[tokio::test]
async fn the_build_info_names_the_contracts_before_a_run_attaches() {
    let service = Arc::new(Service::new("v0.1.31"));
    let addr = listening(&service).await;
    service.set_phase(ServicePhase::Importing { reimport: None });
    let (_, text) = get(addr, "/metrics").await;
    assert!(text.contains("contracts_tag=\"v0.1.31\"} 1"), "{text}");
}

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

fn logged(number: u64) -> LoggedBlock {
    let data = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(number * 1_000),
    }
    .encode_log_data();
    let block = Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x40),
            from: ALICE,
            first_log_index: 0,
            logs: vec![Log { address: CM, data }],
        }],
    };
    LoggedBlock::from_block(&block, &meta().tracked)
}

/// Seals blocks `first..=last` as a segment of the log in `dir`.
fn seal(dir: &std::path::Path, first: u64, last: u64) {
    let mut open = OpenSegment::open(dir, &meta()).unwrap();
    for number in first..=last {
        open.append(&logged(number)).unwrap();
    }
    open.seal(3).unwrap();
}

/// Waits up to ten seconds for `ready`.
fn wait_for(what: &str, mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(10);
    while !ready() {
        assert!(Instant::now() < until, "{what} did not happen");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// The builder is a thread of the process: a segment sealed while the process serves is indexed, and what it did
/// is counted. The 100 ms before the first two checks is the time the thread has to look at the empty directory, and
/// nothing here tells that it has: a thread that starts later leaves "nothing created, no pass" unproven by this test
/// (`builder::tests::a_standing_builder_makes_no_pass_and_no_store_until_the_log_is_open` proves it, by waiting for
/// the thread's own line). The rest is waited for, and holds whenever the thread runs.
#[test]
fn the_builder_indexes_a_segment_sealed_while_serving() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(Service::default());
    assert!(!service.figures().index_runs);
    let builder = spawn_builder(
        dir.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    assert!(service.figures().index_runs, "its figures are published");
    // Nothing to index yet, and nothing created: the data directory is still empty to a start.
    std::thread::sleep(Duration::from_millis(100));
    assert!(!dir.path().join(INDEX_DIR).exists());
    assert_eq!(service.figures().index_passes, 0);

    seal(dir.path(), 101, 110);
    // The covered block moves as the event pass indexes the range, before the pass ends and is counted.
    wait_for("the first pass", || {
        let figures = service.figures();
        figures.index_covered_block == 110 && figures.index_passes >= 1
    });
    assert_eq!(service.figures().index_failures, 0);
    seal(dir.path(), 111, 120);
    wait_for("the second segment", || {
        service.figures().index_covered_block == 120
    });
    builder.stop_within(Duration::from_secs(10));
    let index = Index::open_read_only(&dir.path().join(INDEX_DIR)).unwrap();
    assert_eq!(index.coverage(Table::Txh).unwrap(), [(101, 120)]);
}

/// A builder that cannot work (its store cannot be opened) counts the failure, tries again at the next pass, and
/// does the work when it can: nothing it does ends the process.
#[test]
fn a_builder_failure_is_counted_and_retried() {
    let dir = tempfile::tempdir().unwrap();
    seal(dir.path(), 101, 110);
    // A file where the store's directory belongs.
    std::fs::write(dir.path().join(INDEX_DIR), "in the way").unwrap();
    let service = Arc::new(Service::default());
    let builder = spawn_builder(
        dir.path().to_owned(),
        Duration::from_millis(20),
        Arc::clone(&service),
    )
    .unwrap();
    wait_for("a counted failure", || {
        service.figures().index_failures >= 2
    });
    assert_eq!(service.figures().index_passes, 0);
    std::fs::remove_file(dir.path().join(INDEX_DIR)).unwrap();
    wait_for("a pass after the fault is gone", || {
        service.figures().index_covered_block == 110
    });
    builder.stop_within(Duration::from_secs(10));
}

/// Seals blocks 101 to 110 into `dir` with an anchor at 100, and builds the index over them: a log the history service
/// can open.
fn indexed_log(dir: &std::path::Path) {
    seal(dir, 101, 110);
    let mut state = risex_state::state::State::new(risex_state::state::Contracts {
        perps_manager: Address::repeat_byte(1),
        orders_manager: Address::repeat_byte(2),
        collateral_manager: CM,
        collateral_limit_keeper: Address::repeat_byte(0x9a),
        fee_manager: Address::repeat_byte(4),
        funding: Address::repeat_byte(5),
        account_registry: Address::repeat_byte(6),
        oracle: Address::repeat_byte(7),
        stork: Address::repeat_byte(8),
        spot_manager: Address::repeat_byte(0x5a),
        token_manager: Address::repeat_byte(0x5b),
    });
    state.register(ALICE, 9);
    let snap = dir.join("start.snap");
    rise_store::write(
        &snap,
        &risex_state::reducer_version(),
        4153,
        100,
        B256::repeat_byte(100),
        1_100,
        &state,
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir, &snap).unwrap();
    let index = Index::open(&dir.join(INDEX_DIR)).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    risex_index::build::index_pass(&index, dir, &stop, &mut None, &mut |_| {}).unwrap();
}

/// The history service on `dir`, refreshing every 50 ms.
async fn history_on(dir: &std::path::Path, service: &Arc<Service>) -> (SocketAddr, HistoryService) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let history = spawn_history(
        listener,
        dir.to_owned(),
        Limits::default(),
        ApiConfig {
            refresh: Duration::from_millis(50),
            ..ApiConfig::default()
        },
        Arc::clone(service),
    );
    (addr, history)
}

/// The history service's port answers `503 starting` until the index it reads exists, then serves; its figure says
/// 0 for the first and 1 for the second, and a process without the service says nothing of it.
#[tokio::test(flavor = "multi_thread")]
async fn the_history_port_says_starting_until_the_index_exists() {
    let dir = tempfile::tempdir().unwrap();
    let service = Arc::new(Service::default());
    assert_eq!(service.figures().history_serving, None);
    let (addr, history) = history_on(dir.path(), &service).await;
    let (status, body) = get(addr, "/v1/status").await;
    assert!(status.contains(" 503 "), "{status}");
    assert!(body.starts_with("starting"), "{body}");
    assert_eq!(service.figures().history_serving, Some(0));

    // The index is made (by the builder, in the process), and the service opens it.
    indexed_log(dir.path());
    let until = Instant::now() + Duration::from_secs(10);
    loop {
        let (status, body) = get(addr, "/v1/status").await;
        if status.contains(" 200 ") {
            assert!(body.contains('{'), "{body}");
            break;
        }
        assert!(Instant::now() < until, "still {status}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(service.figures().history_serving, Some(1));
    history.stop(Duration::from_secs(10)).await;
}

/// A refresh that fails is counted, and the service goes on answering from the set it has: the log's index is taken
/// from under a serving service.
#[tokio::test(flavor = "multi_thread")]
async fn a_failed_refresh_is_counted_and_the_last_set_goes_on_answering() {
    let dir = tempfile::tempdir().unwrap();
    indexed_log(dir.path());
    let service = Arc::new(Service::default());
    let (addr, history) = history_on(dir.path(), &service).await;
    let until = Instant::now() + Duration::from_secs(10);
    while !get(addr, "/v1/status").await.0.contains(" 200 ") {
        assert!(Instant::now() < until, "the service did not open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(service.figures().history_refresh_failures, 0);
    std::fs::remove_dir_all(dir.path().join(INDEX_DIR)).unwrap();
    while service.figures().history_refresh_failures == 0 {
        assert!(Instant::now() < until, "no refresh failed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(service.figures().history_serving, Some(1));
    let (status, _) = get(addr, "/v1/status").await;
    assert!(status.contains(" 200 "), "{status}");
    history.stop(Duration::from_secs(10)).await;
}

/// A sealed segment whose body is damaged after it was indexed: the service goes on serving (a refresh reads the
/// segment's head only, so nothing else notices), and each request that reads the segment is `500 internal` and is
/// counted, once, in the series and in `/v1/status`. A request the caller got wrong, which reads nothing, is not.
#[tokio::test(flavor = "multi_thread")]
async fn a_request_over_a_damaged_segment_is_a_counted_internal_error() {
    let dir = tempfile::tempdir().unwrap();
    indexed_log(dir.path());
    let service = Arc::new(Service::default());
    let (addr, history) = history_on(dir.path(), &service).await;
    let until = Instant::now() + Duration::from_secs(10);
    while !get(addr, "/v1/status").await.0.contains(" 200 ") {
        assert!(Instant::now() < until, "the service did not open");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let segment = std::fs::read_dir(dir.path().join(SEGMENTS_DIR))
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_string_lossy().contains("101-110"))
        .unwrap();
    let mut bytes = std::fs::read(&segment).unwrap();
    *bytes.last_mut().unwrap() ^= 0xff;
    std::fs::write(&segment, bytes).unwrap();

    assert!(get(addr, "/v1/accounts/x/txs").await.0.contains(" 400 "));
    assert_eq!(service.figures().history_internal_errors, 0);
    for counted in 1..=2 {
        let (status, body) = get(addr, "/v1/accounts/9/txs").await;
        assert!(status.contains(" 500 "), "{status}: {body}");
        assert!(body.contains("\"error\":\"internal\""), "{body}");
        assert_eq!(service.figures().history_internal_errors, counted);
    }
    assert_eq!(service.figures().history_serving, Some(1));
    // The series and `/v1/status` are one figure: the read layer's own count.
    let (_, status) = get(addr, "/v1/status").await;
    assert!(status.contains("\"errors.internal\":2"), "{status}");
    history.stop(Duration::from_secs(10)).await;
}

/// While the index is a directory and not yet a store (what a look finds while the builder is creating one, here made
/// by hand), the history service looks every half second and opens nothing: the log is open within half a second of
/// the store appearing. A service that had tried to open the log in the meantime would be in a wait that doubled (the
/// opens at 0, 0.5, 1.5 and 3.5 s, and the next at 7.5 s), and would answer `503 starting` for seconds more.
#[tokio::test(flavor = "current_thread")]
async fn the_history_service_waits_for_the_index_to_be_a_store() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join(INDEX_DIR)).unwrap();
    std::fs::create_dir_all(dir.path().join(SEGMENTS_DIR)).unwrap();
    let (addr, history) = history_on(dir.path(), &Arc::new(Service::default())).await;
    tokio::time::sleep(Duration::from_millis(3_600)).await;
    let (_, body) = get(addr, "/v1/status").await;
    assert!(body.starts_with("starting"), "{body}");
    let _index = Index::open(&dir.path().join(INDEX_DIR)).unwrap();
    let until = Instant::now() + Duration::from_millis(2_500);
    loop {
        let (status, body) = get(addr, "/v1/status").await;
        if !body.starts_with("starting") {
            break;
        }
        assert!(Instant::now() < until, "still {status}: {body}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    history.stop(Duration::from_secs(5)).await;
}
