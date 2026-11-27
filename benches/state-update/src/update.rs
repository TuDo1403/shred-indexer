//! The cost of keeping state current: the replay fixture's 100 recorded blocks driven through each program's
//! own apply path, no network and no database, round by round.
//!
//! A round replays every block from the start state in one program; the programs take turns, the first one
//! rotating. A transaction's kind is decided once, from its logs, and the same units are timed in every
//! program.

use std::{collections::BTreeMap, hint::black_box, path::Path, time::Instant};

use alloy_primitives::{Address, I256, Log};
use alloy_rpc_types_eth::Log as RpcLog;
use risex_liquidator::{
    state::{
        account::{AccountEvent, AccountWorld},
        market::{MarketEvent, MarketWorld},
        price::{PriceEvent, PriceWorld, Trigger},
    },
    types::config::RISExAddresses,
};
use risex_state::state::State;

use crate::{golink::Go, liquidator::Liq, stats::stats};

pub const KINDS: [&str; 7] = [
    "price update",
    "order placed or cancelled",
    "fill",
    "deposit or withdrawal",
    "account setting",
    "market configuration",
    "other",
];

pub struct Tx {
    pub index: u32,
    pub hash: String,
    pub kind: usize,
    pub logs: Vec<Log>,
    pub rpc: Vec<RpcLog>,
}

pub struct Block {
    pub number: u64,
    pub timestamp: u64,
    pub txs: Vec<Tx>,
}

/// The kind of a transaction, from the names of its logs' events.
fn kind_of(logs: &[Log]) -> usize {
    let names: Vec<&str> = logs
        .iter()
        .filter_map(|l| l.topics().first().and_then(risex_abi::event_name))
        .collect();
    let has = |needles: &[&str]| names.iter().any(|n| needles.iter().any(|x| n.contains(x)));
    if has(&[
        "OnTakeLevel",
        "OnSettleMakerChunk",
        "MatchOtcOrder",
        "Liquidate",
    ]) {
        2
    } else if has(&[
        "DepositedCollateral",
        "WithdrawnCollateral",
        "PendingWithdrawal",
    ]) {
        3
    } else if has(&["PlaceOrder", "CancelOrder", "ReduceOnlyOrderAdjusted"]) {
        1
    } else if has(&["UpdateMarginMode", "UpdateLeverage", "UpdateIsolated"]) {
        4
    } else if has(&[
        "UpdateMarketConfig",
        "OpenMarket",
        "SetMarket",
        "SetOpenInterest",
        "Fee",
    ]) {
        5
    } else if !names.is_empty()
        && names.iter().all(|n| {
            [
                "OracleData",
                "PerpsImpactPrices",
                "PerpsPremiumEma",
                "FallbackPrice",
                "ValueUpdate",
            ]
            .iter()
            .any(|x| n.contains(x))
        })
    {
        0
    } else {
        6
    }
}

pub fn blocks(dir: &Path, first: u64, last: u64) -> Vec<Block> {
    let reader = rise_log::Reader::open(dir).expect("log");
    reader
        .blocks(first, last)
        .enumerate()
        .map(|(at, block)| {
            let block = block.expect("block").into_block();
            let number = first + at as u64;
            let txs = block
                .txs
                .into_iter()
                .map(|tx| {
                    let rpc = tx
                        .logs
                        .iter()
                        .enumerate()
                        .map(|(i, log)| RpcLog {
                            inner: log.clone(),
                            block_number: Some(number),
                            log_index: Some(u64::from(tx.first_log_index) + i as u64),
                            ..Default::default()
                        })
                        .collect();
                    Tx {
                        index: tx.tx_index,
                        hash: tx.tx_hash.to_string(),
                        kind: kind_of(&tx.logs),
                        logs: tx.logs,
                        rpc,
                    }
                })
                .collect();
            Block {
                number,
                timestamp: block.timestamp,
                txs,
            }
        })
        .collect()
}

/// What one program's rounds produced: every transaction's time by kind, every block's time, every round's time.
#[derive(Default)]
pub struct Series {
    pub by_kind: Vec<Vec<u64>>,
    pub blocks: Vec<u64>,
    pub rounds: Vec<u64>,
}

impl Series {
    fn new() -> Self {
        Self {
            by_kind: vec![Vec::new(); KINDS.len()],
            ..Self::default()
        }
    }

    fn print(&self, name: &str, txs: usize) {
        for (k, kind) in KINDS.iter().enumerate() {
            if self.by_kind[k].is_empty() {
                continue;
            }
            let (min, median, p99) = stats(&self.by_kind[k]);
            println!(
                "UPDATE {name:<12} per transaction, {kind:<26} n={:>8} min {min:>9} median {median:>9} p99 {p99:>9} ns",
                self.by_kind[k].len()
            );
        }
        let all: Vec<u64> = self.by_kind.iter().flatten().copied().collect();
        let (min, median, p99) = stats(&all);
        println!(
            "UPDATE {name:<12} per transaction, all kinds                n={:>8} min {min:>9} median {median:>9} p99 {p99:>9} ns",
            all.len()
        );
        let (min, median, p99) = stats(&self.blocks);
        println!(
            "UPDATE {name:<12} per block (n={}) min {min} median {median} p99 {p99} ns",
            self.blocks.len()
        );
        let (min, median, p99) = stats(&self.rounds);
        println!(
            "UPDATE {name:<12} per round of {txs} transactions: min {min} median {median} p99 {p99} ns; {:.0} transactions per second on one core at the median",
            txs as f64 / (median as f64 / 1e9)
        );
    }
}

fn timed(series: &mut Series, kind: usize, f: impl FnOnce()) -> u64 {
    let began = Instant::now();
    f();
    let ns = began.elapsed().as_nanos() as u64;
    series.by_kind[kind].push(ns);
    ns
}

/// This indexer: `apply_tx`, then what the reduce benchmark also takes inside the timer.
fn ours_round(start: &State, blocks: &[Block], keep: bool, series: &mut Series) -> State {
    let mut state = start.clone();
    let began = Instant::now();
    for block in blocks {
        state.begin_block(block.timestamp);
        let mut spent = 0;
        for tx in &block.txs {
            spent += timed(series, tx.kind, || {
                black_box(state.apply_tx(&tx.logs));
                state.opened_markets();
                state.take_inexact();
            });
        }
        if keep {
            series.blocks.push(spent);
        }
    }
    if keep {
        series.rounds.push(began.elapsed().as_nanos() as u64);
    }
    state
}

pub struct LiqWorlds {
    pub market: MarketWorld,
    pub account: AccountWorld,
    pub price: PriceWorld,
}

/// The mainnet contracts (`config/mainnet.toml`). The liquidator and the Go service both drop an order event whose
/// `protocol` is not the perps manager, so these must be the real ones.
pub fn addresses() -> RISExAddresses {
    let a = |s: &str| s.parse::<Address>().expect("address");
    RISExAddresses {
        perps_manager: a("0x53f10facfc8965750494e6965f5d6da39b41d852"),
        funding_rate: a("0x069edf2c2a3c93b54640ae142b9f5375fe4a207a"),
        risex_oracle: a("0x8fc4d0cf74cdf595254cb763d4c05d38df0e9503"),
        account_registry: a("0x1238991cac4e65902c08213e79909a9c813eebc3"),
        orders_manager: a("0xe03c1d5081eb2d0e6bfd62a949c5b12efa44f2cd"),
        collateral_manager: a("0x2c03c7d7e2974c6599b6b108879109281ef3f818"),
        collateral_limit_keeper: a("0x736fa7302976b42ebc67d301779c31e828070fad"),
        multicall3: Address::ZERO,
        risex_adapter: None,
        xlp_take_over_side_car: None,
        liquidation_whitelist: Default::default(),
    }
}

/// The liquidator: each log decoded and applied as its price indexer and portfolio indexer do, and after each
/// block the worlds are published (cloned). Reads from the chain at each head (`resolve`) are not run: they
/// are network.
fn liq_round(start: &Liq, blocks: &[Block], keep: bool, series: &mut Series) -> LiqWorlds {
    let (market, account) = start.portfolio.clone().expect("portfolio");
    let mut worlds = LiqWorlds {
        market,
        account,
        price: start.prices.clone().expect("prices"),
    };
    let addresses = addresses();
    let began = Instant::now();
    for block in blocks {
        let mut spent = 0;
        for tx in &block.txs {
            spent += timed(series, tx.kind, || {
                for log in &tx.rpc {
                    let trigger = Trigger::new(block.number, log.log_index.unwrap_or(0));
                    if let Ok(event) = PriceEvent::try_from(log) {
                        worlds.price.update(event, trigger);
                    } else if let Ok(event) = MarketEvent::try_from(log) {
                        if !matches!(event, MarketEvent::OpenMarket(_)) {
                            worlds.market.apply(event);
                        }
                    } else if let Ok(event) = AccountEvent::try_from(log) {
                        worlds.account.apply(event, &addresses);
                    }
                }
            });
        }
        let began_publish = Instant::now();
        black_box((
            worlds.market.clone(),
            worlds.account.clone(),
            worlds.price.clone(),
        ));
        spent += began_publish.elapsed().as_nanos() as u64;
        if keep {
            series.blocks.push(spent);
        }
    }
    if keep {
        series.rounds.push(began.elapsed().as_nanos() as u64);
    }
    worlds
}

pub struct Ended {
    pub ours: State,
    pub liq: LiqWorlds,
}

pub fn run(start: &State, liq: &Liq, go: &mut Go, blocks: &[Block], rounds: usize) -> Ended {
    let txs: usize = blocks.iter().map(|b| b.txs.len()).sum();
    let mut kinds = BTreeMap::new();
    for tx in blocks.iter().flat_map(|b| &b.txs) {
        *kinds.entry(KINDS[tx.kind]).or_insert(0usize) += 1;
    }
    println!(
        "UNITS {} blocks, {txs} transactions, by kind {kinds:?}",
        blocks.len()
    );
    let (mut ours, mut theirs, mut gos) = (Series::new(), Series::new(), Series::new());
    let mut last = None;
    let mut go_errors = 0;
    for round in 0..rounds + 10 {
        let keep = round >= 10;
        let (mut o, mut t, mut g) = (Series::new(), Series::new(), Series::new());
        for k in 0..3 {
            match (round + k) % 3 {
                0 => last = Some(ours_round(start, blocks, keep, &mut o)),
                1 => {
                    black_box(liq_round(liq, blocks, keep, &mut t));
                }
                _ => {
                    let (total, errors, times) = go.round();
                    go_errors = errors;
                    let mut times = times.into_iter();
                    for block in blocks {
                        let mut spent = 0;
                        for tx in &block.txs {
                            let ns = times.next().expect("a time per transaction");
                            g.by_kind[tx.kind].push(ns);
                            spent += ns;
                        }
                        g.blocks.push(spent);
                    }
                    g.rounds.push(total);
                }
            }
        }
        if keep {
            for (dst, src) in [(&mut ours, o), (&mut theirs, t), (&mut gos, g)] {
                for (k, v) in src.by_kind.into_iter().enumerate() {
                    dst.by_kind[k].extend(v);
                }
                dst.blocks.extend(src.blocks);
                dst.rounds.extend(src.rounds);
            }
        }
    }
    println!("rounds {rounds}, machine: {}", crate::uptime());
    ours.print("this indexer", txs);
    theirs.print("liquidator", txs);
    gos.print("go", txs);
    println!("UPDATE go: manager errors in the last round: {go_errors}");
    let end_liq = liq_round(liq, blocks, false, &mut Series::new());
    Ended {
        ours: last.expect("a round"),
        liq: end_liq,
    }
}

/// The fields the two programs share, after the same blocks: what this indexer holds against what the
/// liquidator's world holds. Nothing is tuned: every count is as found.
pub fn agree(e: &Ended) {
    let (ours, aw) = (&e.ours, &e.liq.account);
    let views = risex_views::sweep(ours);
    let view_of = |user: u32| {
        views
            .binary_search_by_key(&user, |v| v.user)
            .ok()
            .map(|i| &views[i])
    };

    // Marks.
    let marks = &e.liq.price.mark_prices;
    let differ: Vec<_> = marks
        .iter()
        .filter(|(m, mark)| ours.prices(**m).map(|p| p.mark) != Some(**mark))
        .collect();
    println!(
        "STATE marks: {} markets in the liquidator, {} differ from this indexer's computed mark {:?}",
        marks.len(),
        differ.len(),
        differ.first()
    );

    // Accounts.
    println!(
        "STATE accounts registered: this indexer {}, liquidator {}",
        ours.accounts().count(),
        aw.owners.len()
    );

    // Resting orders and what they add to each leg.
    let held: usize = ours.books().map(|(_, b)| b.orders().count()).sum();
    println!(
        "STATE resting orders: this indexer {held}, liquidator {} (it drops a filled maker when the maker claims it)",
        aw.book.len()
    );
    let (mut legs, mut differ, mut example) = (0, 0, None);
    // Of the differing legs: the liquidator lower or higher than this indexer, and the sums over all legs.
    let (mut lower, mut higher) = (0, 0);
    let (mut sum_ours, mut sum_theirs) =
        (alloy_primitives::U256::ZERO, alloy_primitives::U256::ZERO);
    for view in &views {
        for leg in &view.markets {
            legs += 1;
            let s = aw.book.sizes(view.user, leg.market);
            sum_ours += leg.buy + leg.sell;
            sum_theirs += s.buy + s.sell;
            if (s.buy + s.sell) < (leg.buy + leg.sell) {
                lower += 1;
            } else if (s.buy + s.sell) > (leg.buy + leg.sell) {
                higher += 1;
            }
            if (s.buy, s.sell, s.notional) != (leg.buy, leg.sell, leg.order_notional) {
                differ += 1;
                if differ <= 4 {
                    // The raw open size per side of the leg's resting orders, reduce-only apart and not.
                    let book = ours.book(leg.market).expect("book");
                    let mut raw = [[0u128; 2]; 2];
                    for (id, o) in book.user_orders(view.user) {
                        let open = u128::from(book.open_steps(id).unwrap_or(0))
                            * u128::from(book.step_size());
                        raw[usize::from(o.reduce_only)][id.side() as usize] += open;
                    }
                    println!(
                        "  DIAG user {} market {}: liquidator (buy {}, sell {}), this indexer's view (buy {}, sell {}), raw open sizes [ordinary, reduce-only] x [buy, sell] {raw:?}, position {}",
                        view.user, leg.market, s.buy, s.sell, leg.buy, leg.sell, leg.position.size
                    );
                }
                example.get_or_insert((
                    view.user,
                    leg.market,
                    (s.buy, s.sell, s.notional),
                    (leg.buy, leg.sell, leg.order_notional),
                ));
            }
        }
    }
    println!(
        "STATE order exposure, differing legs: the liquidator holds less on {lower}, more on {higher}; sum of buy + sell over all legs: this indexer {sum_ours}, liquidator {sum_theirs}"
    );
    let only_theirs = aw
        .positions
        .keys()
        .filter(|(u, m)| !view_of(*u).is_some_and(|v| v.markets.iter().any(|l| l.market == *m)))
        .count();
    println!(
        "STATE order exposure (buy, sell, notional) over {legs} legs of this indexer's views: {differ} differ, example {example:?}; legs only the liquidator lists {only_theirs}"
    );

    // Positions it still holds as read (the rest are stale until its next read from the chain).
    let (mut read, mut stale, mut differ, mut example) = (0, 0, 0, None);
    for (&(user, market), p) in &aw.positions {
        let Some((p, _)) = p else {
            stale += 1;
            continue;
        };
        read += 1;
        let ours_p = view_of(user)
            .and_then(|v| v.markets.iter().find(|l| l.market == market))
            .map(|l| l.position);
        let same = ours_p.is_some_and(|q| {
            (
                p.size,
                p.quoteAmount,
                p.lastFundingPayment,
                p.leverage,
                p.marginMode,
            ) == (
                q.size,
                q.quote,
                q.last_funding,
                q.leverage,
                q.margin_mode as u8,
            ) && u128::try_from(p.isolatedUsdcBalance).ok() == Some(q.isolated_balance)
        });
        if !same {
            differ += 1;
            example.get_or_insert((user, market, p.size, ours_p.map(|q| q.size)));
        }
    }
    println!(
        "STATE positions: {read} read and held by the liquidator, {stale} stale (None, to be read from the chain); of those read, {differ} differ from this indexer's projected position, example {example:?}"
    );

    // Collateral it still holds as read.
    let (mut read, mut stale, mut differ, mut example) = (0, 0, 0, None);
    for (&user, c) in &aw.collateral {
        let Some(c) = c else {
            stale += 1;
            continue;
        };
        read += 1;
        let ours_c = view_of(user).and_then(|v| {
            let pnl = v
                .markets
                .iter()
                .filter_map(|l| l.facts)
                .fold(alloy_primitives::I256::ZERO, |a, f| a + f.pnl);
            Some(v.stored? + pnl)
        });
        if ours_c != Some(c.stored + c.projected_pnl) {
            differ += 1;
            example.get_or_insert((user, c.stored + c.projected_pnl, ours_c));
        }
    }
    println!(
        "STATE collateral (stored + projected PnL): {read} read and held, {stale} stale; of those read, {differ} differ, example {example:?}"
    );
    println!(
        "STATE the liquidator would read from the chain at its next head: {} users, {} legs",
        aw.collateral.values().filter(|c| c.is_none()).count(),
        aw.positions.values().filter(|p| p.is_none()).count()
    );
}

/// The blocks as JSON lines for the Go benchmark: every transaction with its kind and its logs as the chain
/// gave them (address, topics, data, block-global log index).
pub fn write_blocks(path: &Path, blocks: &[Block]) {
    use std::io::Write;
    let mut out = std::io::BufWriter::new(std::fs::File::create(path).expect("blocks file"));
    for block in blocks {
        let txs: Vec<_> = block
            .txs
            .iter()
            .map(|tx| {
                let logs: Vec<_> = tx
                    .rpc
                    .iter()
                    .map(|l| {
                        serde_json::json!({
                            "address": l.inner.address.to_string(),
                            "topics": l.inner.topics().iter().map(ToString::to_string).collect::<Vec<_>>(),
                            "data": l.inner.data.data.to_string(),
                            "index": l.log_index,
                        })
                    })
                    .collect();
                serde_json::json!({"index": tx.index, "hash": tx.hash, "kind": tx.kind, "logs": logs})
            })
            .collect();
        let line =
            serde_json::json!({"block": block.number, "timestamp": block.timestamp, "txs": txs});
        writeln!(out, "{line}").expect("write");
    }
}

/// What the Go managers hold after the same blocks, from the file the server dumped, against this indexer's
/// state: marks, funding, balances, positions with a size, and resting orders by side. As found.
pub fn agree_go(e: &Ended, dump: &Path) {
    use std::collections::HashMap;
    let ours = &e.ours;
    let views = risex_views::sweep(ours);
    let owner_user: HashMap<String, u32> = ours
        .accounts()
        .map(|(u, a)| (a.to_string().to_lowercase(), u))
        .collect();
    let view_of = |user: u32| {
        views
            .binary_search_by_key(&user, |v| v.user)
            .ok()
            .map(|i| &views[i])
    };
    let text = std::fs::read_to_string(dump).expect("go dump");
    let (mut marks, mut mark_diff, mut fund, mut fund_diff) = (0, 0, 0, 0);
    let (mut bal, mut bal_diff, mut bal_ex) = (0, 0, None);
    let mut go_pos: HashMap<(u32, u16), [String; 5]> = HashMap::new();
    let mut go_orders: HashMap<(u32, u16, u8), u128> = HashMap::new();
    let mut go_order_count = 0;
    let (mut unknown_owner, mut ports) = (0, 0);
    for line in text.lines() {
        let v: serde_json::Value = serde_json::from_str(line).expect("json");
        let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
        match v["kind"].as_str().unwrap_or("") {
            "mark" => {
                marks += 1;
                let m = v["market"].as_u64().unwrap() as u16;
                if ours.prices(m).map(|p| p.mark.to_string()) != Some(s("mark")) {
                    mark_diff += 1;
                }
            }
            "funding" => {
                fund += 1;
                let m = v["market"].as_u64().unwrap() as u16;
                if ours.market(m).map(|x| x.funding.accumulated.to_string()) != Some(s("funding")) {
                    fund_diff += 1;
                }
            }
            "portfolio" => {
                ports += 1;
                let Some(&user) = owner_user.get(&s("owner")) else {
                    unknown_owner += 1;
                    continue;
                };
                if let Some(view) = view_of(user) {
                    let pnl = view
                        .markets
                        .iter()
                        .filter_map(|l| l.facts)
                        .fold(I256::ZERO, |a, f| a + f.pnl);
                    let theirs = s("balance");
                    let mine = view.stored.map(|x| (x + pnl).to_string());
                    bal += 1;
                    if mine.as_deref() != Some(theirs.as_str()) {
                        bal_diff += 1;
                        bal_ex.get_or_insert((user, theirs, mine));
                    }
                }
                for p in v["positions"].as_array().into_iter().flatten() {
                    if p["size"].as_str() != Some("0") {
                        let key = (user, p["market"].as_u64().unwrap() as u16);
                        let f = |k: &str| p[k].as_str().unwrap_or("").to_string();
                        let mode = p["mode"].as_u64().unwrap_or(9).to_string();
                        go_pos.insert(
                            key,
                            [
                                f("size"),
                                f("quote"),
                                f("last_funding"),
                                mode,
                                f("isolated"),
                            ],
                        );
                    }
                }
            }
            "order" => {
                go_order_count += 1;
                if let Some(&user) = owner_user.get(&s("owner")) {
                    let key = (
                        user,
                        v["market"].as_u64().unwrap() as u16,
                        v["side"].as_u64().unwrap() as u8,
                    );
                    *go_orders.entry(key).or_default() += s("open").parse::<u128>().unwrap_or(0);
                }
            }
            _ => {}
        }
    }
    println!(
        "STATE go marks: {marks} markets, {mark_diff} differ from this indexer's computed mark; funding: {fund} markets, {fund_diff} differ"
    );
    println!(
        "STATE go balances (stored + projected PnL): {bal} accounts compared of {ports} portfolios ({unknown_owner} owners unknown to this indexer), {bal_diff} differ, example {bal_ex:?}"
    );
    // Positions with a size on either side.
    let mut mine: HashMap<(u32, u16), [String; 5]> = HashMap::new();
    for view in &views {
        for leg in &view.markets {
            let p = leg.position;
            if p.size != 0 {
                mine.insert(
                    (view.user, leg.market),
                    [
                        p.size.to_string(),
                        p.quote.to_string(),
                        p.last_funding.to_string(),
                        (p.margin_mode as u8).to_string(),
                        p.isolated_balance.to_string(),
                    ],
                );
            }
        }
    }
    let both = mine.keys().filter(|k| go_pos.contains_key(k)).count();
    let differ = mine
        .iter()
        .filter(|(k, v)| go_pos.get(k).is_some_and(|g| g != *v))
        .count();
    let example = mine
        .iter()
        .find(|(k, v)| go_pos.get(k).is_some_and(|g| g != *v))
        .map(|(k, v)| (k, v, &go_pos[k]));
    println!(
        "STATE go positions with a size: this indexer {}, go {}, in both {both}, differing in size, quote, funding, mode or isolated balance {differ}, example {example:?}",
        mine.len(),
        go_pos.len()
    );
    // Resting orders by (user, market, side).
    let mut mine_orders: HashMap<(u32, u16, u8), u128> = HashMap::new();
    let mut count = 0;
    for (market, book) in ours.books() {
        for (id, _) in book.orders() {
            count += 1;
            let open = u128::from(book.open_steps(id).unwrap_or(0)) * u128::from(book.step_size());
            *mine_orders
                .entry((id.owner(), market, id.side() as u8))
                .or_default() += open;
        }
    }
    let keys: std::collections::BTreeSet<_> = mine_orders.keys().chain(go_orders.keys()).collect();
    let differ = keys
        .iter()
        .filter(|k| {
            mine_orders.get(**k).copied().unwrap_or(0) != go_orders.get(**k).copied().unwrap_or(0)
        })
        .count();
    let example = keys
        .iter()
        .find(|k| {
            mine_orders.get(**k).copied().unwrap_or(0) != go_orders.get(**k).copied().unwrap_or(0)
        })
        .map(|k| (k, mine_orders.get(*k), go_orders.get(*k)));
    println!(
        "STATE go resting orders: this indexer {count}, go {go_order_count}; open size per (user, market, side) over {} keys: {differ} differ, example {example:?}",
        keys.len()
    );
}
