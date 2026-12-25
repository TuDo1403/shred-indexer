//! A mark the reducer raises is set from the storage words of its shred (pending) and from the node's
//! storage at its block (sealed).
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use std::{
    collections::HashMap,
    future::pending,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use alloy::{
    primitives::{Address, B256, Log, U256, Uint},
    sol_types::SolEvent,
};
use common::{
    ALICE, PM, RunReport, SNAPSHOT_HASH, START, TOKEN, VecSource, paths, shreds, start_from,
    with_snapshot_block,
};
use rise_engine::run::run;
use rise_source::{
    Block, TxLogs,
    shred::{RawStorage, StreamItem},
};
use risex_abi::RisexEvents::PlaceOrder;
use risex_config::Emitters;
use risex_indexer::glue::{ExactFiles, NodeReads, RisexGlue};
use risex_layout::{fields::Slots, layout::Layout, roots::Roots};
use risex_state::{
    book::Book,
    gaps::Gaps,
    state::{Contracts, Funding, Market, State},
};
use tokio::sync::mpsc;

const OM: Address = Address::repeat_byte(2);
const MARKET: u16 = 1;
const USER: u32 = 9;

/// The node: the words it stores (or the failure it answers with), and how many reads it was asked for.
#[derive(Clone)]
struct Chain {
    words: HashMap<(Address, U256), U256>,
    fail: bool,
    reads: Arc<AtomicUsize>,
}

impl Chain {
    fn new(words: HashMap<(Address, U256), U256>, fail: bool) -> Self {
        Self {
            words,
            fail,
            reads: Arc::default(),
        }
    }
}

impl NodeReads for Chain {
    async fn book_config(&self, _: u16, _: B256) -> eyre::Result<(u64, u64)> {
        Err(eyre::eyre!("no market is opened"))
    }

    async fn storage_word(&self, contract: Address, slot: U256, _: B256) -> eyre::Result<U256> {
        self.reads.fetch_add(1, Ordering::Relaxed);
        if self.fail {
            return Err(eyre::eyre!("the node does not serve this block yet"));
        }
        Ok(self
            .words
            .get(&(contract, slot))
            .copied()
            .unwrap_or_default())
    }
}

/// Market 1 with a book and no oracle, Alice as user 9: a resting placement of hers is marked `RestingGap`.
fn state() -> State {
    let c = Address::repeat_byte;
    let mut s = State::new(Contracts {
        perps_manager: PM,
        orders_manager: OM,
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
    s.set_market(
        MARKET,
        Market {
            step_size: 1_000_000_000_000_000,
            step_price: 10_000_000_000_000,
            max_leverage: 20,
            maintenance_margin_factor: U256::ZERO,
            quote_token: TOKEN,
            open_interest: 0,
            funding: Funding::default(),
        },
    );
    s.set_book(
        MARKET,
        Book::new(1_000_000_000_000_000, 10_000_000_000_000, 0),
    );
    s.register(ALICE, USER);
    s.set_token_decimals(TOKEN, 6);
    s
}

/// Alice's resting placement in market 1.
fn placement() -> Block {
    placement_at(START)
}

/// The same placement in block `number`.
fn placement_at(number: u64) -> Block {
    let mut e = PlaceOrder {
        protocol: PM,
        marketId: MARKET,
        // A slot of its own above bit 34, so that blocks do not place one order twice.
        orderId: Uint::from(((number - START) << 34) | (u64::from(USER) << 2) | 1),
        ..Default::default()
    };
    e.orderParams.sizeSteps = 2;
    e.orderParams.priceTicks = Uint::from(103 * 100_000u32);
    Block {
        parent_hash: None,
        number,
        hash: B256::repeat_byte(number as u8),
        timestamp: 1_000 + number,
        txs: vec![TxLogs {
            tx_index: 0,
            tx_hash: B256::repeat_byte(0x40),
            from: ALICE,
            first_log_index: 0,
            logs: vec![Log {
                address: OM,
                data: e.encode_log_data(),
            }],
        }],
    }
}

fn files() -> ExactFiles {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../audit");
    ExactFiles {
        roots: format!("{dir}/roots.toml").into(),
        layout: format!("{dir}/layout/layout.json").into(),
    }
}

/// The perps manager's slot of Alice's gaps in market 1, and the word stored there: bid 5, ask 7.
fn gaps_word() -> ((Address, U256), U256) {
    let f = files();
    let (roots, layout) = (
        Roots::load(&f.roots).unwrap(),
        Layout::load(&f.layout).unwrap(),
    );
    let slots = Slots {
        roots: &roots,
        layout: &layout,
        perps_manager: PM,
        collateral_manager: Address::repeat_byte(3),
    };
    let slot = slots.gaps(MARKET, USER).unwrap();
    ((PM, slot), U256::from(5) | (U256::from(7) << 128))
}

/// That word as a shred's `stateChanges` text, or a shred that lists no word.
fn storage(listed: bool) -> RawStorage {
    let ((_, slot), word) = gaps_word();
    let storage = if listed {
        format!(r#""{slot:#x}":"{word:#x}""#)
    } else {
        String::new()
    };
    RawStorage::new(&format!(r#"{{"{PM:#x}":{{"storage":{{{storage}}}}}}}"#))
}

async fn follow(dir: &Path, storage: RawStorage, chain: &Chain) -> RunReport {
    follow_blocks(dir, state(), vec![placement()], storage, chain).await
}

async fn follow_blocks(
    dir: &Path,
    start: State,
    blocks: Vec<Block>,
    storage: RawStorage,
    chain: &Chain,
) -> RunReport {
    follow_shreds(dir, start, blocks, &[Some(storage)], chain).await
}

/// As `follow_blocks`, the shreds' texts taken in turn from `storages` (`None`: no text).
async fn follow_shreds(
    dir: &Path,
    start: State,
    blocks: Vec<Block>,
    storages: &[Option<RawStorage>],
    chain: &Chain,
) -> RunReport {
    assert!(
        !storages.is_empty(),
        "the texts are cycled over the shreds: give at least one"
    );
    let snapshot = dir.join("in.snap");
    rise_store::write(
        &snapshot,
        &risex_state::reducer_version(),
        4153,
        START - 1,
        SNAPSHOT_HASH,
        999,
        &start,
    )
    .unwrap();
    let start = start_from(Some(&snapshot), None);
    let (tx, rx) = mpsc::channel(8);
    for (shred, storage) in shreds(&blocks).into_iter().zip(storages.iter().cycle()) {
        let now = std::time::Instant::now();
        tx.send(StreamItem::Shred {
            shred,
            recv: now,
            parsed: now,
            storage: storage.clone(),
        })
        .await
        .unwrap();
    }
    drop(tx);
    let tracked = Emitters::parse(&format!(
        "chain_id = 4153\n[emitters]\norders_manager = \"{OM}\"\nperps_manager = \"{PM}\""
    ))
    .unwrap();
    let glue = RisexGlue::new(chain.clone(), tracked, common::no_implementations())
        .with_exact(Some(files()));
    let source = VecSource {
        blocks: with_snapshot_block(blocks),
        latency: common::POLL,
    };
    run(
        &paths(dir),
        &common::options(),
        start,
        rx,
        source,
        Arc::new(glue),
        tokio::time::sleep(Duration::from_secs(5)),
        pending(),
        None,
    )
    .await
    .unwrap()
}

#[test]
fn a_resting_gap_mark_is_settled_from_the_shreds_words() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let chain = Chain::new(HashMap::new(), true);
        let report = follow(dir.path(), storage(true), &chain).await;
        assert_eq!(report.inexact.get("RestingGap"), Some(&1), "{report:?}");
        assert_eq!((report.exact_patched, report.exact_unpatched), (1, 0));
    });
}

#[test]
fn a_shred_without_the_word_leaves_the_mark() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let chain = Chain::new(HashMap::new(), true);
        let report = follow(dir.path(), storage(false), &chain).await;
        assert_eq!((report.exact_patched, report.exact_unpatched), (0, 1));
    });
}

/// Both sides settle the mark, one from the shred and one from the node, and end in the same state.
#[test]
fn the_sealed_state_is_settled_from_the_node_and_equals_the_pending_state() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let (key, word) = gaps_word();
        let chain = Chain::new(HashMap::from([(key, word)]), false);
        let report = follow(dir.path(), storage(true), &chain).await;
        assert_eq!(
            (report.exact_patched, report.exact_unpatched),
            (1, 0),
            "{report:?}"
        );
        assert_eq!(
            (report.sealed_exact_patched, report.sealed_exact_unpatched),
            (1, 0),
            "{report:?}"
        );
        assert!(report.states_equal, "{report:?}");
        assert!(chain.reads.load(Ordering::Relaxed) >= 1);
    });
}

/// Alice's resting placement in a shred of its own, and then a deposit of hers in the next: the second shred
/// marks nothing and carries words.
fn placement_then_deposit() -> Block {
    let mut block = placement();
    let mut deposit = common::deposit(0x41, ALICE);
    deposit.tx_index = 1;
    block.txs.push(deposit);
    block
}

/// A shred whose frame had no `stateChanges` reaches the engine as the text `null`, which is what the stream
/// delivers for it with `StateChanges::Raw`. Its marks are given up with it: the words of the next shred, which
/// list nothing of the account, must not settle them from the gaps the state held before the mark.
#[test]
fn a_shred_without_state_changes_gives_up_its_marks_for_good() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut start = state();
        start.seed_gaps(MARKET, USER, Gaps { bid: 3, ask: 4 });
        let chain = Chain::new(HashMap::new(), true);
        let texts = [Some(RawStorage::new("null")), Some(storage(false))];
        let blocks = vec![placement_then_deposit()];
        let report = follow_shreds(dir.path(), start, blocks, &texts, &chain).await;
        assert_eq!(report.inexact.get("RestingGap"), Some(&1), "{report:?}");
        assert_eq!(
            (
                report.exact_patched,
                report.exact_unpatched,
                report.exact_from_prior
            ),
            (0, 1, 0),
            "{report:?}"
        );
        // Neither side settled it: the pending state is not left with gaps that shred never wrote.
        assert!(report.states_equal, "{report:?}");
    });
}

/// A node that does not serve the block leaves the sealed mark, and does not stop the run.
#[test]
fn a_node_that_cannot_be_read_leaves_the_sealed_mark() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let chain = Chain::new(HashMap::new(), true);
        let report = follow(dir.path(), storage(true), &chain).await;
        assert_eq!(
            (report.sealed_exact_patched, report.sealed_exact_unpatched),
            (0, 1),
            "{report:?}"
        );
        assert!(report.stopped_on.is_none(), "{report:?}");
        assert!(!report.states_equal, "pending was settled, sealed was not");
        assert!(chain.reads.load(Ordering::Relaxed) >= 1);
    });
}

/// A gaps word the shred does not list was not written: the account keeps the gaps the state held before the
/// mark made it forget them. The node holds the same gaps, so both sides end in one state.
#[test]
fn an_unlisted_gaps_word_leaves_the_gaps_the_state_held() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let mut start = state();
        start.seed_gaps(MARKET, USER, Gaps { bid: 3, ask: 4 });
        let word = U256::from(3) | (U256::from(4) << 128);
        let chain = Chain::new(HashMap::from([(gaps_word().0, word)]), false);
        let report =
            follow_blocks(dir.path(), start, vec![placement()], storage(false), &chain).await;
        assert_eq!(
            (report.exact_patched, report.exact_unpatched),
            (1, 0),
            "{report:?}"
        );
        assert!(report.states_equal, "{report:?}");
    });
}

/// A node that fails is not asked again for every block that has a mark: one block's retries, then the marks of
/// the next blocks are left and counted without a call, so the sealed side does not fall behind.
#[test]
fn a_failing_node_is_not_asked_again_for_every_marked_block() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let chain = Chain::new(HashMap::new(), true);
        let blocks = vec![
            placement_at(START),
            placement_at(START + 1),
            placement_at(START + 2),
        ];
        let report = follow_blocks(dir.path(), state(), blocks, storage(false), &chain).await;
        assert_eq!(report.blocks, 3, "{report:?}");
        assert_eq!(report.sealed_exact_unpatched, 3, "{report:?}");
        // One slot is wanted for a gap mark, tried five times in the first block and not again.
        assert_eq!(chain.reads.load(Ordering::Relaxed), 5);
    });
}

/// A block with no mark makes no call to the node.
#[test]
fn a_block_without_a_mark_reads_nothing() {
    common::real_time_test(|| async {
        let dir = tempfile::tempdir().unwrap();
        let chain = Chain::new(HashMap::new(), false);
        let report = follow_blocks(
            dir.path(),
            state(),
            common::blocks(2),
            storage(false),
            &chain,
        )
        .await;
        assert_eq!(report.blocks, 2, "{report:?}");
        assert_eq!(chain.reads.load(Ordering::Relaxed), 0);
        assert_eq!(
            (report.sealed_exact_patched, report.sealed_exact_unpatched),
            (0, 0)
        );
    });
}
