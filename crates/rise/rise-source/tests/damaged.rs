//! The recorded envelope and the shred frames on arbitrary and damaged bytes: they
//! never panic, never reserve more than a small multiple of their input, and what they accept is what was
//! written. The two ways the stream reads a frame (with the state changes passed over, with them as text) agree
//! with each other.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

use std::{
    alloc::{GlobalAlloc, Layout, System},
    cell::Cell,
    collections::{BTreeMap, HashMap},
};

use alloy::primitives::{Address, B256, Bytes, U256};
use proptest::prelude::*;
use rise_source::{
    Block, parse_envelope,
    shred::{
        RawStorage, Shred, words_of, {Frame, ShredRaw},
    },
    write_envelope,
};
use serde_json::{Value, json};

/// Counts the bytes this thread asks the allocator for.
struct Counting;

thread_local! {
    static ASKED: Cell<usize> = const { Cell::new(0) };
}

fn add(bytes: usize) {
    let _ = ASKED.try_with(|asked| asked.set(asked.get().saturating_add(bytes)));
}

// SAFETY: every call is passed to the system allocator unchanged; only a counter is kept.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        add(layout.size());
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        add(new_size);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

fn asked<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ASKED.with(|asked| asked.set(0));
    let result = f();
    (result, ASKED.with(Cell::get))
}

/// A JSON parser holds a tree of its input: a small multiple of the input and a little more.
fn within(asked: usize, input: usize) -> bool {
    asked <= 64 * input + 64 * 1024
}

// ---- generated envelopes

#[derive(Debug, Clone)]
struct LogSpec {
    address: [u8; 20],
    topics: Vec<[u8; 32]>,
    data: Vec<u8>,
}

#[derive(Debug, Clone)]
struct TxSpec {
    hash: [u8; 32],
    from: [u8; 20],
    logs: Vec<LogSpec>,
}

fn tx_spec() -> impl Strategy<Value = TxSpec> {
    let log = (
        any::<[u8; 20]>(),
        prop::collection::vec(any::<[u8; 32]>(), 0..4),
        prop::collection::vec(any::<u8>(), 0..20),
    )
        .prop_map(|(address, topics, data)| LogSpec {
            address,
            topics,
            data,
        });
    (
        any::<[u8; 32]>(),
        any::<[u8; 20]>(),
        prop::collection::vec(log, 0..4),
    )
        .prop_map(|(hash, from, logs)| TxSpec { hash, from, logs })
}

/// Where the block's log indexes begin: where a chain puts them, and the edges of 32 and 64 bits.
fn base() -> impl Strategy<Value = u64> {
    prop_oneof![
        4 => 0..1_000u64,
        1 => Just(u64::from(u32::MAX) - 2),
        1 => Just(u64::from(u32::MAX) - 1),
        1 => Just(u64::from(u32::MAX)),
        1 => Just(u64::from(u32::MAX) + 1),
        1 => Just(u64::MAX - 1),
        1 => Just(u64::MAX),
    ]
}

/// `eth_getBlockReceipts` for the transactions, log indexes counting up from `base` across the block.
fn receipts(txs: &[TxSpec], base: u64) -> Value {
    let mut next = base;
    Value::Array(
        txs.iter()
            .enumerate()
            .map(|(i, tx)| {
                let logs: Vec<Value> = tx
                    .logs
                    .iter()
                    .map(|log| {
                        let at = next;
                        next = next.wrapping_add(1);
                        json!({
                            "logIndex": format!("{at:#x}"),
                            "address": Address::from(log.address),
                            "topics": log.topics.iter().map(|t| B256::from(*t)).collect::<Vec<_>>(),
                            "data": Bytes::from(log.data.clone()),
                        })
                    })
                    .collect();
                json!({
                    "transactionIndex": format!("{i:#x}"),
                    "transactionHash": B256::from(tx.hash),
                    "from": Address::from(tx.from),
                    "logs": logs,
                })
            })
            .collect(),
    )
}

fn envelope(txs: &[TxSpec], base: u64) -> Vec<u8> {
    write_envelope(9, B256::repeat_byte(9), 1_000, &receipts(txs, base))
}

/// Whether every log index of the block fits 32 bits, which the block's `first_log_index` counts in.
fn indexes_fit(txs: &[TxSpec], base: u64) -> bool {
    let logs = txs.iter().map(|tx| tx.logs.len() as u64).sum::<u64>();
    logs == 0
        || base
            .checked_add(logs - 1)
            .is_some_and(|last| last <= u64::from(u32::MAX))
}

fn consistent(block: &Block) -> Result<(), TestCaseError> {
    for (i, tx) in block.txs.iter().enumerate() {
        prop_assert_eq!(tx.tx_index as usize, i, "transaction indexes run 0..n");
    }
    Ok(())
}

proptest! {
    /// What `write_envelope` wrote reads back as the block it was written from; a block whose log indexes
    /// leave 32 bits, the width the block keeps them in, is an error and not a panic.
    #[test]
    fn an_envelope_reads_back_what_was_written(
        txs in prop::collection::vec(tx_spec(), 0..4),
        base in base(),
    ) {
        let parsed = parse_envelope(9, &envelope(&txs, base));
        if indexes_fit(&txs, base) {
            let block = parsed.unwrap();
            prop_assert_eq!(block.txs.len(), txs.len());
            let mut next = base;
            for (tx, spec) in block.txs.iter().zip(&txs) {
                prop_assert_eq!(tx.tx_hash, B256::from(spec.hash));
                prop_assert_eq!(tx.from, Address::from(spec.from));
                prop_assert_eq!(tx.logs.len(), spec.logs.len());
                if !spec.logs.is_empty() {
                    prop_assert_eq!(u64::from(tx.first_log_index), next);
                }
                next += spec.logs.len() as u64;
            }
        } else {
            prop_assert!(parsed.is_err(), "a log index past 32 bits was accepted");
        }
    }

    #[test]
    fn arbitrary_bytes_are_an_error_or_a_block_and_reserve_little(
        bytes in prop::collection::vec(any::<u8>(), 0..400),
    ) {
        let (parsed, reserved) = asked(|| parse_envelope(9, &bytes));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
        if let Ok(block) = parsed {
            consistent(&block)?;
        }
    }

    /// A byte of a valid envelope changed, removed or added, or the text cut: nothing panics, and what is
    /// accepted has its transactions numbered 0 to n.
    #[test]
    fn a_damaged_envelope_is_an_error_or_a_consistent_block(
        txs in prop::collection::vec(tx_spec(), 0..4),
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..4u8,
    ) {
        let mut bytes = envelope(&txs, 0);
        let at = at.index(bytes.len());
        match kind {
            0 => bytes[at] ^= flip,
            1 => { bytes.remove(at); }
            2 => bytes.insert(at, flip),
            _ => bytes.truncate(at),
        }
        let (parsed, reserved) = asked(|| parse_envelope(9, &bytes));
        prop_assert!(within(reserved, bytes.len()), "{reserved} bytes for {}", bytes.len());
        if let Ok(block) = parsed {
            consistent(&block)?;
        }
    }
}

// ---- shred frames

fn word() -> impl Strategy<Value = (U256, U256)> {
    (any::<u64>(), any::<u64>()).prop_map(|(k, v)| (U256::from(k), U256::from(v)))
}

/// A frame as the node sends it, with a state change for two accounts.
fn frame_text(block: u64, idx: u32, txs: usize, words: &[(U256, U256)], hex: bool) -> String {
    let tx = json!({
        "transaction": { "hash": B256::repeat_byte(0x11), "input": "0x" },
        "receipt": { "status": "0x1", "logs": [{ "address": Address::repeat_byte(0xa1), "topics": [], "data": "0x" }] },
    });
    let storage: serde_json::Map<String, Value> = words
        .iter()
        .map(|(k, v)| (format!("{k:#x}"), Value::String(format!("{v:#x}"))))
        .collect();
    let number: Value = if hex {
        json!(format!("{block:#x}"))
    } else {
        json!(block)
    };
    json!({
        "jsonrpc": "2.0", "method": "eth_subscription",
        "params": { "subscription": "0x1", "result": {
            "blockNumber": number, "blockTimestamp": 1_700_000_000u64, "shredIdx": idx,
            "transactions": vec![tx; txs],
            "stateChanges": {
                format!("{:#x}", Address::repeat_byte(0xa1)): { "storage": storage },
                format!("{:#x}", Address::repeat_byte(0xa2)): { "storage": {} },
            },
        } },
    })
    .to_string()
}

/// The two readings of one frame's text, as the stream's passes make them: the shred as a whole, and the
/// shred with its state changes kept as text.
fn passes(text: &str) -> (Option<Shred>, Option<ShredRaw<'_>>) {
    let parsed = serde_json::from_str::<Frame<Shred>>(text)
        .ok()
        .filter(|f| !f.error)
        .map(|f| f.params.result);
    let raw = serde_json::from_str::<Frame<ShredRaw<'_>>>(text)
        .ok()
        .filter(|f| !f.error)
        .map(|f| f.params.result);
    (parsed, raw)
}

/// The accounts' words as a whole decode of `stateChanges` reads them: what `RawStorage::words` must give.
fn all_words(state: &str) -> Option<BTreeMap<Address, HashMap<U256, U256>>> {
    #[derive(serde::Deserialize)]
    struct Account {
        #[serde(default)]
        storage: HashMap<U256, U256>,
    }
    let all: BTreeMap<Address, Account> = serde_json::from_str(state).ok()?;
    Some(all.into_iter().map(|(a, c)| (a, c.storage)).collect())
}

/// Everything the two readings must agree on, and what the raw one's words are.
fn agree(text: &str) -> Result<(), TestCaseError> {
    let (parsed, raw) = passes(text);
    if let Some(parsed) = &parsed {
        let raw = raw
            .as_ref()
            .expect("a frame the parsed pass reads, the raw pass reads");
        prop_assert_eq!(
            (
                parsed.block_number,
                parsed.block_timestamp,
                parsed.shred_idx,
                &parsed.transactions
            ),
            (
                raw.block_number,
                raw.block_timestamp,
                raw.shred_idx,
                &raw.transactions
            )
        );
        // One scan for two accounts fails exactly when a scan for either fails, a whole decode or not.
        if let Some(state) = raw.state_changes {
            let (a1, a2) = (Address::repeat_byte(0xa1), Address::repeat_byte(0xa2));
            let storage = RawStorage::new(state.get());
            prop_assert_eq!(
                words_of(state.get(), [a2, a1]).is_ok(),
                storage.words(a1).is_ok() && storage.words(a2).is_ok()
            );
        }
        // The words of an account, read from the text kept, are the words a whole decode builds.
        if let Some(state) = raw.state_changes
            && let Some(all) = all_words(state.get())
        {
            let storage = RawStorage::new(state.get());
            for account in [
                Address::repeat_byte(0xa1),
                Address::repeat_byte(0xa2),
                Address::repeat_byte(0xa3),
            ] {
                let want = all.get(&account).cloned().unwrap_or_default();
                prop_assert_eq!(storage.words(account).unwrap(), want);
            }
            // One scan for two of them (the later one first) gives the same words.
            let (a1, a2) = (Address::repeat_byte(0xa1), Address::repeat_byte(0xa2));
            let [second, first] = words_of(state.get(), [a2, a1]).unwrap();
            prop_assert_eq!(first, all.get(&a1).cloned().unwrap_or_default());
            prop_assert_eq!(second, all.get(&a2).cloned().unwrap_or_default());
        }
    }
    Ok(())
}

proptest! {
    #[test]
    fn the_readings_of_a_frame_agree(
        block in prop_oneof![any::<u64>(), Just(u64::MAX), Just(0u64)],
        idx in any::<u32>(),
        txs in 0..3usize,
        words in prop::collection::vec(word(), 0..4),
        hex in any::<bool>(),
    ) {
        let text = frame_text(block, idx, txs, &words, hex);
        let (parsed, raw) = passes(&text);
        let parsed = parsed.expect("a frame as the node sends it");
        prop_assert_eq!((parsed.block_number, parsed.shred_idx, parsed.transactions.len()), (block, idx, txs));
        let state = raw.unwrap().state_changes.unwrap();
        let kept = RawStorage::new(state.get()).words(Address::repeat_byte(0xa1)).unwrap().len();
        prop_assert!(kept <= words.len());
        agree(&text)?;
    }

    #[test]
    fn a_damaged_frame_never_panics_and_the_readings_still_agree(
        words in prop::collection::vec(word(), 0..4),
        at in any::<prop::sample::Index>(),
        flip in 1..=255u8,
        kind in 0..4u8,
    ) {
        let mut bytes = frame_text(7, 3, 1, &words, false).into_bytes();
        let at = at.index(bytes.len());
        match kind {
            0 => bytes[at] ^= flip,
            1 => { bytes.remove(at); }
            2 => bytes.insert(at, flip),
            _ => bytes.truncate(at),
        }
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let (_, reserved) = asked(|| agree(&text));
        prop_assert!(within(reserved, text.len()), "{reserved} bytes for {}", text.len());
        // And the pass that reads a value first, then a shred from it.
        if let Ok(value) = serde_json::from_str::<Value>(&text)
            && let Some(result) = value.pointer("/params/result")
        {
            let _ = serde::Deserialize::deserialize(result).map(|_: Shred| ());
        }
    }

    #[test]
    fn arbitrary_text_is_a_frame_or_not_and_reserves_little(
        text in "[ -~\\n]{0,400}",
        account in any::<[u8; 20]>(),
    ) {
        let (_, reserved) = asked(|| {
            let _ = agree(&text);
            let _ = RawStorage::new(&text).words(Address::from(account));
        });
        prop_assert!(within(reserved, text.len()), "{reserved} bytes for {}", text.len());
    }
}

/// The input the property above found: a receipt whose only log is indexed `u64::MAX`.
#[test]
fn a_log_index_of_u64_max_is_an_error_not_a_panic() {
    let receipts = json!([{
        "transactionIndex": "0x0",
        "transactionHash": B256::ZERO,
        "from": Address::ZERO,
        "logs": [{ "logIndex": "0xffffffffffffffff", "address": Address::ZERO, "topics": [], "data": "0x" }],
    }]);
    let bytes = write_envelope(9, B256::ZERO, 1, &receipts);
    assert!(parse_envelope(9, &bytes).is_err());
}
