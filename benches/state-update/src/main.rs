//! Liquidation detection of three programs on one mainnet population: this indexer's liquidatable monitor,
//! `risex-liquidator`'s health monitor and the Go liquidation service's detection.
//!
//! `detect-bench export <fixture> <out>` writes the population at 1x, 4x and 16x and the price transaction.
//! `detect-bench run <fixture> <out> <go test binary> [rounds]` loads them into the three programs, checks
//! that they agree, and times them. See README.md.

mod golink;
mod liquidator;
mod ours;
mod pop;
mod stats;
mod trace;
mod update;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    hint::black_box,
    path::{Path, PathBuf},
    process::Command,
};

use alloy_primitives::{I256, U256};
use alloy_rpc_types_eth::Log as RpcLog;
use risex_abi::{Event, RisexEventsEvents as Ev};
use risex_liquidator::{
    state::price::{PriceEvent, PriceWorld},
    types::risk::{Risk, Verdict},
};
use risex_state::state::State;
use risex_views::{account_view, sweep, unhealthy};

use crate::{
    golink::Go,
    liquidator::Liq,
    ours::Rig,
    pop::Rec,
    stats::{interleave, report, time},
};

#[cfg(not(feature = "count-heap"))]
#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// mimalloc, counting the bytes allocated and not yet freed (the `mem` command's measure of a state).
#[cfg(feature = "count-heap")]
mod counting {
    use std::alloc::{GlobalAlloc, Layout};
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

    pub static LIVE: AtomicUsize = AtomicUsize::new(0);
    pub struct Counting;

    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            LIVE.fetch_add(l.size(), Relaxed);
            unsafe { mimalloc::MiMalloc.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            LIVE.fetch_sub(l.size(), Relaxed);
            unsafe { mimalloc::MiMalloc.dealloc(p, l) }
        }
        unsafe fn realloc(&self, p: *mut u8, l: Layout, new: usize) -> *mut u8 {
            LIVE.fetch_add(new, Relaxed);
            LIVE.fetch_sub(l.size(), Relaxed);
            unsafe { mimalloc::MiMalloc.realloc(p, l, new) }
        }
    }

    #[global_allocator]
    static ALLOC: Counting = Counting;
}

/// Live heap bytes, when counting.
fn live() -> usize {
    #[cfg(feature = "count-heap")]
    {
        counting::LIVE.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(feature = "count-heap"))]
    {
        0
    }
}

/// The recorded price transaction.
struct Tx {
    block: u64,
    index: u32,
    hash: String,
    logs: Vec<alloy_primitives::Log>,
}

fn is_price_event(event: &Event) -> bool {
    match event {
        Event::Stork(_) => true,
        Event::Risex(event) => matches!(
            event,
            Ev::OracleData(_)
                | Ev::PerpsImpactPricesUpdated(_)
                | Ev::PerpsPremiumEmaUpdated(_)
                | Ev::FallbackPriceUpdated(_)
        ),
    }
}

/// The fixture's state at its start, brought to just before its first transaction whose logs are all
/// oracle or Stork price events, and that transaction.
fn fixture(dir: &Path) -> (State, u64, Tx) {
    let (header, mut pre) = rise_store::read::<State>(
        &dir.join("anchors/26946852.snap"),
        &risex_state::reducer_version(),
    )
    .expect("snapshot");
    let reader = rise_log::Reader::open(dir).expect("log");
    let blocks = reader.blocks(header.block + 1, header.block + 100);
    for (at, block) in blocks.enumerate() {
        let block = block.expect("block").into_block();
        pre.begin_block(block.timestamp);
        for tx in block.txs {
            let price_only = !tx.logs.is_empty()
                && tx
                    .logs
                    .iter()
                    .all(|log| risex_abi::decode(log).is_ok_and(|e| is_price_event(&e)));
            if price_only {
                let number = header.block + 1 + at as u64;
                let hash = tx.tx_hash.to_string();
                return (
                    pre,
                    header.block,
                    Tx {
                        block: number,
                        index: tx.tx_index,
                        hash,
                        logs: tx.logs,
                    },
                );
            }
            pre.apply_tx(&tx.logs);
            pre.opened_markets();
            pre.take_inexact();
        }
    }
    panic!("no price-only transaction in the fixture");
}

/// What the liquidator's price subscription delivers of the transaction: the oracle contract's own logs.
fn oracle_logs(tx: &Tx) -> Vec<RpcLog> {
    let oracle = tx
        .logs
        .iter()
        .find(|log| matches!(risex_abi::decode(log), Ok(Event::Risex(Ev::OracleData(_)))))
        .map(|log| log.address);
    tx.logs
        .iter()
        .enumerate()
        .filter(|(_, log)| Some(log.address) == oracle)
        .map(|(i, log)| RpcLog {
            inner: log.clone(),
            block_number: Some(tx.block),
            log_index: Some(i as u64),
            ..Default::default()
        })
        .collect()
}

fn marks(state: &State) -> BTreeMap<String, String> {
    state
        .markets()
        .filter_map(|(id, _)| Some((id.to_string(), state.prices(id)?.mark.to_string())))
        .collect()
}

fn export(fixture_dir: &Path, out: &Path) {
    let (pre, _, tx) = fixture(fixture_dir);
    std::fs::create_dir_all(out).expect("out dir");
    let mut post = pre.clone();
    post.apply_tx(&tx.logs);
    let samples: Vec<_> = oracle_logs(&tx)
        .iter()
        .filter_map(|log| PriceEvent::try_from(log).ok())
        .map(|e| serde_json::json!({"market": e.market_id, "mark": e.mark_price.to_string()}))
        .collect();
    let info = serde_json::json!({
        "block": tx.block, "tx_index": tx.index, "hash": tx.hash, "logs": tx.logs.len(),
        "samples": samples, "marks_before": marks(&pre), "marks_after": marks(&post),
    });
    std::fs::write(
        out.join("tx.json"),
        serde_json::to_vec_pretty(&info).expect("json"),
    )
    .expect("tx.json");
    let (header, anchor) = rise_store::read::<State>(
        &fixture_dir.join("anchors/26946852.snap"),
        &risex_state::reducer_version(),
    )
    .expect("snapshot");
    pop::write(&out.join("pop-anchor.jsonl"), &anchor, header.block, 1).expect("population");
    update::write_blocks(
        &out.join("blocks.jsonl"),
        &update::blocks(fixture_dir, header.block + 1, header.block + 100),
    );
    for k in [1, 4, 16] {
        pop::write(
            &out.join(format!("pop-x{k}.jsonl")),
            &pop::scaled(&pre, k),
            tx.block - 1,
            k,
        )
        .expect("population");
        println!("wrote pop-x{k}.jsonl");
    }
}

type Key = (u32, Option<u16>);

fn liquidator_set(risks: &BTreeMap<Risk, Verdict>) -> BTreeMap<Key, bool> {
    risks
        .iter()
        .map(|(risk, verdict)| {
            let key = match *risk {
                Risk::Cross { user_id, .. } => (user_id, None),
                Risk::Isolated {
                    user_id, market_id, ..
                } => (user_id, Some(market_id)),
            };
            (key, matches!(verdict, Verdict::Closeout(_)))
        })
        .collect()
}

fn go_set(lines: &[String], owners: &HashMap<String, u32>) -> BTreeMap<Key, bool> {
    lines
        .iter()
        .map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            match f[0] {
                "cross" => ((owners[f[1]], None), f[2] == "2"),
                _ => (
                    (owners[f[1]], Some(f[2].parse().expect("market"))),
                    f[3] == "2",
                ),
            }
        })
        .collect()
}

fn compare(a: &str, sa: &BTreeMap<Key, bool>, b: &str, sb: &BTreeMap<Key, bool>) {
    let both = sa.keys().filter(|k| sb.contains_key(k)).count();
    let closeout_differs = sa
        .iter()
        .filter(|(k, c)| sb.get(k).is_some_and(|d| d != *c))
        .count();
    println!(
        "AGREE {a} {} units vs {b} {} units: both {both}, only {a} {}, only {b} {}, closeout flag differs on {closeout_differs}",
        sa.len(),
        sb.len(),
        sa.len() - both,
        sb.len() - both
    );
    for (name, s, o) in [(a, sa, sb), (b, sb, sa)] {
        for key in s.keys().filter(|k| !o.contains_key(k)).take(5) {
            println!(
                "  only {name}: user {} market {:?} closeout {}",
                key.0, key.1, s[key]
            );
        }
    }
}

pub fn uptime() -> String {
    let out = Command::new("uptime").output().expect("uptime");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

#[expect(
    clippy::too_many_lines,
    reason = "one run, measurement after measurement"
)]
fn run(fixture_dir: &Path, out: &Path, go_binary: &Path, rounds: usize) {
    println!("machine: {}", uptime());
    let (pre, _, tx) = fixture(fixture_dir);
    println!(
        "price transaction: block {} tx {} ({}), {} logs",
        tx.block,
        tx.index,
        tx.hash,
        tx.logs.len()
    );
    let logs = oracle_logs(&tx);
    for k in [1u32, 4, 16] {
        println!("=== {k}x ===");
        let pre_k = pop::scaled(&pre, k);
        let mut post_k = pre_k.clone();
        post_k.apply_tx(&tx.logs);
        let pop_path = out.join(format!("pop-x{k}.jsonl"));
        let recs = pop::read(&pop_path);
        let owners: HashMap<String, u32> = recs
            .iter()
            .filter_map(|r| match r {
                Rec::Account { user, owner, .. } => Some((owner.to_lowercase(), *user)),
                _ => None,
            })
            .collect();
        let owner_of: HashMap<u32, String> = owners.iter().map(|(o, u)| (*u, o.clone())).collect();
        let liq = Liq::load(&recs, tx.block - 1);
        let mut go = Go::spawn(go_binary, &pop_path, &out.join("tx.json"));

        // ---- counts ----
        let views = sweep(&pre_k);
        let count = |f: fn(&Rec) -> bool| recs.iter().filter(|r| f(r)).count();
        println!(
            "COUNTS population: markets {}, registered accounts {}, accounts with a view {}, accounts with a leg {}, legs {}, resting orders {}",
            count(|r| matches!(r, Rec::Market { .. })),
            count(|r| matches!(r, Rec::Account { .. })),
            count(|r| matches!(
                r,
                Rec::Account {
                    stored: Some(_),
                    ..
                }
            )),
            count(|r| matches!(r, Rec::Account { legs, .. } if *legs > 0)),
            count(|r| matches!(r, Rec::Leg { .. })),
            count(|r| matches!(r, Rec::Order { .. })),
        );
        let (mw, aw) = liq.portfolio.as_ref().expect("portfolio");
        println!(
            "COUNTS liquidator: markets {}, accounts with collateral {}, legs {}, resting orders {}, owners {}, dirty {}",
            mw.markets.len(),
            aw.collateral.len(),
            aw.positions.len(),
            aw.book.len(),
            aw.owners.len(),
            aw.dirty().len()
        );
        println!("COUNTS go: {}", go.ask("counts"));
        let mut b = Rig::start(pre_k.clone(), false);
        let mut c = Rig::start(pre_k.clone(), true);
        println!(
            "COUNTS this indexer: markets {}, accounts with a view {}, legs in the views {}, shard records B {} C {}",
            pre_k.markets().count(),
            views.len(),
            views.iter().map(|v| v.markets.len()).sum::<usize>(),
            b.shard.accounts(),
            c.shard.accounts(),
        );
        drop(views);

        // ---- the marks each program holds after the transaction ----
        let mut after_prices = liq.prices.clone();
        let mut world = liq.prices.clone().expect("prices");
        Liq::apply(&mut world, &mut after_prices, &logs, tx.block);
        let after = after_prices.clone().expect("prices after");
        let mut differ = Vec::new();
        for (market, mark) in &after.mark_prices {
            let ours = post_k.prices(*market).map(|p| p.mark);
            if ours != Some(*mark) {
                differ.push((*market, *mark, ours));
            }
        }
        let moved: Vec<u16> = pre_k
            .markets()
            .map(|(id, _)| id)
            .filter(|&id| pre_k.prices(id).map(|p| p.mark) != post_k.prices(id).map(|p| p.mark))
            .collect();
        let holders = |market: u16| {
            recs.iter()
                .filter(|r| matches!(r, Rec::Leg { market: m, .. } | Rec::Order { market: m, .. } if *m == market))
                .count()
        };
        println!(
            "TRANSACTION: {} OracleData logs name {} markets; the computed mark moves in markets {:?}, with {:?} legs and resting orders",
            logs.len(),
            logs.iter()
                .filter_map(|l| PriceEvent::try_from(l).ok())
                .map(|e| e.market_id)
                .collect::<BTreeSet<_>>()
                .len(),
            moved,
            moved.iter().map(|&m| holders(m)).collect::<Vec<_>>(),
        );
        println!(
            "MARKS after the transaction: {} markets, the oracle's OracleData mark differs from this indexer's computed mark in {} {:?}",
            after.mark_prices.len(),
            differ.len(),
            differ.first()
        );

        // ---- the flagged sets ----
        b.apply(&tx.logs);
        b.publish();
        c.apply(&tx.logs);
        c.publish();
        let set = |rig: &Rig| {
            rig.flagged()
                .0
                .into_iter()
                .map(|(u, m, c)| ((u, m), c))
                .collect::<BTreeMap<Key, bool>>()
        };
        let (sb, sc) = (set(&b), set(&c));
        let full: BTreeMap<Key, bool> = unhealthy(&sweep(&post_k))
            .into_iter()
            .map(|(u, m, h)| ((u, m), h == risex_state::margin::Health::Closeout))
            .collect();
        let sl = liquidator_set(&liq.detect(&after_prices));
        go.ask("reset");
        go.ns("apply");
        let sg = go_set(&go.flags(), &owners);
        println!(
            "FLAGGED after the transaction: recheck {} (unknown units {}), wake {} (unknown {}), full pass {}, liquidator {}, go {}",
            sb.len(),
            b.flagged().1,
            sc.len(),
            c.flagged().1,
            full.len(),
            sl.len(),
            sg.len()
        );
        compare("this-indexer-recheck", &sb, "this-indexer-wake", &sc);
        compare("this-indexer-full", &full, "this-indexer-recheck", &sb);
        compare("this-indexer-full", &full, "liquidator", &sl);
        compare("this-indexer-full", &full, "go", &sg);
        compare("liquidator", &sl, "go", &sg);
        b.reset();
        c.reset();
        scenarios(&pre_k, &mut b, &mut c, &liq, &mut go, &owners);

        // ---- (a) detection after the price transaction, (d) applying it ----
        let (mut d_b, mut d_c, mut d_l, mut d_g) = (vec![], vec![], vec![], vec![]);
        let before_prices = liq.prices.clone().expect("prices");
        interleave(
            &format!("a detection after the price transaction x{k}"),
            rounds,
            vec![
                (
                    "this indexer, recheck",
                    Box::new(|| {
                        d_b.push(b.apply(&tx.logs));
                        let (p, s) = b.publish();
                        b.reset();
                        p + s
                    }),
                ),
                (
                    "this indexer, wake",
                    Box::new(|| {
                        d_c.push(c.apply(&tx.logs));
                        let (p, s) = c.publish();
                        c.reset();
                        p + s
                    }),
                ),
                (
                    "liquidator",
                    Box::new(|| {
                        let mut world = before_prices.clone();
                        let mut published = None;
                        d_l.push(time(|| {
                            Liq::apply(&mut world, &mut published, &logs, tx.block)
                        }));
                        time(|| {
                            black_box(liq.detect(&published));
                        })
                    }),
                ),
                (
                    "go",
                    Box::new(|| {
                        go.ask("reset");
                        d_g.push(go.ns("apply"));
                        go.ns("price")
                    }),
                ),
            ],
        );
        println!("(d) applying the price transaction itself:");
        report("d apply", "this indexer, reducer", &d_b[10..]);
        report("d apply", "liquidator, price indexer", &d_l[10..]);
        report("d apply", "go, mark price manager", &d_g[10..]);
        black_box(&d_c);

        // ---- (a2) the largest market's mark down 5 %, from the state before the transaction ----
        let (market, mark) = pre_k
            .markets()
            .filter_map(|(id, m)| Some((id, m.open_interest, pre_k.prices(id)?.mark)))
            .max_by_key(|&(_, oi, mark)| U256::from(oi) * mark)
            .map(|(id, _, mark)| (id, mark))
            .expect("a market with a mark");
        let down = mark * U256::from(95) / U256::from(100);
        let mut moved_prices = liq.prices.clone();
        moved_prices
            .as_mut()
            .expect("prices")
            .mark_prices
            .insert(market, down);
        interleave(
            &format!("a2 market {market} mark down 5% x{k}"),
            rounds,
            vec![
                (
                    "this indexer, recheck",
                    Box::new(|| {
                        set_mark(&mut b.state, market, down);
                        let (p, s) = b.publish();
                        b.reset();
                        p + s
                    }),
                ),
                (
                    "this indexer, wake",
                    Box::new(|| {
                        set_mark(&mut c.state, market, down);
                        let (p, s) = c.publish();
                        c.reset();
                        p + s
                    }),
                ),
                (
                    "liquidator",
                    Box::new(|| {
                        time(|| {
                            black_box(liq.detect(&moved_prices));
                        })
                    }),
                ),
                (
                    "go",
                    Box::new(|| {
                        go.ask("reset");
                        go.ask(&format!("setmark {market} {down}"));
                        go.ns(&format!("detect1 {market}"))
                    }),
                ),
            ],
        );
        go.ask("reset");
        go.ns("apply");

        // ---- (b) a full pass over every account ----
        interleave(
            &format!("b full pass x{k}"),
            rounds,
            vec![
                (
                    "this indexer, sweep",
                    Box::new(|| {
                        time(|| {
                            black_box(unhealthy(&sweep(black_box(&post_k))));
                        })
                    }),
                ),
                (
                    "liquidator",
                    Box::new(|| {
                        time(|| {
                            black_box(liq.detect(&after_prices));
                        })
                    }),
                ),
                ("go", Box::new(|| go.ns("full"))),
            ],
        );

        // ---- (c) one account ----
        let users: Vec<u32> = aw.collateral.keys().copied().collect();
        let sample: Vec<u32> = (0..1000).map(|i| users[i * users.len() / 1000]).collect();
        assert_eq!(sample.iter().collect::<BTreeSet<_>>().len(), 1000);
        let (mut t_o, mut t_l) = (vec![], vec![]);
        for &user in &sample {
            let mut ro = Vec::new();
            let mut rl = Vec::new();
            for _ in 0..5 {
                ro.push(time(|| {
                    black_box(account_view(black_box(&post_k), user));
                }));
                rl.push(
                    time(|| {
                        for _ in 0..32 {
                            liq_one(&liq, &after_prices, user);
                        }
                    }) / 32,
                );
            }
            ro.sort_unstable();
            rl.sort_unstable();
            t_o.push(ro[2]);
            t_l.push(rl[2]);
        }
        let owners_list: Vec<&str> = sample.iter().map(|u| owner_of[u].as_str()).collect();
        let t_g: Vec<u64> = go
            .ask(&format!("acct {}", owners_list.join(" ")))
            .split_whitespace()
            .map(|n| n.parse().expect("ns"))
            .collect();
        println!(
            "(c) one account, per-account median of 5 over 1000 accounts, one program after the other:"
        );
        report("c one account", "this indexer, account_view", &t_o);
        report("c one account", "liquidator, health::cross", &t_l);
        report("c one account", "go, evaluate*Health", &t_g);

        // ---- (e) an account change without a price move ----
        let probe = sweep(&pre_k)
            .iter()
            .find(|v| v.markets.len() == 2)
            .map(|v| v.user)
            .expect("an account with two legs");
        let token = pre_k.balance_tokens().next().expect("a token");
        let mut flip = 0i64;
        let owner = owner_of[&probe].clone();
        let (mut e_b, mut e_c) = (vec![], vec![]);
        for (rig, sink) in [(&mut b, &mut e_b), (&mut c, &mut e_c)] {
            for _ in 0..rounds + 10 {
                flip += 1;
                let balance = rig.state.balance(token, probe);
                rig.state.set_balance(
                    token,
                    probe,
                    balance + I256::try_from(1 + (flip & 1)).expect("small"),
                );
                let (p, s) = rig.publish();
                sink.push(p + s);
            }
        }
        let (mut e_l, mut e_g) = (vec![], vec![]);
        for _ in 0..rounds + 10 {
            e_l.push(liq_deposit(&liq, &owner));
            e_g.push(go.ns(&format!("change {owner}")));
        }
        println!("(e) one deposit, no price move:");
        report("e account change", "this indexer, recheck", &e_b[10..]);
        report("e account change", "this indexer, wake", &e_c[10..]);
        report("e account change", "liquidator, apply only", &e_l[10..]);
        report("e account change", "go, portfolio manager", &e_g[10..]);
    }
    println!("machine: {}", uptime());
}

/// Sets the market's mark to exactly `price`: both impact prices and the mark feed's observation, so that the
/// median of three is `price` whatever the premium EMA.
fn set_mark(state: &mut State, market: u16, price: U256) {
    let feed = state
        .oracle()
        .market(market)
        .and_then(|m| m.mark_feed)
        .expect("mark feed");
    let now_ns = state.now() * 1_000_000_000;
    let m = state.oracle_mut().market_mut(market);
    m.impact_bid = price;
    m.impact_ask = price;
    let f = state.oracle_mut().feed_mut(feed);
    if f.fallback_only {
        f.fallback_price = price;
        f.fallback_timestamp_ns = now_ns;
    } else {
        f.stork_value = I256::from_raw(price);
        f.stork_timestamp_ns = now_ns;
    }
    assert_eq!(state.prices(market).expect("mark").mark, price);
}

/// The same mark moves on all three programs, from the state before the recorded transaction: the largest
/// market by open interest notional down 5, 10 and 20 % and up 10 %. The recorded transaction flags nothing,
/// so these are where a difference in margin rules can show.
fn scenarios(
    pre: &State,
    b: &mut Rig,
    c: &mut Rig,
    liq: &Liq,
    go: &mut Go,
    owners: &HashMap<String, u32>,
) {
    let (market, mark) = pre
        .markets()
        .filter_map(|(id, m)| Some((id, m.open_interest, pre.prices(id)?.mark)))
        .max_by_key(|&(_, oi, mark)| U256::from(oi) * mark)
        .map(|(id, _, mark)| (id, mark))
        .expect("a market with a mark");
    println!("SCENARIOS largest market by open interest notional: {market}, mark {mark}");
    for pct in [-5i64, -10, -20, 10] {
        let price = mark * U256::from(100 + pct) / U256::from(100);
        let mut moved = pre.clone();
        set_mark(&mut moved, market, price);
        let full: BTreeMap<Key, bool> = unhealthy(&sweep(&moved))
            .into_iter()
            .map(|(u, m, h)| ((u, m), h == risex_state::margin::Health::Closeout))
            .collect();
        let mut prices = liq.prices.clone();
        prices
            .as_mut()
            .expect("prices")
            .mark_prices
            .insert(market, price);
        let sl = liquidator_set(&liq.detect(&prices));
        go.ask("reset");
        go.ask(&format!("setmark {market} {price}"));
        let sg = go_set(&go.flags_all(), owners);
        let mut monitors = Vec::new();
        for rig in [&mut *b, &mut *c] {
            set_mark(&mut rig.state, market, price);
            rig.publish();
            monitors.push(
                rig.flagged()
                    .0
                    .into_iter()
                    .map(|(u, m, c)| ((u, m), c))
                    .collect::<BTreeMap<Key, bool>>(),
            );
            rig.reset();
        }
        println!("SCENARIO market {market} {pct:+}%:");
        compare(
            "this-indexer-full",
            &full,
            "this-indexer-recheck",
            &monitors[0],
        );
        compare(
            "this-indexer-full",
            &full,
            "this-indexer-wake",
            &monitors[1],
        );
        compare("this-indexer-full", &full, "liquidator", &sl);
        compare("this-indexer-full", &full, "go", &sg);
        compare("liquidator", &sl, "go", &sg);
    }
    go.ask("reset");
}

/// One account's check as the monitor makes it.
fn liq_one(liq: &Liq, prices: &Option<PriceWorld>, user: u32) {
    let (mw, aw) = liq.portfolio.as_ref().expect("portfolio");
    let pw = prices.as_ref().expect("prices");
    let cross = risex_liquidator::state::health::cross(aw, mw, pw, black_box(user));
    for (market, position) in aw.positions_of(user) {
        black_box(
            position.as_ref().and_then(|(p, _)| {
                risex_liquidator::state::health::isolated_leg(mw, pw, market, p)
            }),
        );
    }
    black_box(cross);
}

/// The liquidator's reaction to a deposit event: its account world marks the user's collateral stale, and
/// the dirty checker reads it from the chain on its next 1/16 s tick (not run here).
fn liq_deposit(liq: &Liq, owner: &str) -> u64 {
    use risex_liquidator::{
        common::abi::CollateralManager::DepositedCollateral, state::account::AccountEvent,
        types::config::RISExAddresses,
    };
    let (_, aw) = liq.portfolio.as_ref().expect("portfolio");
    let mut world = aw.clone();
    let address = owner.parse().expect("address");
    let addresses = RISExAddresses {
        perps_manager: Default::default(),
        funding_rate: Default::default(),
        risex_oracle: Default::default(),
        account_registry: Default::default(),
        orders_manager: Default::default(),
        collateral_manager: Default::default(),
        collateral_limit_keeper: Default::default(),
        multicall3: Default::default(),
        risex_adapter: None,
        xlp_take_over_side_car: None,
        liquidation_whitelist: Default::default(),
    };
    let event = DepositedCollateral {
        payer: address,
        receiver: address,
        token: Default::default(),
        amount: U256::from(1),
    };
    time(|| world.apply(AccountEvent::DepositedCollateral(event), &addresses))
}

/// Resident set of this process, KiB.
fn rss() -> u64 {
    let out = Command::new("ps")
        .args(["-o", "rss=", "-p", &std::process::id().to_string()])
        .output()
        .expect("ps");
    String::from_utf8_lossy(&out.stdout)
        .trim()
        .parse()
        .expect("rss")
}

/// `update`: the cost of keeping state current, then the agreement of the states it ends in.
fn update(fixture_dir: &Path, out: &Path, go_binary: &Path, rounds: usize) {
    let (header, start) = rise_store::read::<State>(
        &fixture_dir.join("anchors/26946852.snap"),
        &risex_state::reducer_version(),
    )
    .expect("snapshot");
    let blocks = update::blocks(fixture_dir, header.block + 1, header.block + 100);
    let liq = Liq::load(&pop::read(&out.join("pop-anchor.jsonl")), header.block);
    let mut go = Go::spawn_update(
        go_binary,
        &out.join("pop-anchor.jsonl"),
        &out.join("blocks.jsonl"),
    );
    let ended = update::run(&start, &liq, &mut go, &blocks, rounds);
    update::agree(&ended);
    let dump = out.join("go-end.jsonl");
    go.ask(&format!("dump {}", dump.display()));
    update::agree_go(&ended, &dump);
    for item in go.ask("skipped").split_whitespace() {
        let (key, n) = item.rsplit_once('=').expect("count");
        let topic = key.split('_').next().unwrap_or("");
        let name = topic
            .strip_prefix("0x")
            .and_then(|h| h.parse::<alloy_primitives::B256>().ok())
            .and_then(|t| risex_abi::event_name(&t));
        println!(
            "SKIPPED by Go before the timer: {n} logs of {} ({})",
            name.unwrap_or("an event this indexer does not name"),
            key.split_once('_').map_or("", |x| x.1)
        );
    }
    println!("MEMORY go state after the blocks: {}", go.ask("mem"));
    println!(
        "MEMORY go managers' state alone at the anchor (no blocks, no snapshot bytes): {}",
        go.ask("memstate")
    );
}

/// `mem ours|liquidator <scale>`: what a program's state for the population costs in resident memory.
fn mem(fixture_dir: &Path, out: &Path, go_binary: &Path, program: &str, k: u32) {
    let before = rss();
    match program {
        "ours" => {
            let held = live();
            let (_, base) = rise_store::read::<State>(
                &fixture_dir.join("anchors/26946852.snap"),
                &risex_state::reducer_version(),
            )
            .expect("snapshot");
            let state = pop::scaled(&base, k);
            drop(base);
            black_box(&state);
            println!(
                "MEMORY this indexer {k}x: {:.1} MiB live heap (the state alone), resident above the process's start {} MiB",
                live().saturating_sub(held) as f64 / 1048576.0,
                (rss() - before) / 1024
            );
        }
        "go-update" => {
            // The update server's managers (with the order book, registry and empty positions), restored from the
            // scaled population; the blocks and the snapshot bytes are let go before the heap is read.
            // Meaningful at 1x only: the Go account registry is a dense slice by user id and the copies' ids start
            // at 2^26, so at 4x and 16x the heap is the registry's (4.5 and 21 GiB), not the state's.
            let mut go = Go::spawn_update(
                go_binary,
                &out.join(format!("pop-x{k}.jsonl")),
                &out.join("blocks.jsonl"),
            );
            println!(
                "MEMORY go managers {k}x: {} (heap in use after a collection, KiB)",
                go.ask("memstate")
            );
        }
        "go" => {
            let mut go = Go::spawn(
                go_binary,
                &out.join(format!("pop-x{k}.jsonl")),
                &out.join("tx.json"),
            );
            println!(
                "MEMORY go {k}x: {} (heap in use after a collection, resident size, KiB; the process's start is about 12 MiB)",
                go.ask("mem")
            );
        }
        _ => {
            let held = live();
            let recs = pop::read(&out.join(format!("pop-x{k}.jsonl")));
            let before = rss();
            let liq = Liq::load(&recs, 0);
            drop(recs);
            black_box(&liq);
            println!(
                "MEMORY liquidator {k}x: {:.1} MiB live heap (its three worlds), resident above the loaded population {} MiB",
                live().saturating_sub(held) as f64 / 1048576.0,
                (rss() - before) / 1024
            );
        }
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let path = |i: usize, name: &str| {
        PathBuf::from(args.get(i).unwrap_or_else(|| panic!("missing {name}")))
    };
    match args.get(1).map(String::as_str) {
        Some("export") => export(&path(2, "fixture dir"), &path(3, "output dir")),
        Some("update") => update(
            &path(2, "fixture dir"),
            &path(3, "export dir"),
            &path(4, "go test binary"),
            args.get(5).map_or(200, |n| n.parse().expect("rounds")),
        ),
        Some("trace") => {
            let (fx, out) = (path(2, "fixture dir"), path(3, "export dir"));
            let (header, start) = rise_store::read::<State>(
                &fx.join("anchors/26946852.snap"),
                &risex_state::reducer_version(),
            )
            .expect("snapshot");
            let blocks = update::blocks(&fx, header.block + 1, header.block + 100);
            let liq = Liq::load(&pop::read(&out.join("pop-anchor.jsonl")), header.block);
            let mut go = Go::spawn_update(
                &path(4, "go test binary"),
                &out.join("pop-anchor.jsonl"),
                &out.join("blocks.jsonl"),
            );
            let user: u32 = args[5].parse().expect("user");
            let owner = start
                .accounts()
                .find(|(u, _)| *u == user)
                .expect("user")
                .1
                .to_string()
                .to_lowercase();
            trace::taken_sim(&start, &blocks);
            trace::run(
                &start,
                &liq,
                &mut go,
                &blocks,
                user,
                args[6].parse().expect("market"),
                &owner,
            );
        }
        Some("mem") => mem(
            &path(2, "fixture dir"),
            &path(3, "export dir"),
            &path(4, "go test binary"),
            &args[5],
            args[6].parse().expect("scale"),
        ),
        Some("run") => {
            let rounds = args.get(5).map_or(200, |n| n.parse().expect("rounds"));
            run(
                &path(2, "fixture dir"),
                &path(3, "export dir"),
                &path(4, "go test binary"),
                rounds,
            );
        }
        _ => eprintln!(
            "usage: detect-bench export <fixture> <out> | run <fixture> <out> <go test binary> [rounds]"
        ),
    }
}
