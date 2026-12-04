//! The account history service: `shred-indexer api`. Six `GET` routes over `risex-api`'s read layer, on the
//! hardened listener of [`rise_engine::serve`] (a request line of at most 4,096 bytes within two seconds, a cap on
//! connections, a close after every answer, `127.0.0.1` unless told otherwise).
//!
//! The service reads files and writes only its index reader's own `index/secondary-*` directory, which it removes
//! when it stops: it works with the indexer and the index builder running, stopped or killed. Each read runs on
//! the blocking pool under the request timeout; the read layer bounds what a request may decompress and replay
//! and answers a state replay `503` with `Retry-After` when every permit is out.

use std::{
    collections::BTreeMap,
    net::SocketAddr,
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256};
use clap::{Parser, builder::RangedU64ValueParser};
use eyre::{WrapErr, bail};
use risex_api::{AccountId, ApiError, Limits, PageQuery, Point, Source, parse_cursor};
use serde::Serialize;
use serde_json::json;
use tokio::{net::TcpListener, sync::Semaphore};
use tracing::{error, info, warn};

use rise_engine::serve::{Reply, Target, serve_with};

use crate::waiting::{LONGEST_INTERVAL, wait};

/// The routes, as `openapi.json` writes them: every one is a `GET`.
pub const ROUTES: &[&str] = &[
    "/healthz",
    "/openapi.json",
    "/v1/accounts/{id}/txs",
    "/v1/state/accounts/{id}",
    "/v1/status",
    "/v1/txs/{hash}",
];

/// The description of [`ROUTES`], written by hand and served as it is.
pub const OPENAPI: &str = include_str!("openapi.json");

/// What the listener adds to the read layer's [`Limits`].
#[derive(Debug, Clone, Copy)]
pub struct ApiConfig {
    /// Connections served at once; one more is closed as it is accepted. At most [`Semaphore::MAX_PERMITS`], which
    /// [`serve_with`] panics above: `shred-indexer api` refuses a larger `--max-connections` at its start.
    pub max_connections: usize,
    /// A request slower than this is logged at `warn` with what it touched.
    pub slow: Duration,
    /// How often the log, the index and the state engine are reopened.
    pub refresh: Duration,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            max_connections: 128,
            slow: Duration::from_secs(1),
            refresh: Duration::from_secs(2),
        }
    }
}

/// The largest `--cache-mb`: the limit is `cache_mb << 20` bytes in a `u64`, and a shift past 64 bits drops the high
/// bits without a word (2^44 MB would be a cache of none). Nothing has 2^44 MB (16 EiB); this is only where the
/// arithmetic stops being right.
const LARGEST_CACHE_MB: u64 = u64::MAX >> 20;

/// `shred-indexer api`.
#[derive(Debug, Parser)]
#[command(name = "api")]
pub struct ApiArgs {
    /// The log directory: its segments, its `index`, its anchors and snapshots. Read only, but for the index
    /// reader's own `index/secondary-*` directory (`RocksDB`'s bookkeeping and its `LOG`), removed when the service
    /// stops; work on a copy if nothing in it may be written.
    #[arg(long)]
    pub log: PathBuf,
    /// Where to listen. The service has no authentication, quotas or TLS: leave it on loopback and put a
    /// reverse proxy in front of it.
    #[arg(long, default_value = "127.0.0.1:8080")]
    pub listen: SocketAddr,
    /// Transactions on a page when a request names no limit; at least 1, and at most `--page-max`.
    #[arg(long, default_value_t = Limits::default().page_default)]
    #[arg(value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub page_default: usize,
    /// The most transactions on a page; a larger limit is clamped and the answer says so; at least 1.
    #[arg(long, default_value_t = Limits::default().page_max)]
    #[arg(value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub page_max: usize,
    /// Sealed segments one request may decompress that the cache lacks, then it answers with a cursor; at least 1.
    #[arg(long, default_value_t = Limits::default().cold_segments_per_request)]
    #[arg(value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub cold_segments: usize,
    /// Megabytes of decoded segments kept (an estimate that is never below the data); at most 2^44 - 1 (the largest
    /// count of megabytes whose bytes fit in 64 bits).
    #[arg(long, default_value_t = Limits::default().segment_cache_bytes >> 20)]
    #[arg(value_parser = clap::value_parser!(u64).range(..=LARGEST_CACHE_MB))]
    pub cache_mb: u64,
    /// Requests that may decompress a segment or replay state at once: a state replay over it is `503`, a
    /// decompression waits for a permit within the request's time and is `504` at its timeout; at least 1.
    #[arg(long, default_value_t = Limits::default().heavy_concurrency)]
    #[arg(value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub heavy: usize,
    /// Seconds a request may take before it is answered `504`; at least 1.
    #[arg(long, default_value_t = Limits::default().request_timeout.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..))]
    pub timeout_secs: u64,
    /// Seconds between reopening the log, the index and the state engine; from 1 to 86,400 (a day).
    #[arg(long, default_value_t = ApiConfig::default().refresh.as_secs())]
    #[arg(value_parser = clap::value_parser!(u64).range(1..=LONGEST_INTERVAL))]
    pub refresh_secs: u64,
    /// Connections served at once; at least 1.
    #[arg(long, default_value_t = ApiConfig::default().max_connections)]
    #[arg(value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    pub max_connections: usize,
}

impl ApiArgs {
    const fn limits(&self) -> Limits {
        Limits {
            page_default: self.page_default,
            page_max: self.page_max,
            cold_segments_per_request: self.cold_segments,
            segment_cache_bytes: self.cache_mb << 20,
            heavy_concurrency: self.heavy,
            request_timeout: Duration::from_secs(self.timeout_secs),
        }
    }

    /// What the listener adds to the read layer's limits: the flags' values, not [`ApiConfig::default`]'s.
    pub fn config(&self) -> ApiConfig {
        ApiConfig {
            max_connections: self.max_connections,
            refresh: Duration::from_secs(self.refresh_secs),
            ..ApiConfig::default()
        }
    }
}

/// What a request asks for, once its path is read.
enum Route {
    Healthz,
    OpenApi,
    Status,
    AccountTxs(String),
    State(String),
    Tx(String),
    Unknown,
}

fn route(path: &str) -> Route {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["healthz"] => Route::Healthz,
        ["openapi.json"] => Route::OpenApi,
        ["v1", "status"] => Route::Status,
        ["v1", "accounts", id, "txs"] => Route::AccountTxs((*id).to_owned()),
        ["v1", "state", "accounts", id] => Route::State((*id).to_owned()),
        ["v1", "txs", hash] => Route::Tx((*hash).to_owned()),
        _ => Route::Unknown,
    }
}

fn json_reply(
    code: &'static str,
    body: &impl Serialize,
    headers: Vec<(&'static str, String)>,
) -> Reply {
    Reply {
        code,
        content_type: "application/json",
        body: serde_json::to_string(body).unwrap_or_else(|_| "{}".to_owned()),
        headers,
    }
}

/// An error as the service answers it: status, `Retry-After` when busy, and a body with the code, the message
/// and what the caller needs to act on it (the covered ranges, the block, the pending count).
fn error_reply(error: &ApiError) -> Reply {
    let (code, headers) = match error {
        ApiError::BadRequest(_) => ("400 Bad Request", vec![]),
        ApiError::NotFound { .. } | ApiError::NotCovered { .. } => ("404 Not Found", vec![]),
        ApiError::Busy => (
            "503 Service Unavailable",
            vec![("Retry-After", "1".to_owned())],
        ),
        ApiError::Timeout => ("504 Gateway Timeout", vec![]),
        ApiError::Internal(_) => ("500 Internal Server Error", vec![]),
    };
    let mut body = json!({"error": error.code(), "message": error.to_string()});
    match error {
        ApiError::NotFound {
            covered, pending, ..
        } => {
            body["covered"] = json!(covered);
            if let Some(pending) = pending {
                body["pending"] = json!(pending);
            }
        }
        ApiError::NotCovered { block, covered } => {
            body["block"] = json!(block);
            body["covered"] = json!(covered);
        }
        _ => {}
    }
    json_reply(code, &body, headers)
}

fn bad(what: impl Into<String>) -> ApiError {
    ApiError::BadRequest(what.into())
}

/// The query's pairs. An unknown name, a repeated one or a pair without `=` is a bad request: nothing a client
/// sends is quietly ignored.
fn query_pairs<'a>(
    query: &'a str,
    allowed: &[&str],
) -> Result<BTreeMap<&'a str, &'a str>, ApiError> {
    let mut pairs = BTreeMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (name, value) = pair
            .split_once('=')
            .ok_or_else(|| bad(format!("{pair:?} is not name=value")))?;
        if !allowed.contains(&name) {
            return Err(bad(format!("unknown parameter {name:?}")));
        }
        if pairs.insert(name, value).is_some() {
            return Err(bad(format!("{name} is given twice")));
        }
    }
    Ok(pairs)
}

fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, ApiError> {
    if value.is_empty() || !value.bytes().all(|b| b.is_ascii_digit()) {
        return Err(bad(format!("{name} {value:?} is not a number")));
    }
    value
        .parse()
        .map_err(|_| bad(format!("{name} {value:?} is out of range")))
}

/// An address (`0x` and 40 hex digits) or a user id (decimal).
fn account_id(text: &str) -> Result<AccountId, ApiError> {
    if text.starts_with("0x") {
        return text
            .parse::<Address>()
            .map(AccountId::Address)
            .map_err(|_| bad(format!("{text:?} is not an address")));
    }
    number("account id", text).map(AccountId::User)
}

fn tx_hash(text: &str) -> Result<B256, ApiError> {
    if text.len() != 66 || !text.starts_with("0x") {
        return Err(bad(format!("{text:?} is not a 32-byte hash")));
    }
    text.parse()
        .map_err(|_| bad(format!("{text:?} is not a 32-byte hash")))
}

fn page_query(query: &str) -> Result<PageQuery, ApiError> {
    let pairs = query_pairs(
        query,
        &["cursor", "limit", "order", "from_block", "to_block"],
    )?;
    let newest_first = match pairs.get("order").copied() {
        None | Some("desc") => true,
        Some("asc") => false,
        Some(other) => return Err(bad(format!("order {other:?} is neither asc nor desc"))),
    };
    Ok(PageQuery {
        cursor: pairs.get("cursor").map(|c| parse_cursor(c)).transpose()?,
        limit: pairs.get("limit").map(|v| number("limit", v)).transpose()?,
        newest_first,
        from_block: pairs
            .get("from_block")
            .map(|v| number("from_block", v))
            .transpose()?,
        to_block: pairs
            .get("to_block")
            .map(|v| number("to_block", v))
            .transpose()?,
    })
}

fn point(query: &str) -> Result<Point, ApiError> {
    let pairs = query_pairs(query, &["block", "tx"])?;
    Ok(Point {
        block: number(
            "block",
            pairs.get("block").ok_or_else(|| bad("block is required"))?,
        )?,
        tx: pairs.get("tx").map(|v| number("tx", v)).transpose()?,
    })
}

/// Runs a read on the blocking pool, and gives up on it when the request's time is over (the read checks the
/// clock itself before each segment, so it ends soon after). A request that ends in `Timeout`, whoever noticed,
/// is counted here, once: the source does not count a `Timeout` itself.
async fn read<T: Send + 'static>(
    source: &Arc<Source>,
    timeout: Duration,
    work: impl FnOnce(&Source) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let runner = Arc::clone(source);
    let task = tokio::task::spawn_blocking(move || work(&runner));
    let result = match tokio::time::timeout(timeout, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(joined)) => {
            // The panic skipped `Source::counted`, which counts every other internal error.
            source.count_error("internal");
            Err(ApiError::Internal(format!("a read panicked: {joined}")))
        }
        Err(_) => Err(ApiError::Timeout),
    };
    if matches!(result, Err(ApiError::Timeout)) {
        source.count_error("timeout");
    }
    result
}

/// The answer to one request line.
pub(crate) async fn handle(source: Arc<Source>, config: ApiConfig, target: Target) -> Reply {
    let began = Instant::now();
    let timeout = source.limits().request_timeout;
    let segments_before = source.cold_loads();
    let target = match target {
        Target::Get(target) => target,
        Target::Other => {
            return json_reply(
                "405 Method Not Allowed",
                &json!({"error": "method_not_allowed", "message": "GET only"}),
                vec![("Allow", "GET".to_owned())],
            );
        }
        Target::Bad => return error_reply(&bad("not a request line")),
    };
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    let mut replayed = 0;
    let (endpoint, reply) = match route(path) {
        Route::Healthz => ("healthz", Ok(text_reply("200 OK", "ok\n"))),
        Route::OpenApi => (
            "openapi",
            Ok(Reply {
                code: "200 OK",
                content_type: "application/json",
                body: OPENAPI.to_owned(),
                headers: Vec::new(),
            }),
        ),
        Route::Status => (
            "status",
            read(&source, timeout, |s| s.status())
                .await
                .map(|v| json_reply("200 OK", &v, vec![])),
        ),
        Route::AccountTxs(id) => (
            "account_txs",
            async {
                let (id, q) = (account_id(&id)?, page_query(query)?);
                read(&source, timeout, move |s| s.account_txs(id, q))
                    .await
                    .map(|page| json_reply("200 OK", &page, vec![]))
            }
            .await,
        ),
        Route::State(id) => (
            "account_state",
            async {
                let (id, at) = (account_id(&id)?, point(query)?);
                let out = read(&source, timeout, move |s| s.account_state(id, at)).await?;
                replayed = out.replay.blocks;
                Ok(json_reply("200 OK", &out, vec![]))
            }
            .await,
        ),
        Route::Tx(hash) => (
            "tx",
            async {
                let hash = tx_hash(&hash)?;
                read(&source, timeout, move |s| s.tx(hash))
                    .await
                    .map(|tx| json_reply("200 OK", &tx, vec![]))
            }
            .await,
        ),
        Route::Unknown => {
            return json_reply(
                "404 Not Found",
                &json!({"error": "not_found", "message": "no such route"}),
                vec![],
            );
        }
    };
    // A request that never reached the read layer (a malformed one) is counted here; the others were.
    if let Err(ApiError::BadRequest(_)) = &reply {
        source.count(endpoint, Some("bad_request"));
    }
    if began.elapsed() > config.slow {
        warn!(
            path = %target,
            millis = began.elapsed().as_millis() as u64,
            segments_opened = source.cold_loads() - segments_before,
            blocks_replayed = replayed,
            "slow request"
        );
    }
    if let Err(ApiError::Internal(why)) = &reply {
        warn!(path = %target, error = %why, "internal error");
    }
    reply.unwrap_or_else(|error| error_reply(&error))
}

fn text_reply(code: &'static str, body: &str) -> Reply {
    Reply {
        code,
        content_type: "text/plain; charset=utf-8",
        body: body.to_owned(),
        headers: Vec::new(),
    }
}

/// Serves the API on `listener` until `stop` resolves.
pub async fn serve_api(
    listener: TcpListener,
    source: Arc<Source>,
    config: ApiConfig,
    stop: impl std::future::Future<Output = ()>,
) {
    serve_with(listener, config.max_connections, stop, move |target| {
        handle(Arc::clone(&source), config, target)
    })
    .await;
}

/// Reopens `source`'s handles every `every` until `done` is set, calling `failed` for each reopen that fails (the last
/// set stays in use). A thread of its own: it reads the open segment, which is not a thing to do on the runtime that
/// answers requests.
pub(crate) fn refresher(
    source: Arc<Source>,
    every: Duration,
    done: Arc<AtomicBool>,
    failed: impl Fn() + Send + 'static,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    std::thread::Builder::new()
        .name("api-refresh".into())
        .spawn(move || {
            loop {
                // An `every` that ends past the clock's range ends the thread with that error: no wait could be made.
                if let Err(error) = wait(every, &done) {
                    error!(%error, "the handles are no longer reopened");
                    return;
                }
                if done.load(Ordering::Relaxed) {
                    return;
                }
                if let Err(error) = source.refresh() {
                    failed();
                    warn!(%error, "the handles could not be reopened; the last set stays in use");
                }
            }
        })
}

/// `shred-indexer api`: opens the directory, serves until SIGTERM or Ctrl-C, reopens its handles every
/// `--refresh-secs`.
pub async fn run(args: ApiArgs) -> eyre::Result<ExitCode> {
    // `serve_with` counts connections with a tokio semaphore, which panics above this: refused here, before anything
    // is opened, as the flag it came from.
    if args.max_connections > Semaphore::MAX_PERMITS {
        bail!(
            "--max-connections {} is above {}, the most connections a semaphore counts",
            args.max_connections,
            Semaphore::MAX_PERMITS
        );
    }
    if args.page_default > args.page_max {
        bail!(
            "--page-default {} is above --page-max {}",
            args.page_default,
            args.page_max
        );
    }
    // Bound before the source is opened, which takes a while on a large log: an address in use is an error at once,
    // naming the flag, as every metrics bind makes it.
    let listener = TcpListener::bind(args.listen)
        .await
        .wrap_err_with(|| format!("binding --listen {}", args.listen))?;
    let limits = args.limits();
    let dir = args.log.clone();
    let source = Arc::new(tokio::task::spawn_blocking(move || Source::open(&dir, limits)).await??);
    info!(addr = %listener.local_addr()?, log = %args.log.display(), "the account history service is listening");

    let done = Arc::new(AtomicBool::new(false));
    let config = args.config();
    let refresher = refresher(
        Arc::clone(&source),
        config.refresh,
        Arc::clone(&done),
        || {},
    )?;

    let mut terminate = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())?;
    serve_api(listener, source, config, async {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = terminate.recv() => {}
        }
    })
    .await;
    info!("stopping");
    done.store(true, Ordering::Relaxed);
    let _ = refresher.join();
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    /// An address in use ends `api`'s start naming the flag and the address, as the metrics binds name theirs
    /// (`binding --listen <addr>`), and before the log is opened: the log here does not exist, and its error would
    /// be the one said if the source were opened first.
    #[tokio::test]
    async fn a_listen_address_in_use_ends_the_start_before_the_log_is_opened() {
        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = taken.local_addr().unwrap();
        let words = format!("api --log /nonexistent/log --listen {addr}");
        let args = ApiArgs::try_parse_from(words.split(' ')).unwrap();
        let said = format!("{:#}", run(args).await.unwrap_err());
        assert!(
            said.starts_with(&format!("binding --listen {addr}")),
            "{said}"
        );
    }

    /// A read that panics is answered `500 internal` and is one internal error in the read layer's count, which
    /// `/v1/status` reports and `/metrics` reads: the panic skips the count of the read's own method, so `read`
    /// counts it.
    #[tokio::test]
    async fn a_read_that_panics_is_one_internal_error_in_the_one_count() {
        let dir = tempfile::tempdir().unwrap();
        drop(risex_index::Index::open(&dir.path().join(risex_index::INDEX_DIR)).unwrap());
        std::fs::create_dir_all(dir.path().join(rise_log::SEGMENTS_DIR)).unwrap();
        let source = Arc::new(Source::open(dir.path(), Limits::default()).unwrap());
        assert_eq!(source.error_count("internal"), 0);
        let said = read(
            &source,
            Duration::from_secs(10),
            |_| -> Result<(), ApiError> { panic!("a read that fails") },
        )
        .await;
        assert!(matches!(said, Err(ApiError::Internal(why)) if why.contains("a read panicked")));
        assert_eq!(source.error_count("internal"), 1);
        let status = read(&source, Duration::from_secs(10), Source::status)
            .await
            .unwrap();
        assert_eq!(status.counts["errors.internal"], 1);
    }

    #[test]
    fn paths_are_routed_and_the_rest_is_unknown() {
        assert!(matches!(route("/v1/accounts/9/txs"), Route::AccountTxs(id) if id == "9"));
        assert!(matches!(route("/v1/state/accounts/0xab"), Route::State(_)));
        assert!(matches!(route("/v1/txs/0x1"), Route::Tx(_)));
        assert!(matches!(route("/v1/accounts/9"), Route::Unknown));
        assert!(matches!(route("/v1/accounts/9/txs/extra"), Route::Unknown));
        assert!(matches!(route("/"), Route::Unknown));
        assert!(matches!(route("/metrics"), Route::Unknown));
    }

    #[test]
    fn a_query_is_strict() {
        assert!(query_pairs("limit=1&limit=2", &["limit"]).is_err());
        assert!(query_pairs("nope=1", &["limit"]).is_err());
        assert!(query_pairs("limit", &["limit"]).is_err());
        assert_eq!(query_pairs("", &["limit"]).unwrap().len(), 0);
        assert_eq!(query_pairs("limit=5", &["limit"]).unwrap()["limit"], "5");
    }
}
