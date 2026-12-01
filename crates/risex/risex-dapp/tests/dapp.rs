//! `Dapp::apply` with a shred's words does what the reducer's `apply` and then the exact settling did as two
//! calls.
#![allow(clippy::unwrap_used, missing_docs)]

use std::{collections::BTreeMap, path::Path};

use alloy::primitives::{Address, B256, Log, U256, Uint};
use alloy::sol_types::SolEvent;
use rise_order::Apply;
use rise_plugin::{Applied, Dapp};
use rise_source::TxLogs;
use risex_abi::RisexEvents::OnTakeLevel_1;
use risex_dapp::{Exact, InexactRow, ROWS_KEPT, Risex, shred_words};
use risex_state::{reduce::Inexact, state::Contracts};
use risex_testkit::{replay_fixture, replay_state};

fn exact(contracts: Contracts) -> Exact {
    let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../audit");
    Exact::load(
        Path::new(&format!("{dir}/roots.toml")),
        Path::new(&format!("{dir}/layout/layout.json")),
        contracts,
    )
    .unwrap()
}

/// A shred's `stateChanges` text listing the half of `wanted` whose slot is even, each with a small word that
/// depends on its slot: the rest is not listed, so a mark that needs it stays and the others settle.
fn text(wanted: &[(Address, U256)]) -> String {
    let mut by_contract: BTreeMap<Address, Vec<String>> = BTreeMap::new();
    for &(contract, slot) in wanted {
        let low = slot.as_limbs()[0];
        if low % 2 == 0 {
            let word = U256::from(low & 0xffff) + U256::ONE;
            by_contract
                .entry(contract)
                .or_default()
                .push(format!(r#""{slot:#x}":"{word:#x}""#));
        }
    }
    let accounts: Vec<String> = by_contract
        .iter()
        .map(|(contract, words)| {
            format!(r#""{contract:#x}":{{"storage":{{{}}}}}"#, words.join(","))
        })
        .collect();
    format!("{{{}}}", accounts.join(","))
}

/// Over the replay fixture's 100 blocks, the reducer's apply followed by `Exact::patch` of the words the
/// shred listed, and `Dapp::apply` given those words, end in the same state, rows and counters. Some calls are
/// given no words, with marks open, so the marks carried to a later call are compared too.
#[test]
fn the_dapp_apply_equals_the_reducer_then_exact() {
    let (mut state, blocks) = replay_fixture(100);
    // The fixture's markets all have books, so it raises no mark; without them it raises them in every kind.
    let markets: Vec<u16> = state.books().map(|(market, _)| market).collect();
    for market in markets {
        state.take_book(market);
    }
    let contracts = state.contracts();
    let mut old = Risex::new(state.clone());
    old.state.report_forgotten(true);
    let mut old_exact = exact(contracts);
    let mut new = Risex::new(state).with_exact(exact(contracts));
    new.state.report_forgotten(true);
    let (mut marks, mut calls, mut left_open) = (0, 0, 0);
    for block in &blocks {
        Apply::begin_block(&mut old, block.number, block.timestamp);
        Dapp::begin_block(&mut new, block.number, block.timestamp);
        for tx in &block.txs {
            let (errors, undecodable) = (old.errors, old.undecodable);
            let undecodable_before = new.undecodable;
            Apply::apply(&mut old, block.number, block.timestamp, tx);
            // Every third call with a mark open is given no words: the mark stays open past the call, and the
            // next call that has words settles it with what that one raised.
            let give = !old.open.is_empty() && {
                calls += 1;
                calls % 3 != 1
            };
            left_open += usize::from(!old.open.is_empty() && !give);
            let words = give.then(|| text(&old_exact.wanted(&old.state, &old.open)));
            marks += old.open.len();
            if let Some(words) = &words {
                let words = shred_words(words, &contracts).unwrap();
                old_exact.patch(&mut old, &words);
            }
            let applied = Dapp::apply(
                &mut new,
                block.number,
                block.timestamp,
                tx,
                words.as_deref(),
            );
            assert_eq!(
                applied,
                Applied {
                    errors: u32::try_from(old.errors - errors).unwrap(),
                }
            );
            // `Applied` no longer reports the undecodable logs of a transaction: the reducer's own count says it.
            assert_eq!(
                new.undecodable - undecodable_before,
                old.undecodable - undecodable
            );
        }
    }
    assert!(marks > 0, "no mark was raised: the test proves nothing");
    assert!(
        left_open > 0,
        "no mark was left open across a call without words"
    );
    // Marks settled from a word, from what the state held, and left marked: all three are compared.
    assert!(old_exact.patched > 0 && old_exact.unpatched > 0 && old_exact.from_prior > 0);
    assert!(new.state == old.state);
    assert_eq!(new.errors, old.errors);
    assert_eq!(new.last_block, old.last_block);
    assert_eq!(new.error_rows, old.error_rows);
    assert_eq!(new.inexact, old.inexact);
    assert_eq!(new.inexact_counts, old.inexact_counts);
    assert_eq!(new.undecodable, old.undecodable);
    assert_eq!(new.undecodable_rows, old.undecodable_rows);
    assert_eq!(new.opened, old.opened);
    assert_eq!(new.open, old.open);
    assert_eq!(new.open_gaps, old.open_gaps);
    let new_exact = new.exact.as_ref().unwrap();
    assert_eq!(
        (new_exact.patched, new_exact.unpatched, new_exact.from_prior),
        (old_exact.patched, old_exact.unpatched, old_exact.from_prior)
    );
}

/// What an `Exact` has settled and left: the report reads it after a run.
fn counts(risex: &Risex) -> Option<(u64, u64, u64)> {
    risex
        .exact
        .as_ref()
        .map(|exact| (exact.patched, exact.unpatched, exact.from_prior))
}

/// A rollback replaces pending's `Risex` by the sealed side's copy, and meanwhile by a stand-in. Both must
/// carry pending's `Exact` with what it counted: without it pending stops settling marks after the first
/// rollback, silently, and the report loses its counts.
#[test]
fn a_rollback_keeps_the_pending_exact() {
    let state = replay_state();
    let mut old = Risex::new(state.clone()).with_exact(exact(state.contracts()));
    let held = old.exact.as_mut().unwrap();
    (held.patched, held.unpatched, held.from_prior) = (5, 2, 1);
    // The sealed side holds no `Exact` of its own in the `Risex`: the copy must take pending's.
    let sealed = Risex::new(state);
    assert_eq!(counts(&sealed), None);
    assert_eq!(counts(&sealed.copy_for(&old)), Some((5, 2, 1)));
    assert_eq!(counts(&old.stand_in()), Some((5, 2, 1)));
}

/// A take on a market the state does not hold: one reducer error that names the market.
fn unknown_market_take(contracts: Contracts, market: u16) -> Log {
    let e = OnTakeLevel_1 {
        marketId: market,
        tickLevel: Uint::from(100_000),
        matchedSize: 1_000_000_000_000_000_000,
        ..Default::default()
    };
    Log {
        address: contracts.perps_manager,
        data: e.encode_log_data(),
    }
}

/// The rows are capped by dropping the oldest, and `first_error` finds the transaction's first row by how many
/// errors it added: past the cap it is the oldest row kept, and the call still reports every error.
#[test]
fn first_error_past_the_cap_is_the_oldest_row_kept() {
    let state = replay_state();
    let contracts = state.contracts();
    let mut risex = Risex::new(state);
    let first_market = 1_000;
    let extra = 5;
    let errors = ROWS_KEPT + extra;
    let tx = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs: (0..errors)
            .map(|i| unknown_market_take(contracts, first_market + u16::try_from(i).unwrap()))
            .collect(),
    };
    let applied = Dapp::apply(&mut risex, 1, 1, &tx, None);
    assert_eq!(applied.errors, u32::try_from(errors).unwrap());
    assert_eq!(risex.error_rows.len(), ROWS_KEPT);
    let oldest_kept = first_market + u16::try_from(extra).unwrap();
    let row = risex.first_error().unwrap();
    assert!(row.contains(&oldest_kept.to_string()), "{row}");
    assert_eq!(row, risex.error_rows[0].error);
}

/// A caller that applies through `rise_order::Apply` reaches the dapp's own body: `first_error` answers for its
/// transaction, as it does after `Dapp::apply`.
#[test]
fn applying_through_apply_leaves_the_error_for_first_error() {
    let state = replay_state();
    let contracts = state.contracts();
    let mut risex = Risex::new(state);
    let tx = TxLogs {
        tx_index: 0,
        tx_hash: B256::ZERO,
        from: Address::ZERO,
        first_log_index: 0,
        logs: vec![unknown_market_take(contracts, 1_000)],
    };
    assert_eq!(risex.first_error(), None);
    Apply::apply(&mut risex, 1, 1, &tx);
    let row = risex.first_error().unwrap();
    assert!(row.contains("1000"), "{row}");
}

/// A shred that lists both contracts and a third gives the words of the two, keyed by contract and slot, and
/// none of the third; a text that is not a map of accounts does not decode.
#[test]
fn a_shred_with_both_contracts_gives_the_words_of_both() {
    let contracts = replay_state().contracts();
    let (perps, collateral) = (contracts.perps_manager, contracts.collateral_manager);
    let other = Address::repeat_byte(0xee);
    let text = format!(
        r#"{{"{collateral:#x}":{{"balance":"0x1","storage":{{"0x5":"0x50"}}}},
            "{other:#x}":{{"storage":{{"0x9":"0x90"}}}},
            "{perps:#x}":{{"storage":{{"0x1":"0x10","0x2":"0x20"}}}}}}"#
    );
    let words = shred_words(&text, &contracts).unwrap();
    let want = [
        ((perps, U256::from(1)), U256::from(0x10)),
        ((perps, U256::from(2)), U256::from(0x20)),
        ((collateral, U256::from(5)), U256::from(0x50)),
    ];
    assert_eq!(words, want.into_iter().collect());
    assert!(shred_words("[]", &contracts).is_err());
    // A text that names neither contract gives no words; one whose collateral change is malformed is an error
    // although the perps change decodes, so `at_shred_end` leaves every open mark unpatched.
    assert!(
        shred_words(&format!(r#"{{"{other:#x}":{{}}}}"#), &contracts)
            .unwrap()
            .is_empty()
    );
    let malformed =
        format!(r#"{{"{perps:#x}":{{"storage":{{}}}},"{collateral:#x}":{{"storage":5}}}}"#);
    assert!(shred_words(&malformed, &contracts).is_err());
}

/// A shred's text that does not decode settles nothing: every mark its transaction raised is counted unpatched
/// and the list is empty, however many were open.
#[test]
fn a_shred_text_that_does_not_decode_leaves_every_open_mark_unpatched() {
    let (mut state, blocks) = replay_fixture(100);
    // As in `the_dapp_apply_equals_the_reducer_then_exact`: without the books, the fixture raises marks.
    let markets: Vec<u16> = state.books().map(|(market, _)| market).collect();
    for market in markets {
        state.take_book(market);
    }
    let contracts = state.contracts();
    // `counted` only reduces, to count what each transaction raises, and is emptied after each.
    let mut counted = Risex::new(state.clone());
    let mut risex = Risex::new(state).with_exact(exact(contracts));
    let mut raised = 0;
    for block in &blocks {
        Apply::begin_block(&mut counted, block.number, block.timestamp);
        Dapp::begin_block(&mut risex, block.number, block.timestamp);
        for tx in &block.txs {
            Apply::apply(&mut counted, block.number, block.timestamp, tx);
            raised += u64::try_from(counted.open.len()).unwrap();
            counted.open.clear();
            Dapp::apply(&mut risex, block.number, block.timestamp, tx, Some("[]"));
            assert!(risex.open.is_empty());
        }
    }
    assert!(raised > 0, "no mark was raised: the test proves nothing");
    let exact = risex.exact.as_ref().unwrap();
    assert_eq!((exact.patched, exact.unpatched), (0, raised));
}

/// A row of `inexact.jsonl` names its reason by the variant's name, as it did when the reason was a string, and
/// reads back as the reason: files written before are read, and `statediff --inexact` takes the type's own parse.
#[test]
fn an_inexact_row_writes_the_name_of_its_reason_and_reads_it_back() {
    for why in [
        Inexact::TakerFlip,
        Inexact::IsolatedMakerCredit,
        Inexact::RestingGap,
    ] {
        let row = InexactRow {
            block: 7,
            tx: B256::repeat_byte(1),
            market: 2,
            user: 3,
            reason: why,
        };
        let text = serde_json::to_string(&row).unwrap();
        let tx = format!("{:#x}", B256::repeat_byte(1));
        let name = why.name();
        assert_eq!(
            text,
            format!(r#"{{"block":7,"tx":"{tx}","market":2,"user":3,"reason":"{name}"}}"#)
        );
        assert_eq!(serde_json::from_str::<InexactRow>(&text).unwrap(), row);
    }
    let unknown = r#"{"block":7,"tx":"0x01","market":2,"user":3,"reason":"Other"}"#;
    serde_json::from_str::<InexactRow>(unknown).unwrap_err();
}
