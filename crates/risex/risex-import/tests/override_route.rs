//! `RpcStorage` through an `eth_call` override: against a fake node that runs the reader's bytes, and that
//! can ignore, reject, cap, stall or shorten its answers.
#![allow(clippy::unwrap_used, missing_docs)]

mod fake_node;
mod mini_evm;

use alloy::eips::BlockId;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use alloy::primitives::{Address, B256, U256, uint};
use fake_node::{CallMode, FakeNode};
use risex_import::{
    import::{Route, RpcStorage, Storage},
    reader::{OVERRIDE_CHUNK, is_untrusted},
    state::Patient,
};

const CONTRACT: Address = Address::repeat_byte(0x11);

/// Slot `i * 3` holds `i + 1` for `i` below 130,000: distinct words, and a third of the slots hold one.
fn storage() -> BTreeMap<U256, U256> {
    (0..130_000u64)
        .map(|i| (U256::from(i * 3), U256::from(i + 1)))
        .collect()
}

fn slots(n: u64) -> Vec<U256> {
    (0..n).map(U256::from).collect()
}

fn expected(map: &BTreeMap<U256, U256>, slots: &[U256]) -> Vec<U256> {
    slots
        .iter()
        .map(|slot| map.get(slot).copied().unwrap_or_default())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_override_route_reads_every_slot_in_order() {
    let (map, asked) = (storage(), slots(130_000));
    let node = FakeNode::start(map.clone(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    let words = rpc.words(CONTRACT, &asked).unwrap();
    assert_eq!(words, expected(&map, &asked));
    assert_eq!(
        node.calls(),
        16,
        "130,000 slots spread over the 16 calls in flight"
    );
    assert!(node.max_calls_in_flight() <= 16);
    assert_eq!(rpc.route(), Route::Override);
}

#[tokio::test(flavor = "multi_thread")]
async fn calls_that_finish_out_of_order_keep_the_slot_order() {
    let (map, asked) = (storage(), slots(130_000));
    // The call whose first slot is zero, the first chunk, answers 300 ms after the others.
    let node = FakeNode::start(
        map.clone(),
        CallMode::DelayFirst(Duration::from_millis(300)),
    );
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_gas_cap_shrinks_the_chunk_and_the_words_are_complete() {
    let (map, asked) = (storage(), slots(60_000));
    // 60,000 slots spread over 16 calls are 3,750 a call, which the cap of 3,000 refuses.
    let node = FakeNode::start(map.clone(), CallMode::GasCap(3_000));
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(rpc.chunk(), 1_875, "the 3,750 sent, halved once");
    assert_eq!(rpc.route(), Route::Override);
    assert!(node.max_calls_in_flight() <= 16);
}

#[tokio::test(flavor = "multi_thread")]
async fn one_error_answer_does_not_shrink_the_calls() {
    let (map, asked) = (storage(), slots(60_000));
    // The first call is refused once, as a rate limit would: it is asked again and read, and the size stays.
    let node = FakeNode::start(map.clone(), CallMode::RejectFirst);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(rpc.chunk(), OVERRIDE_CHUNK);
    assert_eq!(rpc.route(), Route::Override);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_refused_pass_stops_at_its_first_refusal() {
    let (map, asked) = (storage(), slots(130_000));
    let node = FakeNode::start(map.clone(), CallMode::Reject);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(rpc.route(), Route::Batches);
    // Passes of 8,125, 4,062, 2,031, 1,015 and 1,000 slots a call would send 370 calls if each ran to its end.
    assert!(node.calls() < 200, "{} calls", node.calls());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_rejects_the_override_falls_back_to_batches() {
    let (map, asked) = (storage(), slots(5_000));
    let node = FakeNode::start(map.clone(), CallMode::Reject);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(rpc.route(), Route::Batches);
    assert_eq!(
        node.batches(),
        51,
        "5,000 slots in batches of 100, and the implementation slot read before the first override call"
    );
    // The next read goes straight to batches.
    let calls = node.calls();
    rpc.words(CONTRACT, &asked).unwrap();
    assert_eq!(node.calls(), calls);
}

#[tokio::test(flavor = "multi_thread")]
async fn batches_alone_never_send_an_eth_call() {
    let (map, asked) = (storage(), slots(1_000));
    let node = FakeNode::start(map.clone(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7)).with_route(Route::Batches);
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(node.calls(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_ignores_the_override_fails_the_spot_check() {
    // Slot 0 holds 1, and a node that ignores the override answers 0 for it.
    let node = FakeNode::start(storage(), CallMode::Ignore);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    let error = format!("{:#}", rpc.words(CONTRACT, &slots(4_000)).unwrap_err());
    assert!(error.contains("disagrees with eth_getStorageAt"), "{error}");
    assert!(error.contains("0x0"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reply_of_the_wrong_length_is_an_error() {
    let node = FakeNode::start(storage(), CallMode::ShortReply);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    let error = format!("{:#}", rpc.words(CONTRACT, &slots(4_000)).unwrap_err());
    assert!(
        error.contains("expected 102400 bytes (3200 words), got 102368"),
        "{error}"
    );
    assert_eq!(
        rpc.route(),
        Route::Override,
        "a wrong answer is not a rejection"
    );
    assert_eq!(
        node.calls(),
        2,
        "the node would answer the same again: no retry"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_never_answers_an_override_call_fails_the_read() {
    let node = FakeNode::start(storage(), CallMode::Hang);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7))
        .with_batch_timeout(Duration::from_millis(200));
    let started = Instant::now();
    let error = format!("{:#}", rpc.words(CONTRACT, &slots(4_000)).unwrap_err());
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert!(error.contains("no answer within"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_that_one_wave_of_batches_covers_stays_on_batches() {
    // 3,199 slots are 32 batches of at most 100: one round trip, which an override call and its spot check
    // (two) cannot beat.
    let (map, asked) = (storage(), slots(3_199));
    let node = FakeNode::start(map.clone(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(node.calls(), 0);
    assert_eq!(node.batches(), 32);
    assert_eq!(
        rpc.route(),
        Route::Override,
        "the route is not given up, the read is just small"
    );
    // One slot more is past the wave, and goes by override.
    let asked = slots(3_200);
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(node.calls(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_is_not_cut_below_one_wave_of_batches() {
    // 4,000 slots: past the threshold, and 4,000 / 16 is under 3,200, so calls of 3,200 and 800.
    let (map, asked) = (storage(), slots(4_000));
    let node = FakeNode::start(map.clone(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(node.calls(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_body_size_limit_shrinks_the_calls_like_a_gas_cap() {
    let (map, asked) = (storage(), slots(60_000));
    // 60,000 slots spread over 16 calls are 3,750 a call, a body of about 250 KB; the proxy takes 100 KB.
    let node = FakeNode::start(map.clone(), CallMode::BodyLimit(100_000));
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert!(node.refused() > 0);
    assert_eq!(
        rpc.chunk(),
        1_000,
        "3,750 halved to 1,875, then to the floor of 1,000"
    );
    assert_eq!(rpc.route(), Route::Override);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_proxy_that_refuses_every_call_falls_back_to_batches() {
    let (map, asked) = (storage(), slots(5_000));
    // Even 1,000 slots are a body of about 66 KB.
    let node = FakeNode::start(map.clone(), CallMode::BodyLimit(1_000));
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
    assert_eq!(rpc.route(), Route::Batches);
}

/// Slots 1, 4, 7, ...: zero in the real storage (it holds words at multiples of 3), so a node that reads empty
/// storage answers exactly what an honest one does, and only a word known from before can tell them apart.
fn zero_slots() -> Vec<U256> {
    (0..4_000u64).map(|i| U256::from(i * 3 + 1)).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_node_that_reads_empty_storage_is_caught_by_a_word_read_earlier() {
    let node = FakeNode::start(storage(), CallMode::EmptyStorage);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    // A small read goes by batches and finds slot 3 holding 2: that word is remembered.
    assert_eq!(
        rpc.words(CONTRACT, &[U256::from(3)]).unwrap(),
        [U256::from(2)]
    );
    let error = rpc.words(CONTRACT, &zero_slots()).unwrap_err();
    assert!(format!("{error:#}").contains("disagrees"), "{error:#}");
    assert!(is_untrusted(&error), "an untrusted answer is not retried");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_remembered_word_does_not_trouble_an_honest_node() {
    let node = FakeNode::start(storage(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    assert_eq!(
        rpc.words(CONTRACT, &[U256::from(3)]).unwrap(),
        [U256::from(2)]
    );
    let zeros = zero_slots();
    assert_eq!(
        rpc.words(CONTRACT, &zeros).unwrap(),
        vec![U256::ZERO; zeros.len()]
    );
    assert!(node.calls() > 0, "the read went by override");
}

#[tokio::test(flavor = "multi_thread")]
async fn only_an_answer_that_cannot_be_trusted_is_untrusted() {
    // A wrong length is untrusted; a node that never answers is not (it may answer next time).
    let node = FakeNode::start(storage(), CallMode::ShortReply);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    assert!(is_untrusted(
        &rpc.words(CONTRACT, &slots(4_000)).unwrap_err()
    ));
    let node = FakeNode::start(storage(), CallMode::Hang);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7))
        .with_batch_timeout(Duration::from_millis(200));
    assert!(!is_untrusted(
        &rpc.words(CONTRACT, &slots(4_000)).unwrap_err()
    ));
}

const HASH: B256 = B256::repeat_byte(0xab);

/// Words that differ from `storage()` at every slot that holds one.
fn replaced_storage() -> BTreeMap<U256, U256> {
    storage()
        .into_iter()
        .map(|(slot, word)| (slot, word + U256::from(1_000_000)))
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn every_read_of_an_import_names_its_block_by_hash() {
    let node = FakeNode::start(storage(), CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::hash_canonical(HASH));
    // A read by override with its spot check, and a small one by batches.
    rpc.words(CONTRACT, &slots(4_000)).unwrap();
    rpc.words(CONTRACT, &slots(10)).unwrap();
    let blocks = node.blocks();
    assert!(blocks.len() > 4, "{blocks:?}");
    let want = serde_json::json!({"blockHash": HASH, "requireCanonical": true});
    assert!(blocks.iter().all(|block| *block == want), "{blocks:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_reorg_during_a_read_fails_it_and_is_not_retried() {
    // The canonical block is replaced after the third read of the node.
    let node = FakeNode::start_reorging(storage(), replaced_storage(), (3, false));
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::hash_canonical(HASH));
    let started = Instant::now();
    let error = rpc.words(CONTRACT, &slots(130_000)).unwrap_err();
    assert!(is_untrusted(&error), "{error:#}");
    assert!(format!("{error:#}").contains("canonical"), "{error:#}");
    // Nothing waits: the same answer would come again.
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
    // `Patient` does not sleep on it either.
    let mut patient = Patient::new(node.url, BlockId::hash_canonical(HASH));
    let started = Instant::now();
    assert!(patient.words(CONTRACT, &slots(10)).is_err());
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}

/// reth does not say "canonical" for a block a reorg replaced (a read by hash does not check): it says it does not
/// know the block. That answer is asked again for a few seconds, a lagging replica being the other cause, and then
/// it is the reorg's: `Patient` gives up on it at once, where it would wait an hour on any other error.
#[tokio::test(flavor = "multi_thread")]
async fn a_block_the_node_does_not_know_is_asked_again_and_then_fails_as_a_reorg() {
    let node = FakeNode::start_reorging(storage(), replaced_storage(), (3, true));
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::hash_canonical(HASH));
    let started = Instant::now();
    let error = rpc.words(CONTRACT, &slots(130_000)).unwrap_err();
    assert!(is_untrusted(&error), "{error:#}");
    assert!(
        format!("{error:#}").contains("block not found"),
        "{error:#}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    let mut patient = Patient::new(node.url, BlockId::hash_canonical(HASH));
    let started = Instant::now();
    assert!(is_untrusted(
        &patient.words(CONTRACT, &slots(10)).unwrap_err()
    ));
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_replica_that_has_not_seen_the_block_yet_is_asked_again() {
    let (map, asked) = (storage(), slots(10));
    let node = FakeNode::start_lagging(map.clone(), 2);
    let mut rpc = RpcStorage::new(node.url, BlockId::hash_canonical(HASH));
    assert_eq!(rpc.words(CONTRACT, &asked).unwrap(), expected(&map, &asked));
}

/// A node that takes no block as an object answers every read with an invalid parameter: nothing will change
/// that, so the read fails at once, on either route, and does not wait.
#[tokio::test(flavor = "multi_thread")]
async fn a_node_without_eip_1898_fails_at_once() {
    let node = FakeNode::start_without_block_objects(storage());
    let mut rpc = RpcStorage::new(node.url, BlockId::hash_canonical(HASH));
    for read in [slots(10), slots(4_000)] {
        let started = Instant::now();
        let error = rpc.words(CONTRACT, &read).unwrap_err();
        assert!(is_untrusted(&error), "{error:#}");
        assert!(started.elapsed() < Duration::from_secs(1), "{error:#}");
    }
}

/// The EIP-1967 slot: the word a first override read of a contract is checked against.
const IMPLEMENTATION: U256 =
    uint!(0x360894a13ba1a3210667c828492db98dca3e2076cc3735a920a3ca505d382bbc_U256);

#[tokio::test(flavor = "multi_thread")]
async fn the_first_override_read_of_a_contract_is_checked_against_its_implementation_slot() {
    // A node that reads empty storage answers zeros for slots that are zero in the real storage too, and nothing has
    // been read of the contract before: only the proxy's implementation slot, set in the real storage, can tell.
    let mut map = storage();
    map.insert(IMPLEMENTATION, U256::from(0xabcd));
    let node = FakeNode::start(map.clone(), CallMode::EmptyStorage);
    let mut rpc = RpcStorage::new(node.url, BlockId::number(7));
    let error = rpc.words(CONTRACT, &zero_slots()).unwrap_err();
    assert!(format!("{error:#}").contains("disagrees"), "{error:#}");
    assert!(is_untrusted(&error));
    // An honest node answers, and the slot is read once per contract.
    let node = FakeNode::start(map, CallMode::Honor);
    let mut rpc = RpcStorage::new(node.url.clone(), BlockId::number(7));
    let zeros = zero_slots();
    assert_eq!(
        rpc.words(CONTRACT, &zeros).unwrap(),
        vec![U256::ZERO; zeros.len()]
    );
    let batches = node.batches();
    rpc.words(CONTRACT, &zeros).unwrap();
    assert_eq!(
        node.batches() - batches,
        2,
        "only the spot checks of two calls"
    );
}
