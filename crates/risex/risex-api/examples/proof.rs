//! Helper of the account history proof (`docs/audit/2026-11-account-history.md`): what the Python driver
//! (`scripts/api-proof.py`) cannot read without the crates.
//!
//! - `proof users <log> <seed>`: the 20 busiest accounts and 180 random ones by transactions in the index,
//!   as JSON with their addresses.
//! - `proof hashes <log> <seed>`: about 2,000 transaction hashes drawn from the log with their positions, and
//!   100 hashes drawn at random that no transaction has.
//! - `proof seal <log> <copy> <first> <last>`: blocks `first..=last` of `log` (its open segment) written as one
//!   sealed segment into `copy`, so that the index can be built over them there. Only `copy` is written.
//! - `proof replay <log> <copy> <first> <last> <hz> [segment]`: blocks `first..=last` of `log` appended to the open segment
//!   of `copy` at `hz` blocks a second (the chain's pace), each append timed (it syncs), the segment sealed at
//!   `segment` blocks (1,000). A stand-in for the indexer's log writer where no live run is possible. Only `copy` is written.
//! - `proof pending <log>`: the addresses that wait in the index's `pend` table, with their entries.
//! - `proof view <snapshot> <user>...`: `risex_views::account_view` of each user over a snapshot, as JSON
//!   lines, read straight from the view's fields.
#![allow(clippy::unwrap_used, clippy::print_stdout, missing_docs)]

use std::{collections::HashMap, path::Path};

use alloy::primitives::Address;
use rise_log::Reader;
use risex_index::{INDEX_DIR, Index, Table};
use serde_json::json;

struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

fn users(log: &Path, seed: u64) {
    let index = Index::open_read_only(&log.join(INDEX_DIR)).unwrap();
    let mut counts: HashMap<u32, u64> = HashMap::new();
    index
        .visit(Table::Acct.name(), |k, _| {
            *counts
                .entry(u32::from_be_bytes([k[0], k[1], k[2], k[3]]))
                .or_default() += 1;
        })
        .unwrap();
    let mut addresses: HashMap<u32, Address> = HashMap::new();
    index
        .visit("addr", |k, v| {
            addresses.insert(
                u32::from_be_bytes([v[0], v[1], v[2], v[3]]),
                Address::from_slice(k),
            );
        })
        .unwrap();
    let mut all: Vec<(u32, u64)> = counts.into_iter().collect();
    all.sort_unstable_by_key(|&(user, n)| (std::cmp::Reverse(n), user));
    let busiest: Vec<_> = all.iter().take(20).copied().collect();
    let mut rest: Vec<_> = all.iter().skip(20).copied().collect();
    rest.sort_unstable();
    let mut rng = Rng(seed.max(1));
    let mut random = Vec::new();
    while random.len() < 180.min(rest.len()) {
        let pick = rest.swap_remove((rng.next() % rest.len() as u64) as usize);
        random.push(pick);
    }
    let row = |&(user, n): &(u32, u64)| json!({"user": user, "txs": n, "address": addresses.get(&user).map(|a| format!("{a:#x}"))});
    println!(
        "{}",
        json!({"busiest": busiest.iter().map(row).collect::<Vec<_>>(), "random": random.iter().map(row).collect::<Vec<_>>(), "accounts": all.len()})
    );
}

fn hashes(log: &Path, seed: u64) {
    let reader = Reader::open(log).unwrap();
    let (first, last) = reader.coverage()[0];
    let mut rng = Rng(seed.max(1));
    let mut out = Vec::new();
    for block in reader.blocks(first, last) {
        let block = block.unwrap();
        for tx in &block.txs {
            // About one in 5,000: a few thousand over the mainnet copy.
            if rng.next().is_multiple_of(5_000) {
                out.push(json!({"block": block.number, "tx": tx.tx_index, "hash": format!("{:#x}", tx.tx_hash)}));
            }
        }
    }
    out.truncate(2_000);
    let absent: Vec<String> = (0..100)
        .map(|_| {
            let bytes: Vec<u8> = (0..4).flat_map(|_| rng.next().to_le_bytes()).collect();
            format!(
                "0x{}",
                bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
            )
        })
        .collect();
    println!("{}", json!({"present": out, "absent": absent}));
}

fn seal(log: &Path, copy: &Path, first: u64, last: u64) {
    let reader = Reader::open(log).unwrap();
    let blocks: Vec<_> = reader.blocks(first, last).map(Result::unwrap).collect();
    let mut tracked: Vec<Address> = blocks
        .iter()
        .flat_map(|b| &b.txs)
        .flat_map(|t| &t.logs)
        .map(|l| l.address)
        .collect();
    tracked.sort_unstable();
    tracked.dedup();
    let meta = rise_log::Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked,
    };
    let path = rise_log::write_segment(copy, &meta, &blocks, 3).unwrap();
    println!("{}", path.display());
}

fn replay(log: &Path, copy: &Path, first: u64, last: u64, hz: f64, segment: usize) {
    let reader = Reader::open(log).unwrap();
    let blocks: Vec<_> = reader.blocks(first, last).map(Result::unwrap).collect();
    let mut tracked: Vec<Address> = blocks
        .iter()
        .flat_map(|b| &b.txs)
        .flat_map(|t| &t.logs)
        .map(|l| l.address)
        .collect();
    tracked.sort_unstable();
    tracked.dedup();
    let meta = rise_log::Meta {
        chain_id: 4153,
        contracts: "v0.1.30".into(),
        tracked,
    };
    let mut open = rise_log::OpenSegment::open(copy, &meta).unwrap();
    let (mut appends, mut seal_ms, mut in_segment) = (Vec::new(), None, 0usize);
    let began = std::time::Instant::now();
    for (i, block) in blocks.iter().enumerate() {
        let due = std::time::Duration::from_secs_f64(i as f64 / hz);
        if let Some(wait) = due.checked_sub(began.elapsed()) {
            std::thread::sleep(wait);
        }
        let t = std::time::Instant::now();
        open.append(block).unwrap();
        appends.push(t.elapsed().as_secs_f64() * 1_000.0);
        in_segment += 1;
        if in_segment == segment {
            let t = std::time::Instant::now();
            open.seal(3).unwrap();
            seal_ms = Some(t.elapsed().as_secs_f64() * 1_000.0);
            open = rise_log::OpenSegment::open(copy, &meta).unwrap();
            in_segment = 0;
        }
    }
    appends.sort_by(f64::total_cmp);
    let q = |f: f64| appends[((appends.len() as f64 * f) as usize).min(appends.len() - 1)];
    println!(
        "{}",
        json!({"appended": blocks.len(), "append_ms": {"p50": q(0.5), "p90": q(0.9), "p99": q(0.99), "max": q(1.0)},
               "seal_ms": seal_ms, "seconds": began.elapsed().as_secs_f64()})
    );
}

fn pending(log: &Path) {
    let index = Index::open_read_only(&log.join(INDEX_DIR)).unwrap();
    let mut per: HashMap<Address, u64> = HashMap::new();
    index
        .visit("pend", |k, _| {
            *per.entry(Address::from_slice(&k[..20])).or_default() += 1
        })
        .unwrap();
    let mut rows: Vec<_> = per.into_iter().collect();
    rows.sort_unstable_by_key(|r| std::cmp::Reverse(r.1));
    println!(
        "{}",
        json!(
            rows.iter()
                .map(|(a, n)| json!({"address": format!("{a:#x}"), "entries": n}))
                .collect::<Vec<_>>()
        )
    );
}

fn view(snapshot: &Path, users: &[u32]) {
    let (header, state) = rise_store::read_compatible::<risex_state::state::State>(
        snapshot,
        &risex_state::reducer_version(),
    )
    .unwrap();
    for &user in users {
        let v = risex_views::account_view(&state, user);
        println!(
            "{}",
            json!({
                "user": user, "block": header.block, "registered": state.account(user).is_some(),
                "stored": v.stored.map(|x| x.to_string()),
                "collateral": v.balances.map(|b| b.collateral.to_string()),
                "cross_balance": v.balances.map(|b| b.cross_balance.to_string()),
                "free_cross": v.balances.map(|b| b.free_cross.to_string()),
                "positions": v.markets.iter().map(|m| json!([m.market, m.position.size.to_string(), m.position.quote.to_string()])).collect::<Vec<_>>(),
            })
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("users") => users(Path::new(&args[1]), args[2].parse().unwrap()),
        Some("hashes") => hashes(Path::new(&args[1]), args[2].parse().unwrap()),
        Some("seal") => seal(
            Path::new(&args[1]),
            Path::new(&args[2]),
            args[3].parse().unwrap(),
            args[4].parse().unwrap(),
        ),
        Some("replay") => replay(
            Path::new(&args[1]),
            Path::new(&args[2]),
            args[3].parse().unwrap(),
            args[4].parse().unwrap(),
            args[5].parse().unwrap(),
            args.get(6).map_or(1_000, |s| s.parse().unwrap()),
        ),
        Some("pending") => pending(Path::new(&args[1])),
        Some("view") => view(
            Path::new(&args[1]),
            &args[2..]
                .iter()
                .map(|u| u.parse().unwrap())
                .collect::<Vec<_>>(),
        ),
        _ => eprintln!("proof users|hashes <log> <seed> | proof view <snapshot> <user>..."),
    }
}
