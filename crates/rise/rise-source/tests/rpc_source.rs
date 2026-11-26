//! The RPC source: the pure block builder against the fixture, and one opt-in network test.
#![allow(clippy::unwrap_used, missing_docs)]

use rise_source::{Block, BlockSource, RpcSource, SourceError};
use serde_json::{Value, json, value::to_raw_value};

/// `rise_source::block_from_rpc` over values, which is how these tests build and break the two results.
fn block_from_rpc(number: u64, receipts: &Value, header: &Value) -> Result<Block, SourceError> {
    rise_source::block_from_rpc(
        number,
        &to_raw_value(receipts).unwrap(),
        &to_raw_value(header).unwrap(),
    )
}

/// A parent hash for the headers that do not test it.
const PARENT: &str = "0x1111111111111111111111111111111111111111111111111111111111111111";

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/26708390.json"
);

fn fixture() -> Value {
    serde_json::from_slice(&std::fs::read(FIXTURE).unwrap()).unwrap()
}

/// A header's `transactions` list of `n` hashes; the fixture block has 39.
fn hashes(n: usize) -> Value {
    json!(vec!["0x00"; n])
}

fn fixture_header(v: &Value) -> Value {
    json!({ "hash": v["hash"], "parentHash": PARENT, "timestamp": "0x6af30fa5", "number": "0x19789a6", "transactions": hashes(39) })
}

#[test]
fn null_receipts_is_not_yet_available() {
    let r = block_from_rpc(5, &Value::Null, &Value::Null);
    assert!(matches!(r, Err(SourceError::NotYetAvailable(5))));
}

#[test]
fn null_header_is_not_yet_available() {
    let v = fixture();
    let r = block_from_rpc(26_708_390, &v["receipts"], &Value::Null);
    assert!(matches!(r, Err(SourceError::NotYetAvailable(26_708_390))));
}

#[test]
fn builds_block_from_fixture_parts() {
    let v = fixture();
    let b = block_from_rpc(26_708_390, &v["receipts"], &fixture_header(&v)).unwrap();
    assert_eq!((b.txs.len(), b.timestamp), (39, 0x6af3_0fa5));
}

fn is_malformed(r: Result<rise_source::Block, SourceError>) -> bool {
    matches!(
        r,
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    )
}

/// A node can answer with a prefix of the receipts; the indexes are still contiguous from zero.
#[test]
fn fewer_receipts_than_header_transactions_is_malformed() {
    let v = fixture();
    let short = Value::Array(v["receipts"].as_array().unwrap()[..38].to_vec());
    assert!(is_malformed(block_from_rpc(
        26_708_390,
        &short,
        &fixture_header(&v)
    )));
}

#[test]
fn empty_receipts_for_a_block_with_transactions_is_malformed() {
    let v = fixture();
    assert!(is_malformed(block_from_rpc(
        26_708_390,
        &json!([]),
        &fixture_header(&v)
    )));
}

#[test]
fn header_without_transactions_is_malformed() {
    let v = fixture();
    let header = json!({ "hash": v["hash"], "parentHash": PARENT, "timestamp": "0x6af30fa5", "number": "0x19789a6" });
    assert!(is_malformed(block_from_rpc(
        26_708_390,
        &v["receipts"],
        &header
    )));
}

#[test]
fn header_for_another_block_is_malformed() {
    let v = fixture();
    let header = json!({ "hash": v["hash"], "parentHash": PARENT, "timestamp": "0x1", "number": "0x1", "transactions": hashes(39) });
    assert!(matches!(
        block_from_rpc(26_708_390, &v["receipts"], &header),
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    ));
}

/// The two requests are separate round trips; a reorg between them would pair one block's receipts with
/// another block's header.
#[test]
fn receipts_from_another_block_hash_are_malformed() {
    let v = fixture();
    let other = "0x00000000000000000000000000000000000000000000000000000000000000aa";
    let header = json!({ "hash": other, "parentHash": PARENT, "timestamp": "0x6af30fa5", "number": "0x19789a6", "transactions": hashes(39) });
    assert!(matches!(
        block_from_rpc(26_708_390, &v["receipts"], &header),
        Err(SourceError::Malformed {
            block: 26_708_390,
            ..
        })
    ));
}

#[tokio::test]
#[ignore = "network: hits the archive RPC"]
async fn live_block_matches_fixture() {
    let mut src = RpcSource::new("https://archive.rpc.risechain.com".parse().unwrap());
    let b = src.block(26_708_390).await.unwrap();
    let want = rise_source::parse_envelope(26_708_390, &std::fs::read(FIXTURE).unwrap()).unwrap();
    assert_eq!(b, want);
}

/// A block's receipts are megabytes of JSON at peak (2.5 MB measured, 160 KB compressed): the source must
/// ask for a compressed answer, or a modest link cannot follow the chain.
#[tokio::test]
async fn requests_ask_for_a_compressed_answer() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (seen_tx, mut seen) = tokio::sync::mpsc::unbounded_channel::<String>();
    // Answers every JSON-RPC request with a null result and reports the request's head.
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seen = seen_tx.clone();
            tokio::spawn(async move {
                let mut bytes = Vec::new();
                let mut chunk = [0u8; 4096];
                loop {
                    let n = socket.read(&mut chunk).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    bytes.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&bytes).to_lowercase();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length: usize = head
                        .lines()
                        .find_map(|line| line.strip_prefix("content-length:"))
                        .map_or(0, |v| v.trim().parse().unwrap());
                    if body.len() < length {
                        continue;
                    }
                    let id = body.split("\"id\":").nth(1).unwrap();
                    let id: String = id.chars().take_while(char::is_ascii_digit).collect();
                    let answer = format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":null}}");
                    let response = format!(
                        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{answer}",
                        answer.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                    let _ = seen.send(head.to_owned());
                    bytes.clear();
                }
            });
        }
    });

    let mut source = RpcSource::new(url.parse().unwrap());
    assert!(matches!(
        source.block(7).await,
        Err(SourceError::NotYetAvailable(7))
    ));
    let head = seen.recv().await.unwrap();
    let encodings = head
        .lines()
        .find_map(|line| line.strip_prefix("accept-encoding:"))
        .unwrap_or_default();
    assert!(encodings.contains("gzip"), "request head: {head}");
}

/// Two transactions: the first with one log at index 0, the second with logs at `second`.
fn two_receipts(second: [u64; 2]) -> (Value, Value) {
    let hash = format!("0x{}", "ab".repeat(32));
    let log = |index: u64| {
        json!({ "logIndex": format!("0x{index:x}"), "address": format!("0x{}", "11".repeat(20)),
                "topics": [], "data": "0x" })
    };
    let receipt = |index: u64, from: u8, logs: Vec<Value>| {
        json!({ "transactionIndex": format!("0x{index:x}"), "transactionHash": format!("0x{}", "cd".repeat(32)),
                "blockHash": hash, "from": format!("0x{}", format!("{from:02x}").repeat(20)), "logs": logs })
    };
    let receipts = json!([
        receipt(0, 1, vec![log(0)]),
        receipt(1, 2, vec![log(second[0]), log(second[1])]),
    ]);
    let header = json!({ "hash": hash, "parentHash": PARENT, "timestamp": "0x1", "number": "0x5", "transactions": hashes(2) });
    (receipts, header)
}

#[test]
fn receipts_give_the_sender_and_the_first_log_index() {
    let (receipts, header) = two_receipts([3, 4]);
    let b = block_from_rpc(5, &receipts, &header).unwrap();
    assert_eq!(b.txs[0].from, alloy::primitives::Address::repeat_byte(1));
    assert_eq!(
        (b.txs[1].from, b.txs[1].first_log_index),
        (alloy::primitives::Address::repeat_byte(2), 3)
    );
}

#[test]
fn a_receipt_whose_logs_are_not_consecutive_is_malformed() {
    let (receipts, header) = two_receipts([3, 5]);
    let r = block_from_rpc(5, &receipts, &header);
    assert!(
        matches!(r, Err(SourceError::Malformed { block: 5, .. })),
        "{r:?}"
    );
}

#[test]
fn the_headers_parent_hash_is_carried_and_required() {
    let v = fixture();
    let parent = alloy::primitives::B256::repeat_byte(0x22);
    let mut header = fixture_header(&v);
    header["parentHash"] = json!(parent);
    let block = block_from_rpc(26_708_390, &v["receipts"], &header).unwrap();
    assert_eq!(block.parent_hash, Some(parent));
    // A node that gives no parent hash is malformed, not unchecked.
    header.as_object_mut().unwrap().remove("parentHash");
    assert!(is_malformed(block_from_rpc(
        26_708_390,
        &v["receipts"],
        &header
    )));
}

#[test]
fn a_receipt_without_a_block_hash_is_malformed() {
    let mut v = fixture();
    let header = fixture_header(&v);
    v["receipts"][3]
        .as_object_mut()
        .unwrap()
        .remove("blockHash");
    assert!(is_malformed(block_from_rpc(
        26_708_390,
        &v["receipts"],
        &header
    )));
}
