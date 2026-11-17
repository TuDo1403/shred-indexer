//! `trace <user> <market>`: replay the 100 blocks in the three programs and print, for one leg and its owner, the
//! first transaction after which each other program's value differs from this indexer's, with the transaction's
//! logs. Values: the position's size and quote, the resting buy and sell size, and the account's collateral
//! (stored plus projected PnL).

use std::collections::HashMap;

use alloy_primitives::{I256, U256};
use risex_liquidator::state::{
    account::{AccountEvent, AccountWorld},
    market::{MarketEvent, MarketWorld},
    price::{PriceEvent, PriceWorld, Trigger},
};
use risex_state::state::State;

use crate::{golink::Go, liquidator::Liq, update::Block};

type Row = [String; 7]; // size, quote, buy, sell, balance, margin mode, isolated balance

fn ours_row(state: &State, user: u32, market: u16) -> Row {
    let view = risex_views::account_view(state, user);
    let leg = view.markets.iter().find(|l| l.market == market);
    let pnl = view
        .markets
        .iter()
        .filter_map(|l| l.facts)
        .fold(I256::ZERO, |a, f| a + f.pnl);
    [
        leg.map_or("-".into(), |l| l.position.size.to_string()),
        leg.map_or("-".into(), |l| l.position.quote.to_string()),
        leg.map_or("0".into(), |l| l.buy.to_string()),
        leg.map_or("0".into(), |l| l.sell.to_string()),
        view.stored.map_or("-".into(), |s| (s + pnl).to_string()),
        leg.map_or("-".into(), |l| (l.position.margin_mode as u8).to_string()),
        leg.map_or("-".into(), |l| l.position.isolated_balance.to_string()),
    ]
}

fn liq_rows(liq: &Liq, blocks: &[Block], user: u32, market: u16) -> Vec<Row> {
    let (mut mw, mut aw): (MarketWorld, AccountWorld) = liq.portfolio.clone().expect("portfolio");
    let mut pw: PriceWorld = liq.prices.clone().expect("prices");
    let addresses = crate::update::addresses();
    let mut rows = Vec::new();
    for block in blocks {
        for tx in &block.txs {
            for log in &tx.rpc {
                let trigger = Trigger::new(block.number, log.log_index.unwrap_or(0));
                if let Ok(e) = PriceEvent::try_from(log) {
                    pw.update(e, trigger);
                } else if let Ok(e) = MarketEvent::try_from(log) {
                    if !matches!(e, MarketEvent::OpenMarket(_)) {
                        mw.apply(e);
                    }
                } else if let Ok(e) = AccountEvent::try_from(log) {
                    aw.apply(e, &addresses);
                }
            }
            let s = aw.book.sizes(user, market);
            let pos = aw
                .positions
                .get(&(user, market))
                .map(|p| p.as_ref().map(|(p, _)| (p.size, p.quoteAmount)));
            let (size, quote) = match pos {
                Some(Some((s, q))) => (s.to_string(), q.to_string()),
                Some(None) => ("stale".into(), "stale".into()),
                None => ("-".into(), "-".into()),
            };
            let bal = match aw.collateral.get(&user) {
                Some(Some(c)) => (c.stored + c.projected_pnl).to_string(),
                Some(None) => "stale".into(),
                None => "-".into(),
            };
            let (mode, iso) = match aw.positions.get(&(user, market)) {
                Some(Some((p, _))) => (p.marginMode.to_string(), p.isolatedUsdcBalance.to_string()),
                Some(None) => ("stale".into(), "stale".into()),
                None => ("-".into(), "-".into()),
            };
            rows.push([
                size,
                quote,
                s.buy.to_string(),
                s.sell.to_string(),
                bal,
                mode,
                iso,
            ]);
        }
    }
    rows
}

pub fn run(
    start: &State,
    liq: &Liq,
    go: &mut Go,
    blocks: &[Block],
    user: u32,
    market: u16,
    owner: &str,
) {
    let mut state = start.clone();
    let mut ours = Vec::new();
    let mut at = Vec::new();
    for block in blocks {
        state.begin_block(block.timestamp);
        for tx in &block.txs {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            ours.push(ours_row(&state, user, market));
            at.push((block.number, tx.index, tx.hash.clone()));
        }
    }
    let theirs = liq_rows(liq, blocks, user, market);
    let answer = go.ask(&format!("trace {owner} {market}"));
    let go_rows: Vec<Row> = answer
        .split(';')
        .map(|r| {
            let f: Vec<String> = r.split(',').map(String::from).collect();
            [
                f[0].clone(),
                f[1].clone(),
                f[2].clone(),
                f[3].clone(),
                f[4].clone(),
                f[5].clone(),
                f[6].clone(),
            ]
        })
        .collect();
    let names = [
        "position size",
        "position quote",
        "resting buy",
        "resting sell",
        "collateral",
        "margin mode",
        "isolated balance",
    ];
    let by_hash: HashMap<&str, &crate::update::Tx> = blocks
        .iter()
        .flat_map(|b| &b.txs)
        .map(|t| (t.hash.as_str(), t))
        .collect();
    println!(
        "TRACE user {user} market {market} owner {owner}, {} transactions; the position stored at the anchor: {:?}",
        at.len(),
        start.position(market, user)
    );
    for (program, rows) in [("liquidator", &theirs), ("go", &go_rows)] {
        for (f, name) in names.iter().enumerate() {
            let first = (0..at.len()).find(|&i| ours[i][f] != rows[i][f] && rows[i][f] != "stale");
            match first {
                None => println!(
                    "TRACE {program}: {name} never differs from this indexer (stale excluded)"
                ),
                Some(i) => {
                    let (b, idx, h) = &at[i];
                    println!(
                        "TRACE {program}: {name} first differs after block {b} tx {idx} {h}: this indexer {} (before {}), {program} {} (before {})",
                        ours[i][f],
                        if i > 0 { &ours[i - 1][f] } else { "-" },
                        rows[i][f],
                        if i > 0 { &rows[i - 1][f] } else { "-" }
                    );
                    if program == "go" {
                        let tx = by_hash[h.as_str()];
                        for log in &tx.logs {
                            let name = log
                                .topics()
                                .first()
                                .and_then(risex_abi::event_name)
                                .unwrap_or("?");
                            let mut d = format!("{:?}", risex_abi::decode(log).ok());
                            d.truncate(700);
                            println!("TRACE   log {name}: {d}");
                        }
                    }
                }
            }
        }
    }
    let _ = U256::ZERO;
}

/// Replays the liquidator's `taken` counter (`OrderBook::take` adds the steps of every `OnTakeLevel`,
/// `OrderBook::unfilled` empties it at the next `PlaceOrder` of the perps manager) over the blocks, and lists every
/// placement that finds more taken than its own size, and every `OnTakeLevel` whose steps were still unspent at
/// the end of a transaction.
pub fn taken_sim(start: &State, blocks: &[Block]) {
    use risex_abi::{Event, RisexEventsEvents as Ev};
    let mut taken: u64 = 0;
    let mut unspent_from: Option<(u64, u32, String)> = None;
    let (mut leaks, mut shown, mut wrong) = (0, 0, 0);
    for block in blocks {
        for tx in &block.txs {
            for log in &tx.logs {
                match risex_abi::decode(log) {
                    Ok(Event::Risex(Ev::OnTakeLevel_1(e))) => {
                        let step = start
                            .market(e.marketId)
                            .map_or(1, |m| u128::from(m.step_size))
                            .max(1);
                        let steps = (u128::try_from(e.matchedSize).unwrap_or(0) / step) as u64;
                        if taken == 0 {
                            unspent_from = Some((block.number, tx.index, tx.hash.clone()));
                        }
                        taken += steps;
                    }
                    Ok(Event::Risex(Ev::PlaceOrder(e))) => {
                        let size = u64::from(e.orderParams.sizeSteps);
                        if taken > size {
                            wrong += 1;
                            if shown < 6 {
                                shown += 1;
                                println!(
                                    "SIM block {} tx {} {}: PlaceOrder of {size} steps finds {taken} taken, first taken in {:?}",
                                    block.number, tx.index, tx.hash, unspent_from
                                );
                            }
                        }
                        taken = 0;
                    }
                    _ => {}
                }
            }
            // A transaction that ends with steps taken and no placement to spend them on.
            if taken != 0 {
                leaks += 1;
            }
        }
    }
    println!(
        "SIM transactions that end with taken steps not yet spent by a PlaceOrder: {leaks}; placements that found more taken than their size: {wrong}"
    );
}
