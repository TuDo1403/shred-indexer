//! The history tables: an account's and a market's values by transaction, read as the newest at or before a
//! point.
#![allow(clippy::unwrap_used, missing_docs)]

mod common;

use alloy::primitives::{B256, I256, U256};
use risex_index::{AccountHead, BUILDER_VERSION, Index, IndexError, Pos, Table, point_keys};
use risex_state::position::Position;
use risex_views::{AccountRecord, LegRecord, MarketRow, Unknown, view_of};

const USER: u32 = 7;
const MARKET: u16 = 5;

const fn p(block: u32, tx: u16) -> Pos {
    Pos { block, tx }
}

fn open() -> (tempfile::TempDir, Index) {
    let dir = tempfile::tempdir().unwrap();
    let index = Index::open(dir.path()).unwrap();
    (dir, index)
}

fn head(stored: i64, markets: &[u16]) -> AccountHead {
    AccountHead {
        address: None,
        stored: Some(I256::try_from(stored).unwrap()),
        margin_scale: 0,
        markets: markets.to_vec(),
        spot: None,
    }
}

/// A leg that tells itself apart by its order notional.
fn leg(market: u16, tag: u64) -> LegRecord {
    LegRecord::Unknown {
        market,
        position: Position::default(),
        buy: U256::ZERO,
        sell: U256::ZERO,
        order_notional: U256::from(tag),
        why: Unknown::NoBook,
    }
}

const fn row(market: u16, funding: i128) -> MarketRow {
    MarketRow {
        market,
        mark: None,
        accumulated_funding: funding,
        maintenance_margin_factor: U256::ZERO,
        has_book: true,
        trading_halted: false,
    }
}

/// The record's tag: its stored collateral and the notional of its only leg.
fn tags(record: Option<AccountRecord>) -> Option<(i64, u64)> {
    let record = record?;
    Some((
        i64::try_from(record.stored.unwrap()).unwrap(),
        match &record.legs[0] {
            LegRecord::Unknown { order_notional, .. } => u64::try_from(*order_notional).unwrap(),
            LegRecord::Known { .. } => unreachable!(),
        },
    ))
}

fn write_account(index: &Index, at: Pos, tag: u64) {
    let mut batch = index.batch();
    batch
        .head(USER, at, &head(i64::try_from(tag).unwrap(), &[MARKET]))
        .unwrap();
    batch.leg(USER, at, &leg(MARKET, tag)).unwrap();
    index.write(batch, &[]).unwrap();
}

#[test]
fn the_newest_value_at_or_before_a_point_is_read() {
    let (_dir, index) = open();
    for (at, tag) in [(p(10, 0), 1), (p(10, 5), 2), (p(12, 2), 3)] {
        write_account(&index, at, tag);
    }
    let read = |at| tags(index.record_at(USER, at, Pos::MIN).unwrap());
    assert_eq!(read(p(10, 4)), Some((1, 1)));
    assert_eq!(read(p(11, u16::MAX)), Some((2, 2)));
    assert_eq!(read(p(12, 2)), Some((3, 3)));
    assert_eq!(read(p(9, u16::MAX)), None);
    // Another user's values are not this one's.
    assert!(
        index
            .record_at(USER + 1, p(12, 2), Pos::MIN)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_value_from_an_older_range_is_not_used() {
    let (_dir, index) = open();
    write_account(&index, p(10, 0), 1);
    let at = p(20, 0);
    assert!(
        index
            .record_at(USER, at, p(15, u16::MAX))
            .unwrap()
            .is_none()
    );
    // A value at the range's start is its own.
    write_account(&index, p(15, u16::MAX), 2);
    assert_eq!(
        tags(index.record_at(USER, at, p(15, u16::MAX)).unwrap()),
        Some((2, 2))
    );
    let mut batch = index.batch();
    batch.row(p(10, 0), &row(1, 1)).unwrap();
    index.write(batch, &[]).unwrap();
    assert!(index.rows_at(at, p(15, u16::MAX)).unwrap().is_empty());
}

#[test]
fn rows_at_reads_every_market() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    for (at, market, funding) in [
        (p(10, 0), 1, 1),
        (p(10, 3), 2, 2),
        (p(11, 0), 57, 3),
        (p(13, 0), 2, 4),
        (p(20, 0), 57, 5),
    ] {
        batch.row(at, &row(market, funding)).unwrap();
    }
    index.write(batch, &[]).unwrap();
    let funding = |at| -> Vec<(u16, i128)> {
        index
            .rows_at(at, Pos::MIN)
            .unwrap()
            .iter()
            .map(|r| (r.market, r.accumulated_funding))
            .collect()
    };
    assert_eq!(funding(p(12, 0)), [(1, 1), (2, 2), (57, 3)]);
    assert_eq!(funding(p(10, 2)), [(1, 1)]);
    assert_eq!(funding(p(20, 0)), [(1, 1), (2, 4), (57, 5)]);
    assert!(funding(p(9, 0)).is_empty());
}

#[test]
fn a_point_names_its_keys() {
    assert_eq!(point_keys(10, Some(3), 4), Some((p(10, 3), p(4, u16::MAX))));
    // The end of a block, and an index no position holds, are the whole block.
    assert_eq!(point_keys(10, None, 4).unwrap().0, p(10, u16::MAX));
    assert_eq!(point_keys(10, Some(70_000), 4).unwrap().0, p(10, u16::MAX));
    let past = u64::from(u32::MAX) + 1;
    assert_eq!(point_keys(past, None, 4), None);
    assert_eq!(point_keys(10, None, past), None);
}

#[test]
fn a_view_is_the_record_joined_with_the_rows_where_every_market_has_a_book() {
    let (_dir, index) = open();
    write_account(&index, p(10, 0), 1);
    let mut batch = index.batch();
    batch.row(p(10, 0), &row(MARKET, 1)).unwrap();
    batch
        .row(
            p(12, 0),
            &MarketRow {
                has_book: false,
                ..row(MARKET, 2)
            },
        )
        .unwrap();
    index.write(batch, &[]).unwrap();
    let (at, since) = point_keys(11, None, 9).unwrap();
    let (record, view) = index.view_at(USER, 11, None, 9).unwrap().unwrap();
    assert_eq!(
        Some(&record),
        index.record_at(USER, at, since).unwrap().as_ref()
    );
    let rows = index.rows_at(at, since).unwrap();
    assert_eq!(
        view,
        view_of(&record, |m| rows.iter().find(|r| r.market == m).copied())
    );
    // A market without a book, an account without a record, and a block that is no position are the replay's.
    assert!(index.view_at(USER, 12, None, 9).unwrap().is_none());
    assert!(index.view_at(USER + 1, 11, None, 9).unwrap().is_none());
    assert!(index.view_at(USER, u64::MAX, None, 9).unwrap().is_none());
}

#[test]
fn a_view_is_not_read_from_a_value_older_than_the_anchor() {
    let (_dir, index) = open();
    write_account(&index, p(10, 0), 1);
    // The account's only value is before the end of the anchor block 15: it is another range's.
    assert!(index.view_at(USER, 20, None, 15).unwrap().is_none());
    // The same point in a range that anchors before it reads the value.
    assert!(index.view_at(USER, 20, None, 5).unwrap().is_some());
}

#[test]
fn a_view_at_a_transaction_is_the_value_after_it_and_not_after_a_later_one() {
    let (_dir, index) = open();
    write_account(&index, p(10, 0), 1);
    write_account(&index, p(20, 2), 2);
    write_account(&index, p(20, 7), 3);
    let at = |tx| index.view_at(USER, 20, tx, 9).unwrap().unwrap();
    let tag = |tx| tags(Some(at(tx).0));
    assert_eq!(tag(Some(1)), Some((1, 1)));
    assert_eq!(tag(Some(2)), Some((2, 2)));
    assert_eq!(tag(Some(6)), Some((2, 2)));
    assert_eq!(tag(Some(7)), Some((3, 3)));
    // The end of the block is after its last write.
    assert_eq!(tag(None), Some((3, 3)));
    // The view is the one of that value.
    assert_ne!(at(Some(6)).1, at(Some(7)).1);
    assert_eq!(at(Some(6)).1, view_of(&at(Some(6)).0, |_| None));
}

#[test]
fn a_listed_leg_that_is_missing_is_corrupt() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    batch.head(USER, p(10, 0), &head(1, &[3])).unwrap();
    index.write(batch, &[]).unwrap();
    assert!(matches!(
        index.record_at(USER, p(10, 0), Pos::MIN),
        Err(IndexError::Corrupt("hleg"))
    ));
}

#[test]
fn a_header_is_read_by_its_block() {
    let (_dir, index) = open();
    let mut batch = index.batch();
    batch.header(10, &B256::repeat_byte(7), 1_700_000_000);
    index.write(batch, &[]).unwrap();
    assert_eq!(
        index.header(10).unwrap(),
        Some((B256::repeat_byte(7), 1_700_000_000))
    );
    assert_eq!(index.header(11).unwrap(), None);
}

/// Fills every history table and covers `10..=12` as the inexact pass would.
fn fill(index: &Index) {
    let mut batch = index.batch();
    batch.head(USER, p(10, 0), &head(1, &[MARKET])).unwrap();
    batch.leg(USER, p(10, 0), &leg(MARKET, 1)).unwrap();
    batch.row(p(10, 0), &row(MARKET, 1)).unwrap();
    batch.header(10, &B256::ZERO, 1);
    index.write(batch, &[(Table::Inex, 10, 12)]).unwrap();
}

fn is_empty(index: &Index) -> bool {
    index.record_at(USER, p(12, 0), Pos::MIN).unwrap().is_none()
        && index.rows_at(p(12, 0), Pos::MIN).unwrap().is_empty()
        && index.header(10).unwrap().is_none()
}

#[test]
fn drop_inex_drops_the_history_tables() {
    let (_dir, index) = open();
    fill(&index);
    assert!(!is_empty(&index));
    index.drop_inex().unwrap();
    assert!(is_empty(&index));
    assert!(index.coverage(Table::Inex).unwrap().is_empty());
}

#[test]
fn a_new_builder_version_drops_the_history_tables_with_inex() {
    let dir = tempfile::tempdir().unwrap();
    {
        let old = Index::open_versioned(dir.path(), BUILDER_VERSION - 1).unwrap();
        fill(&old);
    }
    let index = Index::open(dir.path()).unwrap();
    assert!(index.drop_stale().unwrap());
    assert!(is_empty(&index));
}

// What the inexact pass stores, on the replay fixture: 100 mainnet blocks after an anchor.

mod stored {
    use std::{
        path::{Path, PathBuf},
        sync::atomic::AtomicBool,
    };

    use alloy::primitives::Address;
    use rise_log::{Meta, OpenSegment, Reader};
    use risex_dapp::history::History;
    use risex_index::{Index, Pos};
    use risex_state::state::State;

    use crate::common::build;
    use risex_views::{account_record, account_view, market_row, spot_amounts, view_of};

    pub(crate) const ANCHOR: u64 = 26_946_852;
    pub(crate) const FIRST: u64 = 26_946_853;
    pub(crate) const LAST: u64 = 26_946_952;

    pub(crate) fn fixture() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../fixtures/replay")
    }

    pub(crate) fn anchor_copy(dir: &Path) {
        std::fs::create_dir_all(dir.join("anchors")).unwrap();
        std::fs::copy(
            fixture().join("anchors/26946852.snap"),
            dir.join("anchors/26946852.snap"),
        )
        .unwrap();
    }

    /// The fixture's log as a copy, built once.
    pub(crate) fn built() -> (tempfile::TempDir, Index, History) {
        let dir = tempfile::tempdir().unwrap();
        anchor_copy(dir.path());
        std::fs::create_dir_all(dir.path().join("segments")).unwrap();
        std::fs::copy(
            fixture().join("segments/26946853-26946952.rxl"),
            dir.path().join("segments/26946853-26946952.rxl"),
        )
        .unwrap();
        run(dir.path());
        let index = Index::open(&dir.path().join("index")).unwrap();
        let history = risex_dapp::history::open(dir.path()).unwrap();
        (dir, index, history)
    }

    pub(crate) fn run(dir: &Path) {
        build(dir, &AtomicBool::new(false)).unwrap();
    }

    /// The fixture's blocks `from..=to` as one sealed segment of `dir`.
    pub(crate) fn segment(dir: &Path, from: u64, to: u64) {
        let header = std::fs::read(fixture().join("segments/26946853-26946952.rxl")).unwrap();
        // magic, format (u16), chain id, the label's length and the label, the tracked contracts' count and them.
        let chain_id = u64::from_le_bytes(header[6..14].try_into().unwrap());
        let label_end = 15 + usize::from(header[14]);
        let count = usize::from(u16::from_le_bytes(
            header[label_end..label_end + 2].try_into().unwrap(),
        ));
        let meta = Meta {
            chain_id,
            contracts: String::from_utf8(header[15..label_end].to_vec()).unwrap(),
            tracked: (0..count)
                .map(|i| {
                    let at = label_end + 2 + 20 * i;
                    Address::from_slice(&header[at..at + 20])
                })
                .collect(),
        };
        let mut open = OpenSegment::open(dir, &meta).unwrap();
        for block in Reader::open(&fixture()).unwrap().blocks(from, to) {
            open.append(&block.unwrap()).unwrap();
        }
        open.seal(3).unwrap();
    }

    /// A tiny generator: the tests need spread, not randomness.
    pub(crate) struct Seeded(pub(crate) u64);

    impl Seeded {
        pub(crate) const fn below(&mut self, n: u64) -> u64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            (self.0 >> 33) % n
        }
    }

    /// A point: a block and a transaction index, or the end of the block.
    pub(crate) fn point(rng: &mut Seeded) -> (u64, Option<u32>) {
        let block = FIRST + rng.below(LAST - FIRST + 1);
        let tx = (rng.below(2) == 0).then(|| u32::try_from(rng.below(400)).unwrap());
        (block, tx)
    }

    pub(crate) fn pos(block: u64, tx: Option<u32>) -> Pos {
        Pos {
            block: u32::try_from(block).unwrap(),
            tx: tx.map_or(u16::MAX, |t| u16::try_from(t).unwrap()),
        }
    }

    /// Users that hold something at `state`, then some that hold nothing.
    pub(crate) fn users(state: &State, rng: &mut Seeded, active: usize, any: usize) -> Vec<u32> {
        let mut held: Vec<u32> = state
            .balances()
            .filter(|(_, balance)| !balance.is_zero())
            .map(|((_, user), _)| user)
            .chain(
                state
                    .positions()
                    .filter(|(_, p)| p.size != 0)
                    .map(|((_, user), _)| user),
            )
            .collect();
        held.sort_unstable();
        held.dedup();
        let all: Vec<u32> = state.accounts().map(|(user, _)| user).collect();
        let mut out: Vec<u32> = (0..active)
            .map(|_| held[usize::try_from(rng.below(held.len() as u64)).unwrap()])
            .collect();
        out.extend((0..any).map(|_| all[usize::try_from(rng.below(all.len() as u64)).unwrap()]));
        out
    }

    pub(crate) fn since() -> Pos {
        Pos {
            block: u32::try_from(ANCHOR).unwrap(),
            tx: u16::MAX,
        }
    }

    /// Checks `users` at a point against the replay's state: the stored view is the replayed one. Returns how
    /// many users had a record.
    pub(crate) fn check(
        index: &Index,
        history: &History,
        block: u64,
        tx: Option<u32>,
        users: &[u32],
    ) -> usize {
        let at = history.state_at(block, tx).unwrap();
        let state = &at.state;
        let pos = pos(block, tx);
        assert_eq!(
            index.header(block).unwrap(),
            Some((at.hash, at.timestamp)),
            "header of {block}"
        );
        let rows = index.rows_at(pos, since()).unwrap();
        for row in &rows {
            assert_eq!(
                Some(*row),
                market_row(state, row.market),
                "row {} at {block}:{tx:?}",
                row.market
            );
        }
        assert_eq!(
            rows.len(),
            state.markets().count(),
            "markets at {block}:{tx:?}"
        );
        let mut found = 0;
        for &user in users {
            let replayed = account_view(state, user);
            match index.record_at(user, pos, since()).unwrap() {
                Some(record) => {
                    found += 1;
                    let stored = view_of(&record, |m| rows.iter().find(|r| r.market == m).copied());
                    assert_eq!(stored, replayed, "user {user} at {block}:{tx:?}");
                    assert_eq!(record.address, state.account(user), "address of {user}");
                    assert_eq!(record.spot, spot_amounts(state, user), "spot of {user}");
                }
                None => {
                    // Nothing stored means nothing held: the view is the empty one.
                    let empty = account_record(state, user);
                    assert!(
                        empty.legs.is_empty() && empty.stored.is_none_or(|s| s.is_zero()),
                        "user {user} has no record at {block}:{tx:?} and holds {empty:?}"
                    );
                }
            }
        }
        found
    }
}

#[test]
fn stored_view_equals_replayed_view() {
    let (_dir, index, history) = stored::built();
    let mut rng = stored::Seeded(1);
    let (mut compared, mut found) = (0, 0);
    for _ in 0..500 {
        let (block, tx) = stored::point(&mut rng);
        let at = history.state_at(block, tx).unwrap();
        let users = stored::users(&at.state, &mut rng, 16, 4);
        compared += users.len();
        found += stored::check(&index, &history, block, tx, &users);
    }
    assert!(
        found * 2 > compared,
        "{found} of {compared} users had a record"
    );
}

#[test]
fn a_point_before_the_first_tx_equals_the_replay_on_mainnet_blocks() {
    let (_dir, index, history) = stored::built();
    let reader = rise_log::Reader::open(&stored::fixture()).unwrap();
    // A block whose first stored transaction is not at index 0: its point 0 is the previous block's end
    // with this block's time.
    let (block, first) = reader
        .blocks(stored::FIRST + 1, stored::LAST)
        .map(|b| b.unwrap())
        .find_map(|b| {
            b.txs
                .first()
                .filter(|t| t.tx_index > 0)
                .map(|t| (b.number, t.tx_index))
        })
        .expect("a block whose first transaction is not 0");
    let mut rng = stored::Seeded(2);
    let at = history.state_at(block, Some(0)).unwrap();
    let users = stored::users(&at.state, &mut rng, 200, 20);
    stored::check(&index, &history, block, Some(0), &users);
    // The point before the first transaction and the one just before it are the same.
    let before = |tx| {
        index
            .rows_at(stored::pos(block, Some(tx)), stored::since())
            .unwrap()
    };
    assert_eq!(before(0), before(first - 1));
}

#[test]
fn a_build_in_two_parts_stores_the_same_changes() {
    let (whole, parts) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    for dir in [whole.path(), parts.path()] {
        stored::anchor_copy(dir);
    }
    stored::segment(parts.path(), stored::FIRST, stored::FIRST + 49);
    stored::run(parts.path());
    stored::segment(parts.path(), stored::FIRST + 50, stored::LAST);
    stored::run(parts.path());
    // The same log in the same two segments, built at once.
    stored::segment(whole.path(), stored::FIRST, stored::FIRST + 49);
    stored::segment(whole.path(), stored::FIRST + 50, stored::LAST);
    stored::run(whole.path());

    let (a, b) = (
        Index::open(&whole.path().join("index")).unwrap(),
        Index::open(&parts.path().join("index")).unwrap(),
    );
    let history = risex_dapp::history::open(whole.path()).unwrap();
    let mut rng = stored::Seeded(3);
    let mut found = 0;
    for _ in 0..120 {
        let (block, tx) = stored::point(&mut rng);
        let at = history.state_at(block, tx).unwrap();
        let users = stored::users(&at.state, &mut rng, 15, 5);
        let pos = stored::pos(block, tx);
        let read = |index: &Index| {
            let records: Vec<_> = users
                .iter()
                .map(|&u| index.record_at(u, pos, stored::since()).unwrap())
                .collect();
            (
                records,
                index.rows_at(pos, stored::since()).unwrap(),
                index.header(block).unwrap(),
            )
        };
        let (stored, _, _) = read(&a);
        found += stored.iter().flatten().count();
        assert_eq!(read(&a), read(&b), "at {block}:{tx:?}");
    }
    assert!(found > 0, "no user had a record");
}

/// A small log whose oracle goes stale between two blocks: the time move alone changes a mark.
mod synthetic {
    use std::sync::atomic::AtomicBool;

    use alloy::{
        primitives::{Address, B256, I256, Log, U256, Uint, address},
        sol_types::SolEvent,
    };
    use rise_history::add_anchor;
    use rise_log::{LoggedBlock, Meta, OpenSegment};
    use rise_source::{Block, TxLogs};
    use risex_abi::RisexEvents::{
        BalanceUpdated, Deposited_0, DepositedCollateral, OnSettleMakerChunk_0, OnTakeLevel_0,
        PlaceOrder, SetMakerMarginScale,
    };
    use risex_dapp::Risex;
    use risex_index::{Index, Pos, build::BuildReport};
    use risex_state::{
        book::Book,
        position::Position,
        spot::{Spot, SpotMarket},
        state::{Contracts, Funding, Market, State},
    };
    use risex_views::{account_record, account_view, market_row, view_of};

    use crate::common::build;

    const PM: Address = address!("00000000000000000000000000000000000000a1");
    const OM: Address = address!("00000000000000000000000000000000000000a2");
    const CM: Address = address!("00000000000000000000000000000000000000a3");
    const USDC: Address = address!("00000000000000000000000000000000000000c0");
    const SPOT: Address = Address::repeat_byte(0x5a);
    const TM: Address = Address::repeat_byte(0x5b);
    const ETH: Address = Address::repeat_byte(0xe7);
    const SPOT_ID: u16 = 0x8001;
    const M: u16 = 1;
    const W: i128 = 1_000_000_000_000_000_000;
    const NOW: u64 = 1_000_000;
    const FEED: B256 = B256::repeat_byte(1);
    const STEP: u64 = 1_000_000_000_000_000;

    fn state() -> State {
        let mut s = State::new(Contracts {
            perps_manager: PM,
            orders_manager: OM,
            collateral_manager: CM,
            collateral_limit_keeper: address!("00000000000000000000000000000000000000a9"),
            fee_manager: address!("00000000000000000000000000000000000000a4"),
            funding: address!("00000000000000000000000000000000000000a5"),
            account_registry: address!("00000000000000000000000000000000000000a6"),
            oracle: address!("00000000000000000000000000000000000000a7"),
            stork: address!("00000000000000000000000000000000000000a8"),
            spot_manager: SPOT,
            token_manager: TM,
        });
        s.set_market(
            M,
            Market {
                step_size: STEP,
                step_price: 100_000_000_000_000_000,
                max_leverage: 20,
                maintenance_margin_factor: U256::from(75 * W),
                quote_token: USDC,
                open_interest: 0,
                funding: Funding::default(),
            },
        );
        s.set_book(M, Book::new(STEP, 100_000_000_000_000_000, 0));
        s.set_gaps_complete(M);
        let oracle = s.oracle_mut();
        let market = oracle.market_mut(M);
        market.index_feed = Some(FEED);
        market.mark_feed = Some(FEED);
        let feed = oracle.feed_mut(FEED);
        feed.stork_value = I256::try_from(100 * W).unwrap();
        feed.stork_timestamp_ns = NOW * 1_000_000_000;
        s.register(Address::repeat_byte(7), 7);
        s.set_token_decimals(USDC, 6);
        s.set_balance(USDC, 7, I256::try_from(100 * W).unwrap());
        s.begin_block(NOW);
        s
    }

    fn deposit(amount: u64) -> Log {
        let who = Address::repeat_byte(7);
        let data = DepositedCollateral {
            payer: who,
            receiver: who,
            token: USDC,
            amount: U256::from(amount),
        }
        .encode_log_data();
        Log { address: CM, data }
    }

    fn margin_scale(scale: u32) -> Log {
        let data = SetMakerMarginScale { userId: 7, scale }.encode_log_data();
        Log { address: PM, data }
    }

    /// Block `number` at `NOW + after` seconds, with `logs` at transaction 4 when there are any.
    fn block(number: u64, after: u64, logs: Vec<Log>) -> Block {
        Block {
            parent_hash: None,
            number,
            hash: B256::repeat_byte(number as u8),
            timestamp: NOW + after,
            txs: (!logs.is_empty())
                .then(|| TxLogs {
                    tx_index: 4,
                    tx_hash: B256::repeat_byte(0x40),
                    from: Address::repeat_byte(1),
                    first_log_index: 0,
                    logs,
                })
                .into_iter()
                .collect(),
        }
    }

    /// A log of `blocks` that starts from `state` at block 100, and what its build wrote.
    fn built(state: &State, blocks: &[Block]) -> (tempfile::TempDir, BuildReport) {
        let dir = tempfile::tempdir().unwrap();
        let meta = Meta {
            chain_id: 4153,
            contracts: "v0.1.32".into(),
            tracked: vec![CM, PM, OM, SPOT, TM],
        };
        let mut open = OpenSegment::open(dir.path(), &meta).unwrap();
        for b in blocks {
            open.append(&LoggedBlock::from_block(b, &meta.tracked))
                .unwrap();
        }
        open.seal(3).unwrap();
        let path = dir.path().join("start-100.snap");
        let version = risex_state::reducer_version();
        let hash = block(100, 0, Vec::new()).hash;
        rise_store::write(&path, &version, 4153, 100, hash, NOW, state).unwrap();
        add_anchor::<Risex>(dir.path(), &path).unwrap();
        let report = build(dir.path(), &AtomicBool::new(false)).unwrap();
        assert_eq!(report.inexact_failed, None);
        (dir, report)
    }

    #[test]
    fn a_point_before_the_first_tx_sees_the_time_move() {
        // The mark goes stale 150 seconds after its feed was written: block 103 is past that. Block 104 changes
        // the account's margin scale and nothing else of it.
        let blocks = [
            block(101, 10, Vec::new()),
            block(102, 20, vec![deposit(102_000_000)]),
            block(103, 200, vec![deposit(103_000_000)]),
            block(104, 210, vec![margin_scale(500_000)]),
        ];
        let (dir, _) = built(&state(), &blocks);

        let index = Index::open(&dir.path().join("index")).unwrap();
        let history = risex_dapp::history::open(dir.path()).unwrap();
        let since = Pos {
            block: 100,
            tx: u16::MAX,
        };
        for (block, tx, stale, scale) in [
            (102, None, false, 0),
            (103, Some(3), true, 0),
            (103, Some(4), true, 0),
            (103, None, true, 0),
            (104, None, true, 500_000),
        ] {
            let pos = Pos {
                block,
                tx: tx.map_or(u16::MAX, |t| t as u16),
            };
            let at = history.state_at(u64::from(block), tx).unwrap();
            let rows = index.rows_at(pos, since).unwrap();
            assert_eq!(rows, [market_row(&at.state, M).unwrap()], "{block}:{tx:?}");
            assert_eq!(rows[0].mark.is_none(), stale, "{block}:{tx:?}");
            let record = index
                .record_at(7, pos, since)
                .unwrap()
                .expect("user 7 has a record");
            assert_eq!(record.margin_scale, scale, "{block}:{tx:?}");
            assert_eq!(
                view_of(&record, |m| rows.iter().find(|r| r.market == m).copied()),
                account_view(&at.state, 7),
                "{block}:{tx:?}"
            );
        }
    }

    // One step at 2,000: 0.001 ETH for 2 USDC.
    const TICK: u32 = 200_000;
    const MAKER: Address = Address::repeat_byte(8);
    const TAKER: Address = Address::repeat_byte(7);

    fn i(n: i128) -> I256 {
        I256::try_from(n).unwrap()
    }

    /// 7 with 1 ETH and a perps position, 8 with 100 USDC and nothing in perps.
    fn spot_start() -> State {
        let step = STEP as i128;
        let mut start = state();
        let position = Position {
            size: step,
            quote: -100 * step,
            leverage: 20,
            ..Position::default()
        };
        start.set_position(M, 7, position);
        start.register(MAKER, 8);
        let mut spot = Spot::new([(USDC, 6), (ETH, 18)]);
        let market = SpotMarket {
            base: ETH,
            quote: USDC,
        };
        spot.set_market(SPOT_ID, market, Book::new(STEP, 10_000_000_000_000_000, 0));
        spot.set_balance(ETH, 7, i(W));
        spot.set_balance(USDC, 8, i(100 * W));
        start.set_spot(Some(spot));
        start
    }

    /// 7 deposits, 8 rests a buy of ten steps, 7 sells four into it, and the four are settled.
    fn spot_blocks() -> [Block; 4] {
        let (maker, taker, step) = (MAKER, TAKER, STEP as i128);
        let log = |address, data| Log { address, data };
        let moves = |account, token, old, new| {
            let e = BalanceUpdated {
                account,
                token,
                oldBalance: i(old),
                newBalance: i(new),
            };
            log(TM, e.encode_log_data())
        };
        let order = |id: u64, steps| {
            let mut e = PlaceOrder {
                protocol: SPOT,
                marketId: SPOT_ID,
                orderId: Uint::from(id),
                ..Default::default()
            };
            e.orderParams.sizeSteps = steps;
            e.orderParams.priceTicks = Uint::from(TICK);
            log(OM, e.encode_log_data())
        };
        let deposited = Deposited_0 {
            payer: taker,
            account: taker,
            token: USDC,
            amount: U256::from(50_000_000),
        };
        let take = OnTakeLevel_0 {
            marketId: SPOT_ID,
            takerOrderId: Uint::from((7 << 2) | 2),
            tickLevel: Uint::from(TICK),
            matchedSize: 4 * u128::from(STEP),
            takerFee: I256::ZERO,
        };
        let chunk = OnSettleMakerChunk_0 {
            marketId: SPOT_ID,
            makerOrderId: Uint::from(8 << 1),
            tickLevel: Uint::from(TICK),
            claimSize: 4 * u128::from(STEP),
            makerFee: I256::ZERO,
            makerFullyClaimed: false,
        };
        [
            block(101, 10, vec![log(TM, deposited.encode_log_data())]),
            block(102, 20, vec![order((8 << 2) | 1, 10)]),
            block(
                103,
                30,
                vec![
                    moves(taker, ETH, W, W - 4 * step),
                    moves(taker, USDC, 50 * W, 58 * W),
                    log(SPOT, take.encode_log_data()),
                    order((7 << 2) | 2, 4),
                ],
            ),
            block(
                104,
                40,
                vec![
                    moves(maker, ETH, 0, 4 * step),
                    moves(maker, USDC, 100 * W, 92 * W),
                    log(SPOT, chunk.encode_log_data()),
                ],
            ),
        ]
    }

    /// 8 holds nothing in perps, and no event of the fill names it until its chunk is settled, yet its balance and
    /// lock move with the fill.
    #[test]
    fn a_spot_change_is_stored_and_rewrites_no_perps_leg() {
        // At the start the market's row, both heads and 7's leg; then the heads alone, both for the fill.
        let (dir, report) = built(&spot_start(), &spot_blocks());
        assert_eq!(report.changes, 4 + 1 + 1 + 2 + 1);

        let index = Index::open(&dir.path().join("index")).unwrap();
        let history = risex_dapp::history::open(dir.path()).unwrap();
        let since = Pos {
            block: 100,
            tx: u16::MAX,
        };
        for block in 101..=104 {
            for (tx, at) in [(Some(3), 3), (None, u16::MAX)] {
                let reached = history.state_at(u64::from(block), tx).unwrap();
                for user in [7, 8] {
                    let pos = Pos { block, tx: at };
                    let record = index.record_at(user, pos, since).unwrap().unwrap();
                    let replayed = account_record(&reached.state, user);
                    assert_eq!(record, replayed, "{user} at {block}:{tx:?}");
                }
            }
        }
        // The fill, not settled: 8's stored balance is whole, its balance and lock are not.
        let filled = Pos {
            block: 103,
            tx: u16::MAX,
        };
        let spot = index.record_at(8, filled, since).unwrap().unwrap().spot;
        let usdc = spot.unwrap()[&USDC];
        assert_eq!((usdc.stored, usdc.balance), (i(100 * W), i(92 * W)));
        assert_eq!(
            (usdc.locked, usdc.available),
            (U256::from(12 * W), i(80 * W))
        );
    }
}
