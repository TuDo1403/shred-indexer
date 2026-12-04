//! The account history service through a real socket: each endpoint's JSON, each error code, the routes
//! against `openapi.json`, and the operations listener's hostile-client protections on this listener too.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use alloy::{
    primitives::{Address, B256, Log, U256},
    sol_types::SolEvent,
};
use clap::Parser;
use rise_engine::serve::READ_TIMEOUT;
use rise_log::{LoggedBlock, Meta, OpenSegment, write_segment};
use rise_source::{Block, TxLogs};
use risex_abi::RisexEvents::DepositedCollateral;
use risex_api::{Limits, Source};
use risex_indexer::api::{ApiArgs, ApiConfig, OPENAPI, ROUTES, serve_api};
use risex_state::state::{Contracts, State};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

const CM: Address = Address::repeat_byte(3);
const TOKEN: Address = Address::repeat_byte(0x70);
const ALICE: Address = Address::repeat_byte(0xaa);

fn meta() -> Meta {
    Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked: vec![CM],
    }
}

fn deposit_log(amount: u64) -> Log {
    let data = DepositedCollateral {
        payer: ALICE,
        receiver: ALICE,
        token: TOKEN,
        amount: U256::from(amount),
    }
    .encode_log_data();
    Log { address: CM, data }
}

fn tx_hash(number: u64, tx: u32) -> B256 {
    let mut h = [0x11u8; 32];
    h[..8].copy_from_slice(&number.to_be_bytes());
    h[8..12].copy_from_slice(&tx.to_be_bytes());
    B256::new(h)
}

fn amount(number: u64, tx: u32) -> u64 {
    number * 1_000 + u64::from(tx) + 1
}

fn logged(number: u64) -> LoggedBlock {
    let block = Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: [0, 2]
            .into_iter()
            .map(|tx| TxLogs {
                tx_index: tx,
                tx_hash: tx_hash(number, tx),
                from: ALICE,
                first_log_index: 0,
                logs: vec![deposit_log(amount(number, tx))],
            })
            .collect(),
    };
    LoggedBlock::from_block(&block, &meta().tracked)
}

/// Sealed 101 to 110 and 111 to 120, open 121 to 125, an anchor at 100 with ALICE as user 9, the index built.
fn log_dir() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (first, last) in [(101, 110), (111, 120)] {
        let blocks: Vec<_> = (first..=last).map(logged).collect();
        write_segment(dir.path(), &meta(), &blocks, 3).unwrap();
    }
    let mut open = OpenSegment::open(dir.path(), &meta()).unwrap();
    for n in 121..=125 {
        open.append(&logged(n)).unwrap();
    }
    drop(open);
    let mut state = State::new(Contracts {
        perps_manager: Address::repeat_byte(1),
        orders_manager: Address::repeat_byte(2),
        collateral_manager: CM,
        collateral_limit_keeper: Address::repeat_byte(0x9a),
        fee_manager: Address::repeat_byte(4),
        funding: Address::repeat_byte(5),
        account_registry: Address::repeat_byte(6),
        oracle: Address::repeat_byte(7),
        stork: Address::repeat_byte(8),
    });
    state.register(ALICE, 9);
    state.set_token_decimals(TOKEN, 6);
    let path = dir.path().join("start.snap");
    let b = logged(100);
    rise_store::write(
        &path,
        &risex_state::reducer_version(),
        4153,
        100,
        b.hash,
        b.timestamp,
        &state,
    )
    .unwrap();
    rise_history::add_anchor::<risex_dapp::Risex>(dir.path(), &path).unwrap();
    common::build_index(dir.path());
    dir
}

/// A service on a free port over a fresh log directory.
struct Service {
    addr: SocketAddr,
    source: Arc<Source>,
    _dir: tempfile::TempDir,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    task: tokio::task::JoinHandle<()>,
}

impl Service {
    async fn start(limits: Limits, config: ApiConfig) -> Self {
        let dir = log_dir();
        let source = Arc::new(Source::open(dir.path(), limits).unwrap());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_api(listener, Arc::clone(&source), config, async {
            let _ = stopped.await;
        }));
        Self {
            addr,
            source,
            _dir: dir,
            stop: Some(stop),
            task,
        }
    }

    async fn default() -> Self {
        Self::start(Limits::default(), ApiConfig::default()).await
    }

    async fn get(&self, target: &str) -> Reply {
        raw(
            self.addr,
            &format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n"),
        )
        .await
    }
}

/// What a client got back.
struct Reply {
    code: u16,
    head: String,
    body: String,
}

impl Reply {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or_else(|e| panic!("{e}: {}", self.body))
    }
}

/// Sends `request` and parses what the server answers before it closes.
async fn raw(addr: SocketAddr, request: &str) -> Reply {
    let text = ask(addr, request).await;
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let code = head
        .split(' ')
        .nth(1)
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    Reply {
        code,
        head: head.to_owned(),
        body: body.to_owned(),
    }
}

async fn ask(addr: SocketAddr, request: &str) -> String {
    let mut conn = TcpStream::connect(addr).await.unwrap();
    conn.write_all(request.as_bytes()).await.unwrap();
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), conn.read_to_end(&mut answer)).await;
    String::from_utf8_lossy(&answer).into_owned()
}

fn hex(bytes: &[u8]) -> String {
    format!(
        "0x{}",
        bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
    )
}

#[tokio::test]
async fn a_transaction_is_exactly_this_json() {
    let s = Service::default().await;
    let reply = s.get(&format!("/v1/txs/{:#x}", tx_hash(110, 0))).await;
    assert_eq!(reply.code, 200, "{}", reply.body);
    assert!(
        reply.head.contains("Content-Type: application/json"),
        "{}",
        reply.head
    );
    let log = deposit_log(amount(110, 0));
    assert_eq!(
        reply.json(),
        json!({
            "block": 110, "tx_index": 0, "timestamp": 1_110,
            "hash": format!("{:#x}", tx_hash(110, 0)), "from": format!("{ALICE:#x}"),
            "logs": [{
                "log_index": 0, "address": format!("{CM:#x}"), "name": "DepositedCollateral",
                "fields": {
                    "payer": format!("{ALICE:#x}"), "receiver": format!("{ALICE:#x}"),
                    "token": format!("{TOKEN:#x}"), "amount": amount(110, 0).to_string(),
                },
                "topics": log.data.topics().iter().map(|t| format!("{t:#x}")).collect::<Vec<_>>(),
                "data": hex(&log.data.data),
            }],
        })
    );
}

#[tokio::test]
async fn an_accounts_page_its_state_and_the_status_answer() {
    let s = Service::default().await;
    let page = s.get("/v1/accounts/9/txs?limit=2").await;
    assert_eq!(page.code, 200, "{}", page.body);
    let page = page.json();
    let ids: Vec<(u64, u64)> = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| {
            (
                t["block"].as_u64().unwrap(),
                t["tx_index"].as_u64().unwrap(),
            )
        })
        .collect();
    assert_eq!(ids, vec![(125, 2), (125, 0)]);
    assert_eq!(page["next"], json!("125:0"));
    assert_eq!(page["as_of"], json!({"block": 125}));
    assert_eq!(page["covered"], json!([[101, 125]]));
    assert_eq!(page["gaps"], json!([]));
    assert_eq!(
        (page["limit"].clone(), page["limit_clamped"].clone()),
        (json!(2), json!(false))
    );

    // By address, oldest first, from the cursor of the first page.
    let by_address = s
        .get(&format!(
            "/v1/accounts/{ALICE:#x}/txs?limit=1&order=asc&cursor=101:0"
        ))
        .await
        .json();
    assert_eq!(by_address["items"][0]["block"], json!(101));
    assert_eq!(by_address["items"][0]["tx_index"], json!(2));

    let state = s.get("/v1/state/accounts/9?block=110").await;
    assert_eq!(state.code, 200, "{}", state.body);
    let state = state.json();
    assert_eq!(state["as_of"], json!({"block": 110, "tx": null}));
    assert_eq!(state["user"], json!(9));
    assert!(state["view"]["stored"].is_string());
    let mid = s.get("/v1/state/accounts/9?block=110&tx=0").await.json();
    assert_eq!(mid["as_of"], json!({"block": 110, "tx": 0}));

    let status = s.get("/v1/status").await;
    assert_eq!(status.code, 200);
    let status = status.json();
    assert_eq!(status["head"], json!(125));
    assert_eq!(status["counts"]["requests.account_txs"], json!(2));

    let health = s.get("/healthz").await;
    assert!(health.code == 200 && health.body == "ok\n");
}

#[tokio::test]
async fn every_error_code_has_its_status_and_body() {
    let s = Service::start(
        Limits {
            heavy_concurrency: 1,
            ..Limits::default()
        },
        ApiConfig::default(),
    )
    .await;
    let bad = s.get("/v1/accounts/9/txs?cursor=nonsense").await;
    assert_eq!(bad.code, 400);
    assert_eq!(bad.json()["error"], json!("bad_request"));

    let not_covered = s.get("/v1/accounts/9/txs?cursor=50:0").await;
    assert_eq!(not_covered.code, 404);
    assert_eq!(
        not_covered.json(),
        json!({"error": "not_covered", "message": not_covered.json()["message"].clone(),
               "block": 50, "covered": [[101, 125]]})
    );
    let state = s.get("/v1/state/accounts/9?block=5").await;
    assert_eq!(
        (state.code, state.json()["error"].clone()),
        (404, json!("not_covered"))
    );

    let not_found = s
        .get(&format!("/v1/txs/{:#x}", B256::repeat_byte(0x42)))
        .await;
    assert_eq!(not_found.code, 404);
    let body = not_found.json();
    assert_eq!(
        (body["error"].clone(), body["covered"].clone()),
        (json!("not_found"), json!([[101, 125]]))
    );
    let nobody = s
        .get("/v1/accounts/0xdddddddddddddddddddddddddddddddddddddddd/txs")
        .await;
    assert_eq!(nobody.code, 404);
    assert_eq!(nobody.json()["pending"], json!(0));

    // Every permit out: a replay is busy, and told when to come back. Block 125 is in the open segment,
    // which no index covers; block 110 is read from the index and needs no permit.
    let held = s.source.try_heavy().unwrap();
    let busy = s.get("/v1/state/accounts/9?block=125").await;
    assert_eq!(busy.code, 503);
    assert!(busy.head.contains("Retry-After: 1"), "{}", busy.head);
    assert_eq!(busy.json()["error"], json!("busy"));
    assert_eq!(s.get("/v1/state/accounts/9?block=110").await.code, 200);
    drop(held);
    assert_eq!(s.get("/v1/state/accounts/9?block=125").await.code, 200);
}

#[tokio::test]
async fn a_request_over_its_time_is_504() {
    let s = Service::start(
        Limits {
            request_timeout: Duration::ZERO,
            ..Limits::default()
        },
        ApiConfig::default(),
    )
    .await;
    let reply = s.get("/v1/accounts/9/txs?order=asc&limit=5").await;
    assert_eq!(reply.code, 504, "{}", reply.body);
    assert_eq!(reply.json()["error"], json!("timeout"));
}

/// The caller gives up on the read, which goes on and ends in `Timeout` itself: one request, one count.
#[tokio::test]
async fn a_request_that_ran_out_of_time_is_counted_once() {
    let s = Service::start(
        Limits {
            request_timeout: Duration::ZERO,
            ..Limits::default()
        },
        ApiConfig::default(),
    )
    .await;
    assert_eq!(s.get("/v1/accounts/9/txs").await.code, 504);
    // The read counts its request when it ends, after the reply; wait for that.
    for _ in 0..500 {
        let counts = s.source.status().unwrap().counts;
        if counts.contains_key("requests.account_txs") {
            assert_eq!(counts["errors.timeout"], 1, "{counts:?}");
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the read never ended");
}

#[tokio::test]
async fn a_malformed_id_cursor_range_or_query_is_400() {
    let s = Service::default().await;
    let long = "9".repeat(11);
    let targets = [
        "/v1/accounts/zz/txs".to_owned(),
        "/v1/accounts/0x12/txs".to_owned(),
        "/v1/accounts/-1/txs".to_owned(),
        "/v1/accounts/0/txs".to_owned(),
        format!("/v1/accounts/{long}/txs"),
        "/v1/accounts/9/txs?cursor=1".to_owned(),
        "/v1/accounts/9/txs?cursor=1:2:3".to_owned(),
        "/v1/accounts/9/txs?cursor=a:b".to_owned(),
        "/v1/accounts/9/txs?cursor=1:70000".to_owned(),
        "/v1/accounts/9/txs?limit=x".to_owned(),
        "/v1/accounts/9/txs?limit=0".to_owned(),
        "/v1/accounts/9/txs?order=up".to_owned(),
        "/v1/accounts/9/txs?from_block=x".to_owned(),
        "/v1/accounts/9/txs?from_block=20&to_block=10".to_owned(),
        "/v1/accounts/9/txs?surprise=1".to_owned(),
        "/v1/accounts/9/txs?limit=1&limit=2".to_owned(),
        "/v1/txs/0x1234".to_owned(),
        format!("/v1/txs/{}", "zz".repeat(32)),
        format!("/v1/txs/{}", "ab".repeat(32)),
        "/v1/state/accounts/9".to_owned(),
        "/v1/state/accounts/9?block=x".to_owned(),
        "/v1/state/accounts/9?block=110&tx=-1".to_owned(),
        "/v1/state/accounts/9?block=110&tx=99999999999".to_owned(),
    ];
    for target in targets {
        let reply = s.get(&target).await;
        assert_eq!(reply.code, 400, "{target}: {}", reply.body);
        assert_eq!(reply.json()["error"], json!("bad_request"), "{target}");
    }
    let status = s.get("/v1/status").await.json();
    assert!(status["counts"]["errors.bad_request"].as_u64().unwrap() >= 20);
}

#[tokio::test]
async fn a_limit_above_the_maximum_is_clamped_and_said() {
    let s = Service::start(
        Limits {
            page_max: 5,
            ..Limits::default()
        },
        ApiConfig::default(),
    )
    .await;
    let page = s.get("/v1/accounts/9/txs?limit=1000").await.json();
    assert_eq!(page["items"].as_array().unwrap().len(), 5);
    assert_eq!(
        (page["limit"].clone(), page["limit_clamped"].clone()),
        (json!(5), json!(true))
    );
}

/// `openapi.json` and [`ROUTES`] name the same paths, and each is a `GET`. `ROUTES` is a list kept beside the router's
/// `match` and read by no code but this test, and the `match` cannot be enumerated: a path added to it alone is served
/// and undocumented with this test green.
#[test]
fn openapi_json_and_the_routes_list_name_the_same_paths_and_each_is_a_get() {
    let spec: Value = serde_json::from_str(OPENAPI).unwrap();
    let mut documented: Vec<&str> = spec["paths"]
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    let mut served: Vec<&str> = ROUTES.to_vec();
    documented.sort_unstable();
    served.sort_unstable();
    assert_eq!(documented, served);
    // Each is a GET and nothing else.
    for (path, item) in spec["paths"].as_object().unwrap() {
        let methods: Vec<&String> = item.as_object().unwrap().keys().collect();
        assert_eq!(methods, vec!["get"], "{path}");
    }
}

#[tokio::test]
async fn openapi_json_is_served_as_is_and_other_paths_and_methods_are_refused() {
    let s = Service::default().await;
    let spec = s.get("/openapi.json").await;
    assert_eq!(spec.code, 200);
    assert_eq!(spec.body, OPENAPI);
    assert_eq!(s.get("/v1/nothing").await.code, 404);
    assert_eq!(s.get("/").await.code, 404);
    assert_eq!(
        raw(s.addr, "POST /v1/status HTTP/1.1\r\n\r\n").await.code,
        405
    );
    assert_eq!(
        raw(s.addr, "DELETE /v1/status HTTP/1.1\r\n\r\n").await.code,
        405
    );
    assert_eq!(raw(s.addr, "nonsense\r\n").await.code, 400);
    // The metrics path is not this listener's.
    assert_eq!(s.get("/metrics").await.code, 404);
}

#[test]
fn the_default_address_is_loopback_and_every_limit_has_a_flag() {
    let args = ApiArgs::try_parse_from(["api", "--log", "x"]).unwrap();
    assert_eq!(args.listen, "127.0.0.1:8080".parse::<SocketAddr>().unwrap());
    let args = ApiArgs::try_parse_from([
        "api",
        "--log",
        "x",
        "--page-default",
        "7",
        "--page-max",
        "70",
        "--cold-segments",
        "2",
        "--cache-mb",
        "64",
        "--heavy",
        "3",
        "--timeout-secs",
        "5",
        "--refresh-secs",
        "1",
        "--max-connections",
        "9",
    ])
    .unwrap();
    assert_eq!(
        (args.page_default, args.page_max, args.cold_segments),
        (7, 70, 2)
    );
    assert_eq!((args.cache_mb, args.heavy, args.timeout_secs), (64, 3, 5));
    assert_eq!((args.refresh_secs, args.max_connections), (1, 9));
}

/// A limit of 0 does nothing useful: `--page-max 0` clamps every page to no transactions and no cursor,
/// `--page-default 0` makes a request with no limit a `400` (`limit is 0`), `--timeout-secs 0` answers every read
/// `504`, `--max-connections 0` closes every connection, `--cold-segments 0` and `--heavy 0` run as 1, and
/// `--refresh-secs 0` reopens every 100 ms. The parser's range refuses it.
fn zero_is_refused(flag: &str) {
    let refused = ApiArgs::try_parse_from(["api", "--log", "x", flag, "0"]).unwrap_err();
    assert_eq!(refused.kind(), clap::error::ErrorKind::ValueValidation);
    assert!(ApiArgs::try_parse_from(["api", "--log", "x", flag, "1"]).is_ok());
}

/// The service runs with the periods and the cap its flags say, not [`ApiConfig::default`]'s.
#[test]
fn the_listener_config_is_the_flags() {
    let parse = |extra: &[&str]| ApiArgs::try_parse_from([&["api", "--log", "x"], extra].concat());
    let args = parse(&["--refresh-secs", "30", "--max-connections", "9"]).unwrap();
    let config = args.config();
    assert_eq!(config.refresh, Duration::from_secs(30));
    assert_eq!(config.max_connections, 9);
    assert_eq!(config.slow, ApiConfig::default().slow);
    let defaults = parse(&[]).unwrap().config();
    assert_eq!(defaults.refresh, ApiConfig::default().refresh);
    assert_eq!(
        defaults.max_connections,
        ApiConfig::default().max_connections
    );
}

#[test]
fn a_page_max_of_zero_is_refused() {
    zero_is_refused("--page-max");
}

#[test]
fn a_page_default_of_zero_is_refused() {
    zero_is_refused("--page-default");
}

#[test]
fn a_cold_segment_limit_of_zero_is_refused() {
    zero_is_refused("--cold-segments");
}

#[test]
fn a_heavy_limit_of_zero_is_refused() {
    zero_is_refused("--heavy");
}

#[test]
fn a_timeout_of_zero_is_refused() {
    zero_is_refused("--timeout-secs");
}

#[test]
fn a_refresh_period_of_zero_is_refused() {
    zero_is_refused("--refresh-secs");
}

/// `--refresh-secs` runs from 1 to 86,400 (a day), as `index --idle` does: a refresher that waits longer is a setting
/// no one means. It is input validation, not what keeps the refresher from a panic: `waiting::wait` refuses by itself a
/// period past what the clock counts (`u64::MAX` seconds), as its own error.
#[test]
fn a_refresh_period_past_a_day_is_refused() {
    let parse = |secs: &str| ApiArgs::try_parse_from(["api", "--log", "x", "--refresh-secs", secs]);
    for refused in ["86401", "18446744073709551615"] {
        let kind = parse(refused).unwrap_err().kind();
        assert_eq!(kind, clap::error::ErrorKind::ValueValidation, "{refused}");
    }
    assert!(parse("86400").is_ok());
}

/// `--cache-mb` becomes bytes by a shift of 20 in a `u64`, which drops the high bits from 2^44 megabytes: the parser
/// stops at 2^44 - 1, the last count the shift keeps whole. No cache at all (0) is a setting.
#[test]
fn a_cache_that_does_not_fit_in_bytes_is_refused() {
    let parse = |mb: &str| ApiArgs::try_parse_from(["api", "--log", "x", "--cache-mb", mb]);
    for refused in ["17592186044416", "17592186044417", "18446744073709551615"] {
        let kind = parse(refused).unwrap_err().kind();
        assert_eq!(kind, clap::error::ErrorKind::ValueValidation, "{refused}");
    }
    let largest = parse("17592186044415").unwrap().cache_mb;
    assert_eq!((largest << 20) >> 20, largest);
    assert_eq!(parse("0").unwrap().cache_mb, 0);
}

#[test]
fn a_connection_cap_of_zero_is_refused() {
    zero_is_refused("--max-connections");
}

/// A default page above the maximum would answer every request that names no limit with the maximum and
/// `limit_clamped: true`, for a limit the request never gave: the start is refused, before the log is opened.
#[tokio::test]
async fn a_default_page_above_the_maximum_is_refused_at_start() {
    let args = ApiArgs::try_parse_from([
        "api",
        "--log",
        "/nonexistent",
        "--page-default",
        "600",
        "--page-max",
        "500",
    ])
    .unwrap();
    let error = risex_indexer::api::run(args).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        "--page-default 600 is above --page-max 500"
    );
}

/// The cap on connections is a tokio semaphore's permits, and the semaphore panics above its limit, after the listener
/// is bound and the log is open: a count past it is refused at the start, naming the flag, before either. The limit
/// itself is the most the semaphore takes, `usize::MAX >> 3` in tokio 1.54.
#[tokio::test]
async fn a_connection_cap_above_the_semaphore_limit_is_refused_at_start() {
    let most = usize::MAX >> 3;
    assert_eq!(most, tokio::sync::Semaphore::MAX_PERMITS);
    let args = |cap: usize| {
        ApiArgs::try_parse_from([
            "api",
            "--log",
            "/nonexistent",
            "--listen",
            "127.0.0.1:0",
            "--max-connections",
            &cap.to_string(),
        ])
        .unwrap()
    };
    let error = risex_indexer::api::run(args(most + 1)).await.unwrap_err();
    assert_eq!(
        error.to_string(),
        format!(
            "--max-connections {} is above {most}, the most connections a semaphore counts",
            most + 1
        )
    );
    // At the limit the start goes on, to the log that is not there (on a port the system picks).
    let error = risex_indexer::api::run(args(most)).await.unwrap_err();
    assert!(!error.to_string().contains("--max-connections"), "{error}");
}

#[tokio::test]
async fn a_request_slower_than_the_threshold_is_logged_with_its_path() {
    let (captured, _guard) = common::capture();
    let s = Service::start(
        Limits::default(),
        ApiConfig {
            slow: Duration::ZERO,
            ..ApiConfig::default()
        },
    )
    .await;
    assert_eq!(
        s.get("/v1/accounts/9/txs?order=asc&limit=3").await.code,
        200
    );
    let log = captured.log();
    assert!(
        log.contains("slow request") && log.contains("/v1/accounts/9/txs"),
        "{log}"
    );
}

// ---- the operations listener's hostile-client tests, against this listener

#[tokio::test]
async fn a_silent_client_and_a_slow_one_are_closed_at_the_read_timeout() {
    let s = Service::default().await;
    let mut silent = TcpStream::connect(s.addr).await.unwrap();
    let mut slow = TcpStream::connect(s.addr).await.unwrap();
    let began = Instant::now();
    let dribble = async {
        for byte in b"GET /healthz HTTP/1.1" {
            if slow.write_all(&[*byte]).await.is_err() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    };
    let closed = async {
        let mut sink = Vec::new();
        silent.read_to_end(&mut sink).await.unwrap();
        assert!(sink.is_empty(), "nothing to answer");
        began.elapsed()
    };
    let (took, ()) = tokio::join!(closed, dribble);
    assert!(
        took >= READ_TIMEOUT && took < READ_TIMEOUT + Duration::from_secs(1),
        "{took:?}"
    );
    let mut rest = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), slow.read_to_end(&mut rest)).await;
    assert!(rest.is_empty(), "{rest:?}");
}

#[tokio::test]
async fn a_request_of_ten_megabytes_is_refused_and_closed() {
    let s = Service::default().await;
    let mut conn = TcpStream::connect(s.addr).await.unwrap();
    let junk = vec![b'a'; 64 * 1024];
    let sent = tokio::time::timeout(Duration::from_secs(1), async {
        let mut sent = 0;
        while sent < 10 * 1024 * 1024 {
            if conn.write_all(&junk).await.is_err() {
                break;
            }
            sent += junk.len();
        }
        sent
    })
    .await;
    assert!(
        sent.as_ref().map_or(true, |sent| *sent < 10 * 1024 * 1024),
        "{sent:?}"
    );
    let mut answer = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(1), conn.read_to_end(&mut answer)).await;
    let answer = String::from_utf8_lossy(&answer).into_owned();
    assert!(
        answer.is_empty() || answer.starts_with("HTTP/1.1 400"),
        "{answer}"
    );
    assert_eq!(s.get("/healthz").await.code, 200);
}

#[tokio::test]
async fn idle_connections_are_capped_and_are_gone_when_their_time_is_up() {
    let s = Service::start(
        Limits::default(),
        ApiConfig {
            max_connections: 16,
            ..ApiConfig::default()
        },
    )
    .await;
    let mut idle = Vec::new();
    for _ in 0..1_000 {
        if let Ok(Ok(conn)) =
            tokio::time::timeout(Duration::from_millis(50), TcpStream::connect(s.addr)).await
        {
            idle.push(conn);
        }
    }
    assert!(idle.len() > 16, "{}", idle.len());
    // The cap's worth are held: a real client now is dropped or waits, and never gets a wrong answer.
    let during = ask(s.addr, "GET /healthz HTTP/1.1\r\n\r\n").await;
    assert!(
        during.is_empty() || during.starts_with("HTTP/1.1 200"),
        "{during}"
    );
    tokio::time::sleep(READ_TIMEOUT + Duration::from_secs(1)).await;
    assert_eq!(s.get("/healthz").await.code, 200);
}

#[tokio::test]
async fn the_listener_ends_with_its_stop() {
    let mut s = Service::default().await;
    s.stop.take().unwrap().send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(2), &mut s.task)
        .await
        .unwrap()
        .unwrap();
}

/// The process: it says where it listens, answers, and exits 0 on SIGTERM.
#[test]
fn the_command_listens_answers_and_stops_cleanly_on_sigterm() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::process::{Command, Stdio};

    use risex_testkit::child::Reaped;

    let dir = log_dir();
    // Killed if the test fails before it waits: `api` serves until it is signalled.
    let mut child = Reaped::new(
        Command::new(env!("CARGO_BIN_EXE_shred-indexer"))
            .args(["api", "--log"])
            .arg(dir.path())
            .args(["--listen", "127.0.0.1:0"])
            .env("NO_COLOR", "1")
            .stderr(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let mut lines = BufReader::new(child.stderr.take().unwrap());
    let addr = loop {
        let mut line = String::new();
        assert!(
            lines.read_line(&mut line).unwrap() > 0,
            "the process ended before it listened"
        );
        if let Some(rest) = line.split("addr=").nth(1) {
            break rest.split_whitespace().next().unwrap().to_owned();
        }
    };
    let mut conn = std::net::TcpStream::connect(&addr).unwrap();
    conn.write_all(b"GET /v1/status HTTP/1.1\r\n\r\n").unwrap();
    let mut answer = String::new();
    conn.read_to_string(&mut answer).unwrap();
    assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");

    let killed = Command::new("kill")
        .args(["-TERM", &child.id().to_string()])
        .status()
        .unwrap();
    assert!(killed.success());
    let began = Instant::now();
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        assert!(began.elapsed() < Duration::from_secs(10), "it did not stop");
        std::thread::sleep(Duration::from_millis(50));
    };
    assert_eq!(status.code(), Some(0));
}
