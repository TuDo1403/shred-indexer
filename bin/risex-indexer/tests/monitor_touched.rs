//! Which accounts the transactions of a recorded stretch touch, and how big they are: the numbers that decide
//! what each way of making the monitor's fold cheaper can save (`docs/audit/2026-11-monitor-loop-cost.md`).
//! Applies the log with reporting on and no monitor, so it measures what is touched, not what it costs.
//! Needs a log; ignored otherwise.
//!
//! `RISEX_MONITOR_LOG=<dir> RISEX_MONITOR_FROM=<anchor block> RISEX_MONITOR_TO=<last block>
//! cargo test --release -p risex-indexer --test monitor_touched -- --ignored --nocapture`
#![allow(clippy::unwrap_used, missing_docs)]

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
};

use risex_state::{state::State, touched::Touched};

fn env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

/// What one account has in the books: resting orders and pending fills, over every market.
fn size_of(state: &State, user: u32) -> (usize, usize) {
    let (mut orders, mut pending) = (0, 0);
    for (_, book) in state.books() {
        orders += book.user_orders(user).count();
        if book.has_orders(user) {
            pending += book.projected_chunks(user).map_or(0, |chunks| chunks.len());
        }
    }
    (orders, pending)
}

fn median_and_max(values: &mut [usize]) -> (usize, usize) {
    values.sort_unstable();
    (
        values.get(values.len() / 2).copied().unwrap_or(0),
        values.last().copied().unwrap_or(0),
    )
}

/// The transactions of every block, with the users each touched (once each, as the publisher folds them).
fn stream(
    dir: &std::path::Path,
    state: &mut State,
    from: u64,
    to: u64,
    mut each: impl FnMut(&mut State, u64, usize, &[u32]),
) {
    state.report_touched(true);
    let reader = risex_log::Reader::open(dir).unwrap();
    let mut touched = Touched::default();
    let mut users = Vec::new();
    for block in reader.blocks(from + 1, to) {
        let block = block.unwrap().to_block();
        state.begin_block(block.timestamp);
        for (at, tx) in block.txs.iter().enumerate() {
            state.apply_tx(&tx.logs);
            state.opened_markets();
            state.take_inexact();
            state.take_touched_into(&mut touched);
            users.clear();
            users.extend_from_slice(&touched.users);
            users.sort_unstable();
            users.dedup();
            each(state, block.number, at, &users);
        }
    }
}

#[test]
#[ignore = "needs RISEX_MONITOR_LOG, a recorded event log"]
#[expect(
    clippy::too_many_lines,
    reason = "two passes over the log and their report"
)]
fn the_accounts_a_stretch_touches() {
    let (Some(dir), Some(from), Some(to)) = (
        env("RISEX_MONITOR_LOG"),
        env("RISEX_MONITOR_FROM"),
        env("RISEX_MONITOR_TO"),
    ) else {
        eprintln!("RISEX_MONITOR_LOG, _FROM and _TO are not set: nothing measured");
        return;
    };
    let (dir, from, to) = (
        PathBuf::from(dir),
        from.parse::<u64>().unwrap(),
        to.parse::<u64>().unwrap(),
    );
    let history = risex_history::History::open(&dir).unwrap();

    // Pass 1: counts. Windows never span a block, as a batch must not.
    let mut state = history.state_at(from, None).unwrap().state;
    let mut per_user: HashMap<u32, u64> = HashMap::new();
    let (mut txs, mut records) = (0u64, 0u64);
    let mut blocks: BTreeMap<u64, (u64, HashSet<u32>)> = BTreeMap::new();
    // (window size) -> (records, distinct records)
    let mut windows: BTreeMap<usize, (u64, u64)> =
        [10, 50].into_iter().map(|w| (w, (0, 0))).collect();
    let mut window_users: BTreeMap<usize, HashSet<u32>> =
        windows.keys().map(|&w| (w, HashSet::new())).collect();
    let (mut zero_touch, mut max_touch) = (0u64, 0usize);
    stream(&dir, &mut state, from, to, |_, block, at, users| {
        txs += 1;
        records += users.len() as u64;
        zero_touch += u64::from(users.is_empty());
        max_touch = max_touch.max(users.len());
        for &user in users {
            *per_user.entry(user).or_default() += 1;
        }
        let entry = blocks.entry(block).or_default();
        entry.0 += users.len() as u64;
        entry.1.extend(users);
        for (&size, (total, distinct)) in &mut windows {
            let set = window_users.get_mut(&size).unwrap();
            if at % size == 0 {
                *distinct += set.len() as u64;
                set.clear();
            }
            *total += users.len() as u64;
            set.extend(users);
        }
    });
    for (&size, (_, distinct)) in &mut windows {
        // The last window of the stretch.
        *distinct += window_users[&size].len() as u64;
    }
    let (block_records, block_distinct): (u64, u64) =
        blocks.values().fold((0, 0), |(a, b), (records, set)| {
            (a + records, b + set.len() as u64)
        });
    let mut ranked: Vec<(u32, u64)> = per_user.iter().map(|(&u, &n)| (u, n)).collect();
    ranked.sort_unstable_by_key(|&(user, n)| (std::cmp::Reverse(n), user));
    let share = |n: usize| {
        ranked.iter().take(n).map(|&(_, c)| c).sum::<u64>() as f64 / records.max(1) as f64
    };

    // Pass 2: the busiest accounts' size at each touch.
    let top: HashSet<u32> = ranked.iter().take(50).map(|&(user, _)| user).collect();
    let top20: HashSet<u32> = ranked.iter().take(20).map(|&(user, _)| user).collect();
    let mut state = history.state_at(from, None).unwrap().state;
    let (mut orders50, mut pending50, mut orders20, mut pending20) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let (mut fold_plain, mut fold_pending) = (Vec::new(), Vec::new());
    let mut all_orders = Vec::new();
    let mut all_pending = Vec::new();
    let mut seen = 0u64;
    stream(&dir, &mut state, from, to, |state, _, _, users| {
        for &user in users {
            if top.contains(&user) {
                let (orders, pending) = size_of(state, user);
                // What the fold of this account costs now, by whether it has pending fills.
                let began = std::time::Instant::now();
                std::hint::black_box(risex_views::record(state, user));
                let ns = began.elapsed().as_nanos() as usize;
                if pending > 0 {
                    fold_pending.push(ns);
                } else {
                    fold_plain.push(ns);
                }
                orders50.push(orders);
                pending50.push(pending);
                if top20.contains(&user) {
                    orders20.push(orders);
                    pending20.push(pending);
                }
            } else {
                // Every 64th record of the rest, as a reference.
                seen += 1;
                if seen.is_multiple_of(64) {
                    let (orders, pending) = size_of(state, user);
                    all_orders.push(orders);
                    all_pending.push(pending);
                }
            }
        }
    });
    let size = |values: &mut Vec<usize>| {
        let (median, max) = median_and_max(values);
        serde_json::json!({ "median": median, "max": max, "n": values.len() })
    };
    println!(
        "{}",
        serde_json::json!({
            "from": from, "to": to, "transactions": txs, "records": records,
            "records_per_tx": records as f64 / txs as f64, "transactions_touching_nobody": zero_touch,
            "most_users_one_tx": max_touch, "distinct_users": ranked.len(),
            "blocks": blocks.len(), "records_per_block": block_records as f64 / blocks.len() as f64,
            "distinct_per_block": block_distinct as f64 / blocks.len() as f64,
            "window_10": { "records": windows[&10].0, "distinct": windows[&10].1 },
            "window_50": { "records": windows[&50].0, "distinct": windows[&50].1 },
            "share_top10": share(10), "share_top20": share(20), "share_top50": share(50),
            "top50_touches": ranked.iter().take(50).map(|&(_, n)| n).collect::<Vec<_>>(),
            "record_ns_top50_without_pending": size(&mut fold_plain),
            "record_ns_top50_with_pending": size(&mut fold_pending),
            "touches_with_pending_top50": pending50.iter().filter(|&&n| n > 0).count(),
            "orders_top20": size(&mut orders20), "pending_top20": size(&mut pending20),
            "orders_top50": size(&mut orders50), "pending_top50": size(&mut pending50),
            "orders_others": size(&mut all_orders), "pending_others": size(&mut all_pending),
        })
    );
}
