//! The reducer against the storage two recorded mainnet transactions read and wrote.
#![allow(clippy::unwrap_used, clippy::missing_const_for_fn, missing_docs)]

mod common;

use std::path::Path as FsPath;

use alloy::primitives::{Address, B256, Bytes, Log, U256};
use common::{LAYOUT_JSON, MAINNET_TOML, ROOTS_TOML};
use risex_abi::{Event, RisexEventsEvents as Ev, decode};
use risex_audit::{
    collect::{PrestateDiff, SlotRow},
    ctx::VerifyCtx,
    verify::{
        Carried, InexactAt, PreState, ReasonCounts, TxVerdict, VerifyTotals, count_reasons,
        verify_tx,
    },
};
use risex_config::Emitters;
use risex_layout::layout::Layout;
use risex_layout::locate::{Step, locate};
use risex_layout::roots::Roots;
use risex_state::{book::Book, ids::WideOrderId, reduce::Inexact};
use serde::Deserialize;
use serde_json::Value;

const TRADING_ACCOUNT: &str = "risex.storage.perps.market.TradingAccount";
const PERPS_MARKET: &str = "risex.storage.perps.market.PerpsMarket";

#[derive(Deserialize)]
struct Receipt {
    #[serde(rename = "transactionHash")]
    tx: B256,
    logs: Vec<RawLog>,
}
#[derive(Deserialize)]
struct RawLog {
    address: Address,
    topics: Vec<B256>,
    data: Bytes,
}

struct Fixture {
    tx: B256,
    logs: Vec<Log>,
    pre: Value,
    diff: PrestateDiff,
}

fn load(name: &str) -> Fixture {
    let dir = format!(
        "{}/../../fixtures/verify/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let json = |file: &str| -> Value {
        serde_json::from_slice(&std::fs::read(format!("{dir}/{file}")).unwrap()).unwrap()
    };
    let receipt: Receipt = serde_json::from_value(json("receipt.json")).unwrap();
    Fixture {
        tx: receipt.tx,
        logs: receipt
            .logs
            .into_iter()
            .map(|l| Log::new_unchecked(l.address, l.topics, l.data))
            .collect(),
        pre: json("pre.json"),
        diff: serde_json::from_value(json("diff.json")).unwrap(),
    }
}

fn roots() -> Roots {
    Roots::load(FsPath::new(ROOTS_TOML)).unwrap()
}
fn layout() -> Layout {
    Layout::load(FsPath::new(LAYOUT_JSON)).unwrap()
}

fn verify(f: &Fixture) -> TxVerdict {
    verify_with(f, &[])
}

/// Verifies with `written`: the attribution rows of the slots the transaction wrote.
fn verify_with(f: &Fixture, written: &[SlotRow]) -> TxVerdict {
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let tokens = emitters.token_decimals();
    let (roots, layout) = (roots(), layout());
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let pre: PreState = serde_json::from_value(f.pre.clone()).unwrap();
    verify_tx(
        f.tx,
        "fixture",
        &f.logs,
        &pre,
        &f.diff,
        written,
        &ctx,
        &mut Carried::default(),
        0,
    )
}

fn key(n: u64) -> Step<'static> {
    Step::Key(B256::from(U256::from(n)))
}

/// Market and owner of the fixture's first taker level.
fn first_taker(f: &Fixture) -> (u16, u32) {
    f.logs
        .iter()
        .find_map(|l| match decode(l) {
            Ok(Event::Risex(Ev::OnTakeLevel_1(e))) => {
                Some((e.marketId, WideOrderId(e.takerOrderId.to()).owner()))
            }
            _ => None,
        })
        .unwrap()
}

/// The pre-state JSON entry of `slot` in `contract`: the storage map and the key as the node spelled it.
fn pre_slot<'a>(
    pre: &'a mut Value,
    contract: &str,
    slot: U256,
) -> (&'a mut serde_json::Map<String, Value>, String) {
    let storage = pre[contract]["storage"].as_object_mut().unwrap();
    let key = storage
        .keys()
        .find(|k| k.parse::<U256>().unwrap() == slot)
        .unwrap()
        .clone();
    (storage, key)
}

const PERPS_MANAGER: &str = "0x53f10facfc8965750494e6965f5d6da39b41d852";

#[test]
fn taker_fill_fixture_verifies() {
    let v = verify(&load("taker_fill"));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.compared > 0);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert!(v.inexact.is_empty(), "{:?}", v.inexact);
}

#[test]
fn maker_settlement_fixture_credits_the_isolated_makers() {
    // Two Isolated makers: each chunk adds the resting-gap credit to the margin balance, from the gap the
    // pre-state holds. Nothing is left out of the comparison.
    let v = verify(&load("maker_settlement"));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.compared > 0);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert!(v.inexact.is_empty(), "{:?}", v.inexact);
}

#[test]
fn isolated_maker_credit_fixture_is_exact() {
    // One of the 20 transactions the queue mirror left inexact: a settlement call with chunks of an Isolated maker
    // (market 1, user 0xaf6). With the gap seeded from the pre-state the credit is computed, so the margin
    // balance is compared like every other field.
    let f = load("isolated_credit");
    let v = verify(&f);
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert!(v.inexact.is_empty(), "{:?}", v.inexact);
    assert!(v.changed > 0, "{v:?}");

    // The margin balance is among the compared fields: with both gaps one unit of price larger it no
    // longer matches.
    let mut wrong = load("isolated_credit");
    let (storage, k) = pre_slot(&mut wrong.pre, PERPS_MANAGER, gaps_slot(1, 0xaf6));
    let word = storage[&k].as_str().unwrap().parse::<U256>().unwrap();
    let unit = U256::from(10).pow(U256::from(18));
    let bumped = word + unit + (unit << 128);
    storage.insert(k, Value::String(format!("{bumped:#066x}")));
    let v = verify(&wrong);
    assert!(
        v.mismatches
            .iter()
            .any(|m| m.field == "position.isolatedUsdcBalance"),
        "{:#?}",
        v.mismatches
    );
}

/// An Isolated maker of the `maker_settlement` fixture: market 1, user 0x960.
const ISOLATED_MAKER: (u16, u32) = (1, 0x960);

/// The slot of an account's resting gaps.
fn gaps_slot(market: u16, user: u32) -> U256 {
    let path = [
        Step::Member("tradingAccountByMarketId"),
        key(market.into()),
        key(user.into()),
        Step::Member("restingGaps"),
        Step::Member("bid"),
    ];
    locate(&roots(), &layout(), TRADING_ACCOUNT, &path)
        .unwrap()
        .slot
}

#[test]
fn a_wrong_gap_shows_in_the_isolated_balance() {
    let mut f = load("maker_settlement");
    let (market, user) = ISOLATED_MAKER;
    // One more wei per unit on both sides of the stored gap: the credit, and so the margin balance, moves.
    let (storage, k) = pre_slot(&mut f.pre, PERPS_MANAGER, gaps_slot(market, user));
    let word = storage[&k].as_str().unwrap().parse::<U256>().unwrap();
    let bumped = word + U256::from(1) + (U256::from(1) << 128);
    storage.insert(k, Value::String(format!("{bumped:#066x}")));

    let v = verify(&f);
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(
        v.mismatches
            .iter()
            .any(|m| m.field == "position.isolatedUsdcBalance"
                && m.key.ends_with(&format!("user {user:#x}"))),
        "{:#?}",
        v.mismatches
    );
}

#[test]
fn a_gap_the_mirror_did_not_write_is_a_mismatch() {
    let mut f = load("maker_settlement");
    let (market, user) = ISOLATED_MAKER;
    // The transaction leaves another bid gap than the one it started with; no event of it writes a gap.
    let slot = gaps_slot(market, user);
    let pre: PreState = serde_json::from_value(f.pre.clone()).unwrap();
    let word = pre.word(&PERPS_MANAGER.parse().unwrap(), slot).unwrap();
    let account = f
        .diff
        .post
        .entry(PERPS_MANAGER.parse().unwrap())
        .or_default();
    account.storage.insert(slot, word + U256::from(1));

    let v = verify(&f);
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    assert_eq!(m.field, "restingGaps.bid");
    assert!(m.key.ends_with(&format!("user {user:#x}")), "{}", m.key);
}

#[test]
fn an_unchecked_gap_write_is_uncovered() {
    const GAPS: &str =
        "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].restingGaps";
    let f = load("maker_settlement");
    let (market, user) = ISOLATED_MAKER;
    let stranger = gaps_slot(market, 0xdead_beef);
    let written = [
        row(gaps_slot(market, user), GAPS, &["bid"]), // the maker's own gaps: seeded, so covered
        row(stranger, GAPS, &["bid"]),                // gaps no event names
    ];
    let v = verify_with(&f, &written);
    let [uncovered] = v.uncovered.as_slice() else {
        panic!("{:?}", v.uncovered)
    };
    assert!(uncovered.contains(&format!("{stranger:#x}")), "{uncovered}");
}

/// A slot whose preimage the trace never showed is unknown, not out of scope: it is reported.
#[test]
fn a_changed_slot_with_no_path_is_uncovered() {
    let f = load("maker_settlement");
    let slot = gaps_slot(ISOLATED_MAKER.0, 0xdead_beef);
    let mut unknown = row(slot, "", &[]);
    unknown.field = None;
    let v = verify_with(&f, &[unknown]);
    let [uncovered] = v.uncovered.as_slice() else {
        panic!("{:?}", v.uncovered)
    };
    assert!(uncovered.contains(&format!("{slot:#x}")), "{uncovered}");
}

/// The documented sample (`docs/audit/attribution.md`) holds order slots `resolve` cannot place. Order storage
/// is `replay`'s, not a check of `verify`, so they are not a finding here.
#[test]
fn an_unattributed_order_slot_is_not_uncovered() {
    let f = load("maker_settlement");
    let mut order = row(U256::from(0xf3e8_be6f_u64), "", &[]);
    order.field = None;
    order.contract = "orders_manager".to_owned();
    let v = verify_with(&f, &[order]);
    assert!(v.uncovered.is_empty(), "{:?}", v.uncovered);
}

#[test]
fn a_wrong_reducer_result_is_reported() {
    let mut f = load("taker_fill");
    let (market, user) = first_taker(&f);
    let path = [
        Step::Member("tradingAccountByMarketId"),
        key(market.into()),
        key(user.into()),
        Step::Member("position"),
        Step::Member("quoteAmount"),
    ];
    let at = locate(&roots(), &layout(), TRADING_ACCOUNT, &path).unwrap();
    // Flip the low bit of quoteAmount, which sits in the high half of the word.
    let (storage, k) = pre_slot(&mut f.pre, PERPS_MANAGER, at.slot);
    let word = storage[&k].as_str().unwrap().parse::<U256>().unwrap() ^ (U256::from(1) << 128);
    storage.insert(k, Value::String(format!("{word:#066x}")));

    let v = verify(&f);
    assert!(v.error.is_none(), "{:?}", v.error);
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    // This taker closes its position: the stored quote ends at zero either way, and the corrupted wei is
    // realized into the collateral balance.
    assert_eq!(m.field, "balance");
    assert!(m.key.ends_with(&format!("user {user:#x}")), "{}", m.key);
    assert_ne!(m.expected, m.got);
}

#[test]
fn a_slot_missing_from_the_pre_state_is_an_error_not_a_zero() {
    let mut f = load("taker_fill");
    let (market, _) = first_taker(&f);
    let path = [
        Step::Member("marketById"),
        key(market.into()),
        Step::Member("config"),
        Step::Member("stepPrice"),
    ];
    let at = locate(&roots(), &layout(), PERPS_MARKET, &path).unwrap();
    let (storage, k) = pre_slot(&mut f.pre, PERPS_MANAGER, at.slot);
    storage.remove(&k);

    let v = verify(&f);
    let error = v.error.unwrap();
    assert!(
        error.contains("market.stepPrice") && error.contains("not in the pre-state"),
        "{error}"
    );
    assert_eq!(v.compared, 0);
}

#[test]
fn liquidation_fixture_verifies() {
    // The surcharge receiver is named by address in `CollectedLiquidationFees`, but the contract knows it by
    // user id (the fee storage's `liquidationFeeReceiverId`) and never reads the registry's address-to-id slot.
    // The liquidated position also tests the event's liquidation fee standing in for the raw surcharge.
    let v = verify(&load("liquidation"));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert!(v.inexact.is_empty(), "{:?}", v.inexact);
    // The receiver's balance is among the compared values.
    assert!(v.compared >= 13, "{}", v.compared);
}

fn row(slot: U256, field: &str, changed: &[&str]) -> SlotRow {
    SlotRow {
        tx: B256::ZERO,
        block: 0,
        class: String::new(),
        contract: "perps_manager".to_owned(),
        slot,
        pre: U256::ZERO,
        post: U256::from(1),
        path: None,
        field: Some(field.to_owned()),
        changed: changed.iter().map(|c| (*c).to_owned()).collect(),
    }
}

#[test]
fn a_changed_value_is_counted_apart_from_one_that_only_stayed_equal() {
    // Market config, leverage and margin mode are compared but no fill can move them: only the values the
    // transaction changed are evidence about the reducer's arithmetic.
    let v = verify(&load("taker_fill"));
    assert!(v.changed > 0, "{v:?}");
    assert!(v.changed < v.compared, "{v:?}");
}

#[test]
fn an_in_scope_write_no_event_names_is_reported() {
    const POSITION: &str =
        "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].position";
    const ORDER_RISK: &str =
        "risex.storage.perps.market.TradingAccount.tradingAccountByMarketId[·][·].orderRisk";
    let f = load("taker_fill");
    let (market, user) = first_taker(&f);
    let size_of = |user: u32| {
        let path = [
            Step::Member("tradingAccountByMarketId"),
            key(market.into()),
            key(user.into()),
            Step::Member("position"),
            Step::Member("size"),
        ];
        locate(&roots(), &layout(), TRADING_ACCOUNT, &path)
            .unwrap()
            .slot
    };
    let stranger = size_of(0xdead_beef);
    let written = [
        row(size_of(user), POSITION, &["size"]), // the taker's own position: seeded, so covered
        row(stranger, POSITION, &["size"]),      // a position no event names
        row(stranger + U256::from(2), ORDER_RISK, &["notional"]), // not state the reducer holds
    ];
    let v = verify_with(&f, &written);
    assert!(v.error.is_none() && v.mismatches.is_empty(), "{v:?}");
    let [uncovered] = v.uncovered.as_slice() else {
        panic!("{:?}", v.uncovered)
    };
    assert!(
        uncovered.contains(&format!("{stranger:#x}")) && uncovered.contains("size"),
        "{uncovered}"
    );
}

#[test]
fn flip_to_flat_fixture_verifies_exactly() {
    // An Isolated short bought exactly to zero: the contract settles the last level in slices, and the reducer
    // applies the whole placement as one close. Position, margin balance, collateral and open interest match.
    let v = verify(&load("flip_to_flat"));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert!(v.inexact.is_empty(), "{:?}", v.inexact);
    assert!(v.changed > 0, "{v:?}");
}

#[test]
fn a_transaction_that_is_not_fully_applied_drops_the_books_it_names() {
    let mut f = load("taker_fill");
    let (market, _) = first_taker(&f);
    let path = [
        Step::Member("marketById"),
        key(market.into()),
        Step::Member("config"),
        Step::Member("stepPrice"),
    ];
    let at = locate(&roots(), &layout(), PERPS_MARKET, &path).unwrap();
    let (storage, k) = pre_slot(&mut f.pre, PERPS_MANAGER, at.slot);
    storage.remove(&k);

    // Seeding fails, so no event reaches the market's book: it must not be carried on as if it had.
    let other = market + 1;
    let mut carried = Carried {
        books: [market, other].map(|m| (m, Book::new(1, 1, 0))).into(),
        ..Carried::default()
    };
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let tokens = emitters.token_decimals();
    let (roots, layout) = (roots(), layout());
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let pre: PreState = serde_json::from_value(f.pre.clone()).unwrap();
    let v = verify_tx(
        f.tx,
        "fixture",
        &f.logs,
        &pre,
        &f.diff,
        &[],
        &ctx,
        &mut carried,
        0,
    );
    assert!(v.error.is_some());
    assert_eq!(carried.books.keys().copied().collect::<Vec<_>>(), [other]);
}

#[test]
fn a_carried_gap_is_checked_against_the_pre_state() {
    let f = load("isolated_credit");
    let slot = gaps_slot(1, 0xaf6);
    let pre: PreState = serde_json::from_value(f.pre.clone()).unwrap();
    let word = pre.word(&PERPS_MANAGER.parse().unwrap(), slot).unwrap();
    let stored = risex_state::gaps::Gaps {
        bid: (word & U256::from(u128::MAX)).to(),
        ask: (word >> 128usize).to(),
    };
    let run = |carried_gaps| {
        let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
        let tokens = emitters.token_decimals();
        let (roots, layout) = (roots(), layout());
        let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
        let mut carried = Carried::default();
        carried.gaps.seed(1, 0xaf6, carried_gaps);
        let v = verify_tx(
            f.tx,
            "fixture",
            &f.logs,
            &pre,
            &f.diff,
            &[],
            &ctx,
            &mut carried,
            0,
        );
        (v, carried.gaps.get(1, 0xaf6))
    };
    // The mirror carried what the chain holds: nothing to report, and the gap stays carried.
    let (v, after) = run(stored);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert_eq!(after, Some(stored));

    // The mirror carried something else: reported, and the transaction is verified from the chain's value.
    let (v, after) = run(risex_state::gaps::Gaps {
        bid: stored.bid + 1,
        ..stored
    });
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    assert_eq!(m.field, "restingGaps carried into the transaction");
    assert_eq!(after, Some(stored));
}

/// The verdict of a synthetic resting placement of user 7 in market 1, with an empty pre-state and no oracle: the
/// write of its gap is reported inexact.
fn resting_placement() -> TxVerdict {
    use alloy::sol_types::SolEvent;
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let tokens = emitters.token_decimals();
    let (roots, layout) = (roots(), layout());
    let ctx = VerifyCtx::new(&roots, &layout, &emitters, &tokens).unwrap();
    let mut place = risex_abi::RisexEvents::PlaceOrder {
        protocol: emitters.address("perps_manager").unwrap(),
        marketId: 1,
        // Resting, user 7, buy, slot 0.
        orderId: alloy::primitives::Uint::from((7u64 << 2) | 1),
        ..Default::default()
    };
    place.orderParams.sizeSteps = 1;
    let log = Log {
        address: emitters.address("orders_manager").unwrap(),
        data: place.encode_log_data(),
    };
    verify_tx(
        B256::ZERO,
        "synthetic",
        &[log],
        &PreState::default(),
        &PrestateDiff::default(),
        &[],
        &ctx,
        &mut Carried::default(),
        0,
    )
}

#[test]
fn a_gap_write_counts_as_compared_only_when_its_check_ran() {
    // The gap slot is not in the empty pre-state to compare, and without an oracle the write is reported inexact.
    // Neither may count as a compared write.
    let v = resting_placement();
    assert!(v.error.is_none(), "{:?}", v.error);
    assert_eq!(
        (v.gap_writes, v.gap_writes_inexact, v.gap_writes_compared),
        (1, 1, 0)
    );
}

#[test]
fn an_inexact_position_is_written_as_text_and_counted_once_a_transaction_for_each_of_its_reasons() {
    let placement = resting_placement();
    assert_eq!(
        serde_json::to_value(&placement).unwrap()["inexact"],
        serde_json::json!(["RestingGap market 1 user 0x7"])
    );
    // Two positions of one reason are one count.
    let at = |why, market, user| InexactAt { why, market, user };
    let flips = TxVerdict {
        inexact: vec![
            at(Inexact::TakerFlip, 1, 5),
            at(Inexact::TakerFlip, 2, 5),
            at(Inexact::IsolatedMakerCredit, 1, 5),
        ],
        ..TxVerdict::default()
    };
    assert_eq!(
        serde_json::to_value(&flips).unwrap()["inexact"],
        serde_json::json!([
            "TakerFlip market 1 user 0x5",
            "TakerFlip market 2 user 0x5",
            "IsolatedMakerCredit market 1 user 0x5"
        ])
    );
    let mut counts = ReasonCounts::new();
    for verdict in [&placement, &flips, &placement] {
        count_reasons(&mut counts, verdict);
    }
    assert_eq!(
        format!("{counts:?}"),
        r#"{"IsolatedMakerCredit": 1, "RestingGap": 2, "TakerFlip": 1}"#
    );
}

// The command's exit code: `VerifyTotals::failed`.

#[test]
fn verify_without_a_mismatch_error_or_uncovered_write_passes() {
    assert!(!clean_totals().failed());
}

/// One transaction, one value compared, nothing wrong.
fn clean_totals() -> VerifyTotals {
    VerifyTotals {
        txs: 1,
        compared: 1,
        ..VerifyTotals::default()
    }
}

#[test]
fn verify_fails_when_it_checked_nothing() {
    assert!(
        VerifyTotals {
            txs: 0,
            ..clean_totals()
        }
        .failed(),
        "no transaction"
    );
    assert!(
        VerifyTotals {
            compared: 0,
            ..clean_totals()
        }
        .failed(),
        "no value"
    );
}

#[test]
fn verify_fails_on_a_mismatch() {
    let totals = VerifyTotals {
        mismatching: 1,
        ..clean_totals()
    };
    assert!(totals.failed());
}

#[test]
fn verify_fails_on_an_error() {
    let totals = VerifyTotals {
        errors: 1,
        ..clean_totals()
    };
    assert!(totals.failed());
}

#[test]
fn verify_fails_on_an_uncovered_write() {
    let totals = VerifyTotals {
        uncovered: 1,
        ..clean_totals()
    };
    assert!(totals.failed());
}

// Fee tiers: a mainnet transaction that set the tier of fifteen accounts, some for the first time.

const FEE_MANAGER: &str = "0x11541dc387b9c307043ea732127df92b80bab52b";
const USER_TIER: &str = "risex.storage.shared.fee.Fee{·}.feeTiers[·].maker";

/// One attribution row per slot the fixture wrote in the fee manager, as a user fee tier.
fn fee_rows(f: &Fixture) -> Vec<SlotRow> {
    let fee_manager: Address = FEE_MANAGER.parse().unwrap();
    f.diff.post[&fee_manager]
        .storage
        .keys()
        .map(|slot| SlotRow {
            contract: "fee_manager".to_owned(),
            ..row(*slot, USER_TIER, &["feeBps"])
        })
        .collect()
}

#[test]
fn fee_tier_fixture_verifies() {
    let f = load("fee_tier");
    let written = fee_rows(&f);
    assert_eq!(written.len(), 30);
    let v = verify_with(&f, &written);
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    // Every slot the transaction wrote belongs to a tier one of its events names.
    assert!(v.uncovered.is_empty(), "{:#?}", v.uncovered);
    // Fifteen events, each with the account's id and the four fields of its tier; nothing but tier
    // fields can have changed.
    assert!(v.compared >= 75, "{v:?}");
    assert!(v.changed >= 15, "{v:?}");
}

#[test]
fn a_wrong_fee_tier_is_a_mismatch() {
    let mut f = load("fee_tier");
    let fee_manager: Address = FEE_MANAGER.parse().unwrap();
    // The chain is made to have stored another rate in one written word.
    let word = f
        .diff
        .post
        .get_mut(&fee_manager)
        .unwrap()
        .storage
        .values_mut()
        .next()
        .unwrap();
    *word ^= U256::from(1);
    let v = verify(&f);
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    assert!(m.field.starts_with("feeTier."), "{}", m.field);
    assert!(m.field.ends_with(".feeBps"), "{}", m.field);
}

#[test]
fn a_fee_tier_write_no_event_names_is_uncovered() {
    let f = load("fee_tier");
    let mut written = fee_rows(&f);
    let stranger = U256::from(0xdead_beef_u64);
    written.push(SlotRow {
        contract: "fee_manager".to_owned(),
        ..row(stranger, USER_TIER, &["isSet"])
    });
    let v = verify_with(&f, &written);
    let [uncovered] = v.uncovered.as_slice() else {
        panic!("{:?}", v.uncovered)
    };
    assert!(uncovered.contains(&format!("{stranger:#x}")), "{uncovered}");
}

const COLLATERAL_MANAGER: &str = "0x2c03c7d7e2974c6599b6b108879109281ef3f818";
const KEEPER: &str = "0x736fa7302976b42ebc67d301779c31e828070fad";
const USDC: &str = "0xe436820ba0c69702c1d3e601d421c0ef38262739";
const GUARD: &str = "risex.storage.collateral.Guard";
const LIMIT_KEEPER: &str = "risex.storage.collateral.LimitKeeper";

/// The slot of a member of the manager's global bucket.
fn bucket_slot(member: &'static str) -> U256 {
    let path = [Step::Member("globalBucket"), Step::Member(member)];
    locate(&roots(), &layout(), GUARD, &path).unwrap().slot
}

/// The slot of the manager's balance of the bridged USDC: the entry of the token's mapping at slot 9.
fn manager_balance_slot() -> U256 {
    risex_layout::locate::token_balance_slot(COLLATERAL_MANAGER.parse().unwrap(), 9)
}

/// Mainnet block 27,984,602: the keeper's `sync()`. Its three logs are the manager's two `ConfigUpdated` and the
/// keeper's `LimitsSynced`; the manager's balance of the token is read from the token's own storage, and the TVL the
/// event states is the sum the mirror holds. The global bucket the sync left is what the manager's storage holds.
#[test]
fn a_sync_verifies_the_global_bucket_and_the_tvl_against_storage() {
    let v = verify(&load("limits_sync"));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    // The three members of the bucket and the manager's balance.
    assert!(v.compared >= 4, "{}", v.compared);
    assert!(v.changed >= 2, "{v:?}");

    for member in ["capacity", "refillPerBlock"] {
        let mut wrong = load("limits_sync");
        let manager: Address = COLLATERAL_MANAGER.parse().unwrap();
        let slot = bucket_slot(member);
        let word = wrong.diff.post[&manager].storage[&slot];
        let at = locate(
            &roots(),
            &layout(),
            GUARD,
            &[Step::Member("globalBucket"), Step::Member(member)],
        )
        .unwrap();
        // One more wei in the member, the rest of the word as it was.
        let bumped = word + (U256::from(1) << (8 * usize::from(at.byte_offset)));
        wrong
            .diff
            .post
            .get_mut(&manager)
            .unwrap()
            .storage
            .insert(slot, bumped);
        let v = verify(&wrong);
        assert!(
            v.mismatches
                .iter()
                .any(|m| m.field == format!("globalBucket.{member}")),
            "{member}: {:#?}",
            v.mismatches
        );
    }
}

/// A sync whose TVL the mirror does not hold is the reducer's error, which `verify` reports: the balance the
/// pre-state holds is one wei of the token short.
#[test]
fn a_sync_at_another_balance_than_the_events_tvl_is_an_error() {
    let mut f = load("limits_sync");
    let (storage, k) = pre_slot(&mut f.pre, USDC, manager_balance_slot());
    let word = storage[&k].as_str().unwrap().parse::<U256>().unwrap() - U256::from(1);
    storage.insert(k, Value::String(format!("{word:#066x}")));
    let error = verify(&f).error.unwrap();
    assert!(error.contains("limits synced at TVL"), "{error}");
}

/// A deposit and a withdrawal: the token's transfer moves the manager's balance, which the token's storage then
/// holds, and a transfer the mirror did not apply is a mismatch.
#[test]
fn a_transfer_to_or_from_the_manager_moves_its_balance_as_the_tokens_storage_does() {
    for case in ["token_deposit", "token_withdrawal"] {
        let v = verify(&load(case));
        assert!(v.error.is_none(), "{case}: {:?}", v.error);
        assert!(v.mismatches.is_empty(), "{case}: {:#?}", v.mismatches);
        assert!(v.changed >= 1, "{case}: {v:?}");

        let mut wrong = load(case);
        let token: Address = USDC.parse().unwrap();
        let slot = manager_balance_slot();
        let word = wrong.diff.post[&token].storage[&slot];
        wrong
            .diff
            .post
            .get_mut(&token)
            .unwrap()
            .storage
            .insert(slot, word + U256::from(1));
        let v = verify(&wrong);
        assert!(
            v.mismatches
                .iter()
                .any(|m| m.field == "token.balanceOf(manager)"),
            "{case}: {:#?}",
            v.mismatches
        );
    }
}

/// `setPolicy`: the keeper stores the policy and emits it. No recorded transaction of it is in reach of the node
/// (the one policy event is at block 16,608,117), so the transaction is made up: the word before, the event, and
/// the word it left.
#[test]
fn a_policy_update_is_compared_with_the_keepers_storage() {
    use alloy::sol_types::SolEvent;
    use risex_abi::RisexEvents::PolicyUpdated;
    let mut policy = PolicyUpdated::default();
    policy.policy.tokenCapBps = 1_000;
    policy.policy.globalCapBps = 1_500;
    policy.policy.tokenWindowBlocks = 7_200;
    policy.policy.globalWindowBlocks = 14_400;
    let keeper: Address = KEEPER.parse().unwrap();
    let log = Log {
        address: keeper,
        data: policy.encode_log_data(),
    };
    let path = [Step::Member("policy"), Step::Member("tokenCapBps")];
    let slot = locate(&roots(), &layout(), LIMIT_KEEPER, &path)
        .unwrap()
        .slot;
    // The four members packed from the low-order end: two `uint16` and two `uint32`.
    let after = U256::from(1_000)
        | (U256::from(1_500) << 16)
        | (U256::from(7_200) << 32)
        | (U256::from(14_400) << 64);
    let make = |left: U256| {
        let mut diff = PrestateDiff::default();
        diff.post
            .entry(keeper)
            .or_default()
            .storage
            .insert(slot, left);
        Fixture {
            tx: B256::repeat_byte(1),
            logs: vec![log.clone()],
            pre: serde_json::json!({ KEEPER: { "storage": { format!("{slot:#066x}"): format!("{:#066x}", U256::from(1)) } } }),
            diff,
        }
    };
    let v = verify(&make(after));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert_eq!(v.compared, 4);
    // A word that holds another global window than the event says.
    let v = verify(&make(after + (U256::from(1) << 64)));
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    assert_eq!(m.field, "policy.globalWindowBlocks");
}

/// The attribution of the slots a sync writes names the global bucket's slots as in scope, and the checks cover both
/// of them; the per-token bucket is written too and is not held, so it is not asked for.
#[test]
fn a_syncs_in_scope_writes_are_all_covered() {
    use risex_audit::{collect::Attributor, trace::Preimages};
    let f = load("limits_sync");
    let emitters = Emitters::load(FsPath::new(MAINNET_TOML)).unwrap();
    let (roots, layout) = (roots(), layout());
    let mut rows = Attributor {
        roots: &roots,
        layout: &layout,
        emitters: &emitters,
    }
    .attribute(f.tx, 0, "limits", &f.diff, &Preimages::default());
    // The fixture has no trace, so the per-token bucket's slots have no path; a real trace shows their
    // preimage, and a slot with no path at all is reported as unknown.
    for row in rows.iter_mut().filter(|r| r.field.is_none()) {
        row.path = Some("per-token bucket".to_owned());
    }
    let bucket = rows
        .iter()
        .filter(|r| r.field.as_deref() == Some("risex.storage.collateral.Guard.globalBucket"))
        .count();
    assert_eq!(bucket, 2, "{rows:#?}");
    let v = verify_with(&f, &rows);
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.uncovered.is_empty(), "{:?}", v.uncovered);
}

/// The root slot of the manager's set of supported tokens.
fn supported_set_root() -> U256 {
    let path = [Step::Member("supportedTokens"), Step::Member("_spacer")];
    let set = locate(
        &roots(),
        &layout(),
        "risex.storage.shared.token.Token",
        &path,
    )
    .unwrap()
    .slot;
    let root = alloy::primitives::keccak256(
        [&set.to_be_bytes::<32>()[..], &[0x97, 0x8a, 0xab, 0x92]].concat(),
    );
    U256::from_be_bytes(root.0)
}

/// A sync states the TVL over the tokens the manager lists, and the pre-state's set says which: with the token out of
/// it the mirror's TVL is nothing and the event's is not, which is the reducer's error.
#[test]
fn a_sync_is_seeded_with_the_tokens_the_pre_states_set_lists() {
    let mut f = load("limits_sync");
    let (storage, key) = pre_slot(&mut f.pre, COLLATERAL_MANAGER, supported_set_root());
    // Listed, as mainnet's pre-state has it: the sync verifies (the test above); dropped, it cannot.
    assert!(storage[&key].as_str().unwrap().contains("e436820b"));
    storage.insert(key, Value::String(format!("{:#066x}", U256::ZERO)));
    let error = verify(&f).error.unwrap();
    assert!(error.contains("limits synced at TVL"), "{error}");
}

/// `setIsCollateralToken(token, false)`: the manager drops the token and emits it. The tokens set the transaction left in
/// storage is the one the state holds afterwards; made up, as the policy's is.
#[test]
fn a_dropped_token_is_compared_with_the_managers_set_in_storage() {
    use alloy::sol_types::SolEvent;
    use risex_abi::RisexEvents::SupportedCollateralToken;
    let token: Address = USDC.parse().unwrap();
    let manager: Address = COLLATERAL_MANAGER.parse().unwrap();
    let log = Log {
        address: manager,
        data: SupportedCollateralToken {
            sender: Address::repeat_byte(1),
            token,
            isSupported: false,
        }
        .encode_log_data(),
    };
    let root = supported_set_root();
    let listed = U256::from_be_slice(token.as_slice()) << 96;
    let make = |after: U256| {
        let mut diff = PrestateDiff::default();
        diff.post
            .entry(manager)
            .or_default()
            .storage
            .insert(root, after);
        Fixture {
            tx: B256::repeat_byte(2),
            logs: vec![log.clone()],
            pre: serde_json::json!({ COLLATERAL_MANAGER: { "storage": { format!("{root:#066x}"): format!("{listed:#066x}") } } }),
            diff,
        }
    };
    // The set is empty afterwards, as the event says.
    let v = verify(&make(U256::ZERO));
    assert!(v.error.is_none(), "{:?}", v.error);
    assert!(v.mismatches.is_empty(), "{:#?}", v.mismatches);
    assert_eq!(v.compared, 1);
    // The storage still lists it: the event and the storage disagree.
    let v = verify(&make(listed));
    let [m] = v.mismatches.as_slice() else {
        panic!("{:#?}", v.mismatches)
    };
    assert_eq!(m.field, "token.supported");
}
