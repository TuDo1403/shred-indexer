//! A node on `127.0.0.1` that answers the two calls the importer makes: `eth_getStorageAt` from a map, and
//! `eth_call` by running the reader's bytes in `mini_evm`. How its `eth_call` answers is a [`CallMode`], so
//! a test can make it ignore the override, reject it, cap its size, never answer, or answer short.
#![allow(clippy::unwrap_used, missing_docs, dead_code, unreachable_pub)]

use std::{
    collections::BTreeMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};

use alloy::primitives::{U256, hex};
use risex_import::reader::READER_CODE;
use serde_json::{Value, json};
use url::Url;

use crate::mini_evm;

/// What the node's `eth_call` does.
#[derive(Debug, Clone, Copy)]
pub enum CallMode {
    /// Runs the reader on the calldata.
    Honor,
    /// Ignores the override: answers zero for every slot, whatever the storage holds.
    Ignore,
    /// Answers a JSON-RPC error to every call: no state overrides here.
    Reject,
    /// Answers a JSON-RPC error to a call of more than this many slots, and honors the rest.
    GasCap(usize),
    /// Reads the request and never answers.
    Hang,
    /// Honors, but waits this long before answering a call whose first slot is zero.
    DelayFirst(Duration),
    /// Honors, but answers one word too few.
    ShortReply,
    /// A proxy in front: an `eth_call` whose HTTP body is longer than this many bytes is refused with
    /// `413 Request Entity Too Large` and an HTML page; everything else is honored.
    BodyLimit(usize),
    /// Answers a JSON-RPC error to the first call only, then honors: a rate limit or a busy moment, not a limit.
    RejectFirst,
    /// Runs the reader, but over empty storage: a node that takes a code override for a new account.
    EmptyStorage,
}

/// A reorg: after this many reads the block that was canonical is replaced, and a read by number sees
/// `replacement` from then on, while a read of the old block's hash is answered that it is not canonical
/// (as geth words it) or that it is not found (as reth does: `reth` is set).
struct Reorg {
    after: usize,
    replacement: BTreeMap<U256, U256>,
    reth: bool,
}

struct Shared {
    storage: BTreeMap<U256, U256>,
    reorg: Option<Reorg>,
    /// Reads of storage so far, by `eth_getStorageAt` or `eth_call`.
    reads: AtomicUsize,
    /// The block of each read, as the request gave it.
    blocks: Mutex<Vec<Value>>,
    mode: CallMode,
    calls: AtomicUsize,
    batches: AtomicUsize,
    open_calls: AtomicUsize,
    max_open_calls: AtomicUsize,
    refused: AtomicUsize,
    refused_first: AtomicBool,
    /// Reads of a block by hash still to be answered "block not found": a replica that lags the one that named it.
    lag: AtomicUsize,
    /// A node without EIP-1898: a block given as an object is an invalid parameter.
    no_block_objects: bool,
}

pub struct FakeNode {
    pub url: Url,
    shared: Arc<Shared>,
}

impl FakeNode {
    pub fn start(storage: BTreeMap<U256, U256>, mode: CallMode) -> Self {
        Self::start_with(storage, None, mode, (0, false))
    }

    /// A node whose canonical block is replaced after `after` reads: see [`Reorg`]. `reth` words the answer
    /// as reth does.
    pub fn start_reorging(
        storage: BTreeMap<U256, U256>,
        replacement: BTreeMap<U256, U256>,
        (after, reth): (usize, bool),
    ) -> Self {
        let reorg = Reorg {
            after,
            replacement,
            reth,
        };
        Self::start_with(storage, Some(reorg), CallMode::Honor, (0, false))
    }

    /// A node that answers "block not found" to the first `lag` reads of a block by hash, and knows it after.
    pub fn start_lagging(storage: BTreeMap<U256, U256>, lag: usize) -> Self {
        Self::start_with(storage, None, CallMode::Honor, (lag, false))
    }

    /// A node that does not take a block as an object (no EIP-1898).
    pub fn start_without_block_objects(storage: BTreeMap<U256, U256>) -> Self {
        Self::start_with(storage, None, CallMode::Honor, (0, true))
    }

    fn start_with(
        storage: BTreeMap<U256, U256>,
        reorg: Option<Reorg>,
        mode: CallMode,
        (lag, no_block_objects): (usize, bool),
    ) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap())
            .parse()
            .unwrap();
        let shared = Arc::new(Shared {
            storage,
            reorg,
            reads: AtomicUsize::new(0),
            blocks: Mutex::new(Vec::new()),
            mode,
            calls: AtomicUsize::new(0),
            batches: AtomicUsize::new(0),
            open_calls: AtomicUsize::new(0),
            max_open_calls: AtomicUsize::new(0),
            refused: AtomicUsize::new(0),
            refused_first: AtomicBool::new(false),
            lag: AtomicUsize::new(lag),
            no_block_objects,
        });
        let served = Arc::clone(&shared);
        thread::spawn(move || {
            for stream in listener.incoming() {
                let shared = Arc::clone(&served);
                thread::spawn(move || serve(stream.unwrap(), &shared));
            }
        });
        Self { url, shared }
    }

    /// `eth_call` requests received.
    pub fn calls(&self) -> usize {
        self.shared.calls.load(Ordering::SeqCst)
    }

    /// HTTP requests that carried `eth_getStorageAt`, alone or in a JSON-RPC batch.
    pub fn batches(&self) -> usize {
        self.shared.batches.load(Ordering::SeqCst)
    }

    /// The block of every read, as the request gave it.
    pub fn blocks(&self) -> Vec<Value> {
        self.shared.blocks.lock().unwrap().clone()
    }

    /// Requests refused with a 413 by [`CallMode::BodyLimit`].
    pub fn refused(&self) -> usize {
        self.shared.refused.load(Ordering::SeqCst)
    }

    /// The most `eth_call`s being answered at once.
    pub fn max_calls_in_flight(&self) -> usize {
        self.shared.max_open_calls.load(Ordering::SeqCst)
    }
}

/// One connection: HTTP/1.1 requests with a `Content-Length` body, one JSON-RPC object or array each.
fn serve(stream: TcpStream, shared: &Shared) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut stream = stream;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let mut length = 0usize;
        loop {
            line.clear();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("content-length")
            {
                length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0u8; length];
        reader.read_exact(&mut body).unwrap();
        let request: Value = serde_json::from_slice(&body).unwrap();
        if let CallMode::BodyLimit(limit) = shared.mode
            && request["method"] == "eth_call"
            && body.len() > limit
        {
            shared.refused.fetch_add(1, Ordering::SeqCst);
            let page = "<html><body><h1>413 Request Entity Too Large</h1></body></html>";
            let reply = format!(
                "HTTP/1.1 413 Payload Too Large\r\ncontent-type: text/html\r\ncontent-length: {}\r\n\r\n{page}",
                page.len()
            );
            if stream.write_all(reply.as_bytes()).is_err() {
                return;
            }
            continue;
        }
        let answer = match &request {
            Value::Array(batch) => {
                if batch.iter().any(|r| r["method"] == "eth_getStorageAt") {
                    shared.batches.fetch_add(1, Ordering::SeqCst);
                }
                Value::Array(batch.iter().map(|r| respond(shared, r)).collect())
            }
            single => {
                if single["method"] == "eth_getStorageAt" {
                    shared.batches.fetch_add(1, Ordering::SeqCst);
                }
                respond(shared, single)
            }
        };
        let body = serde_json::to_vec(&answer).unwrap();
        let head = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n",
            body.len()
        );
        if stream.write_all(head.as_bytes()).is_err() || stream.write_all(&body).is_err() {
            return;
        }
    }
}

fn respond(shared: &Shared, request: &Value) -> Value {
    let id = request["id"].clone();
    let params = &request["params"];
    let result = match request["method"].as_str().unwrap() {
        "eth_getStorageAt" => state_at(shared, &params[2], false).map(|storage| {
            let slot =
                U256::from_str_radix(params[1].as_str().unwrap().trim_start_matches("0x"), 16)
                    .unwrap();
            json!(format!(
                "0x{:064x}",
                storage.get(&slot).copied().unwrap_or_default()
            ))
        }),
        "eth_call" => eth_call(shared, params),
        other => Err((-32601, format!("method {other} not found"))),
    };
    match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => {
            json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
        }
    }
}

/// What reth answers for a block it does not know: the two methods word it a little differently.
fn not_found(call: bool) -> (i64, String) {
    let canonical = if call { "canonical " } else { "" };
    (-32001, format!("block not found: {canonical}hash 0x11"))
}

/// The storage a read of `block` sees (`call`: for `eth_call`). A block given by hash is the one canonical when
/// the node started and is gone after a reorg; a number is whatever is canonical now.
fn state_at<'a>(
    shared: &'a Shared,
    block: &Value,
    call: bool,
) -> Result<&'a BTreeMap<U256, U256>, (i64, String)> {
    let read = shared.reads.fetch_add(1, Ordering::SeqCst);
    shared.blocks.lock().unwrap().push(block.clone());
    if block.is_object() {
        if shared.no_block_objects {
            return Err((-32602, "invalid block number".into()));
        }
        if shared
            .lag
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                left.checked_sub(1)
            })
            .is_ok()
        {
            return Err(not_found(call));
        }
    }
    let reorged = shared.reorg.as_ref().filter(|reorg| read >= reorg.after);
    match (block.is_object(), reorged) {
        (true, Some(reorg)) if reorg.reth => Err(not_found(call)),
        (true, Some(_)) => Err((-32000, "hash is not currently canonical".into())),
        (false, Some(reorg)) => Ok(&reorg.replacement),
        _ => Ok(&shared.storage),
    }
}

fn eth_call(shared: &Shared, params: &Value) -> Result<Value, (i64, String)> {
    shared.calls.fetch_add(1, Ordering::SeqCst);
    let open = shared.open_calls.fetch_add(1, Ordering::SeqCst) + 1;
    shared.max_open_calls.fetch_max(open, Ordering::SeqCst);
    let answer = run_call(shared, params);
    shared.open_calls.fetch_sub(1, Ordering::SeqCst);
    answer
}

fn run_call(shared: &Shared, params: &Value) -> Result<Value, (i64, String)> {
    let state = state_at(shared, &params[1], true)?;
    let calldata = hex::decode(params[0]["data"].as_str().unwrap()).unwrap();
    let slots = calldata.len() / 32;
    let first_is_zero = calldata.iter().take(32).all(|b| *b == 0);
    match shared.mode {
        CallMode::Reject => return Err((-32602, "state overrides are not supported".into())),
        CallMode::RejectFirst if !shared.refused_first.swap(true, Ordering::SeqCst) => {
            return Err((-32005, "rate limited".into()));
        }
        CallMode::GasCap(cap) if slots > cap => return Err((-32000, "out of gas".into())),
        CallMode::Hang => loop {
            thread::sleep(Duration::from_secs(1));
        },
        CallMode::Ignore => {
            return Ok(json!(format!(
                "0x{}",
                hex::encode(vec![0u8; calldata.len()])
            )));
        }
        CallMode::DelayFirst(delay) if first_is_zero => thread::sleep(delay),
        _ => {}
    }
    // The override must be the reader, set on the address being read: anything else is not this importer.
    let code = params[2]
        .as_object()
        .and_then(|overrides| overrides.values().next())
        .and_then(|account| account["code"].as_str())
        .map(|code| hex::decode(code).unwrap());
    if code.as_deref() != Some(&READER_CODE[..]) {
        return Err((-32000, "execution reverted".into()));
    }
    let empty = BTreeMap::new();
    let storage = if matches!(shared.mode, CallMode::EmptyStorage) {
        &empty
    } else {
        state
    };
    let mut reply = mini_evm::run(&READER_CODE, &calldata, storage);
    if matches!(shared.mode, CallMode::ShortReply) {
        reply.truncate(reply.len().saturating_sub(32));
    }
    Ok(json!(format!("0x{}", hex::encode(reply))))
}
