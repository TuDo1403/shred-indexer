//! Load for the account history service (`docs/audit/2026-11-account-history.md`): `requests` requests of one
//! kind at a fixed concurrency over raw sockets, and the latency of each.
//!
//! `api_load <addr> <kind> <concurrency> <requests> <seed> <users.json> <hashes.json> [seconds]` where `kind` is
//! `recent` (an account's newest page), `deep` (a page at a random position of its timeline: a cold segment),
//! `tx` (a transaction by hash) or `state` (an account's state at a random block, a third of them after a
//! transaction). With `seconds`, requests go on until that time is up and `requests` only sizes the first batch
//! of targets (more are drawn as needed). Prints one JSON line: percentiles in milliseconds, statuses, bytes, requests a second.
#![allow(clippy::unwrap_used, clippy::print_stdout, missing_docs)]

use std::{
    sync::{Arc, Mutex},
    time::Instant,
};

use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpStream,
    sync::Semaphore,
};

struct Rng(u64);

impl Rng {
    const fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
}

/// The first and last block the proof data covers.
const FIRST: u64 = 26_996_811;
const SEALED_LAST: u64 = 27_065_179;
const STATE_FIRST: u64 = 27_032_810;
const HEAD: u64 = 27_065_797;

fn targets(kind: &str, n: usize, seed: u64, users: &Value, hashes: &Value) -> Vec<String> {
    let mut rng = Rng(seed.max(1));
    let accounts: Vec<u64> = users["busiest"]
        .as_array()
        .unwrap()
        .iter()
        .chain(users["random"].as_array().unwrap())
        .map(|u| u["user"].as_u64().unwrap())
        .collect();
    let random: Vec<u64> = users["random"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["user"].as_u64().unwrap())
        .collect();
    let present = hashes["present"].as_array().unwrap();
    (0..n)
        .map(|_| match kind {
            "recent" => format!(
                "/v1/accounts/{}/txs?limit=50",
                accounts[(rng.next() % accounts.len() as u64) as usize]
            ),
            "deep" => format!(
                "/v1/accounts/{}/txs?limit=50&cursor={}:0",
                accounts[(rng.next() % accounts.len() as u64) as usize],
                FIRST + rng.next() % (SEALED_LAST - FIRST)
            ),
            "tx" => format!(
                "/v1/txs/{}",
                present[(rng.next() % present.len() as u64) as usize]["hash"]
                    .as_str()
                    .unwrap()
            ),
            "state" => {
                let user = random[(rng.next() % random.len() as u64) as usize];
                let block = STATE_FIRST + rng.next() % (HEAD - STATE_FIRST);
                let tx = if rng.next().is_multiple_of(3) {
                    format!("&tx={}", rng.next() % 100)
                } else {
                    String::new()
                };
                format!("/v1/state/accounts/{user}?block={block}{tx}")
            }
            other => panic!("unknown kind {other}"),
        })
        .collect()
}

async fn once(addr: &str, target: &str) -> (u16, usize, f64) {
    let began = Instant::now();
    let mut conn = TcpStream::connect(addr).await.unwrap();
    conn.write_all(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut answer = Vec::new();
    conn.read_to_end(&mut answer).await.unwrap();
    let status = std::str::from_utf8(&answer[..12.min(answer.len())])
        .ok()
        .and_then(|s| s.split(' ').nth(1))
        .and_then(|c| c.parse().ok())
        .unwrap_or(0);
    (
        status,
        answer.len(),
        began.elapsed().as_secs_f64() * 1_000.0,
    )
}

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let (addr, kind, concurrency, n, seed) = (
        a[0].clone(),
        a[1].clone(),
        a[2].parse::<usize>().unwrap(),
        a[3].parse::<usize>().unwrap(),
        a[4].parse::<u64>().unwrap(),
    );
    let users: Value = serde_json::from_str(&std::fs::read_to_string(&a[5]).unwrap()).unwrap();
    let hashes: Value = serde_json::from_str(&std::fs::read_to_string(&a[6]).unwrap()).unwrap();
    let seconds: Option<f64> = a.get(7).map(|s| s.parse().unwrap());
    let all: Vec<String> = match seconds {
        // A pool of targets to cycle through for as long as the time lasts.
        Some(_) => targets(&kind, n.max(20_000), seed, &users, &hashes),
        None => targets(&kind, n, seed, &users, &hashes),
    };
    let gate = Arc::new(Semaphore::new(concurrency));
    let done = Arc::new(Mutex::new(Vec::with_capacity(n)));
    let began = Instant::now();
    let mut tasks = Vec::new();
    let mut sent = 0usize;
    for target in all.iter().cycle() {
        if seconds.map_or(sent == n, |s| began.elapsed().as_secs_f64() >= s) {
            break;
        }
        sent += 1;
        let target = target.clone();
        let permit = Arc::clone(&gate).acquire_owned().await.unwrap();
        let (addr, done) = (addr.clone(), Arc::clone(&done));
        tasks.push(tokio::spawn(async move {
            let result = once(&addr, &target).await;
            done.lock().unwrap().push(result);
            drop(permit);
        }));
    }
    for t in tasks {
        t.await.unwrap();
    }
    let wall = began.elapsed().as_secs_f64();
    let results = done.lock().unwrap().clone();
    let mut ms: Vec<f64> = results.iter().map(|r| r.2).collect();
    ms.sort_by(f64::total_cmp);
    let pick = |q: f64| ms[((ms.len() as f64 * q) as usize).min(ms.len() - 1)];
    let mut statuses = std::collections::BTreeMap::new();
    for r in &results {
        *statuses.entry(r.0.to_string()).or_insert(0u64) += 1;
    }
    println!(
        "{}",
        json!({
            "kind": kind, "concurrency": concurrency, "requests": sent,
            "p50_ms": pick(0.5), "p90_ms": pick(0.9), "p99_ms": pick(0.99), "max_ms": ms[ms.len() - 1],
            "statuses": statuses, "bytes": results.iter().map(|r| r.1 as u64).sum::<u64>(),
            "seconds": wall, "rps": sent as f64 / wall,
        })
    );
}
