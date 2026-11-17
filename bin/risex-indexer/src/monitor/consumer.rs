//! The monitor's consumer: what takes the queue's messages, writes one JSON line per change and counts.

use super::Message;
use risex_views::{At, Change};
use serde::Serialize;
use std::{
    io::Write,
    sync::{Mutex, mpsc::Receiver},
};

/// What the consumer counted.
#[derive(Debug, Default, Serialize)]
pub struct ConsumerReport {
    /// Messages taken.
    pub messages: u64,
    /// Changes in them.
    pub changes: u64,
    /// Of the messages, the full sets.
    pub fulls: u64,
}

/// The consumer: one JSON line per change, and counts.
pub(super) fn consume(
    taken: &Receiver<Message>,
    mut out: Option<std::io::BufWriter<std::fs::File>>,
    hold: Option<&Mutex<()>>,
) -> ConsumerReport {
    let mut report = ConsumerReport::default();
    let mut suspect = None;
    while let Ok(message) = taken.recv() {
        // Held by a test while it wants the queue to fill.
        drop(hold.map(Mutex::lock));
        report.messages += 1;
        let now = match &message {
            Message::Changes { suspect, .. } | Message::Full { suspect, .. } => *suspect,
        };
        let doubt = (now != suspect).then(|| {
            serde_json::json!({ "suspect": now.map(|at| serde_json::json!({ "block": at.block, "tx": at.tx })) })
        });
        suspect = now;
        let lines = match &message {
            Message::Changes {
                shard, at, changes, ..
            } => {
                report.changes += changes.len() as u64;
                changes
                    .iter()
                    .map(|change| change_line(*shard, *at, change))
                    .collect::<Vec<_>>()
            }
            Message::Full {
                shard, at, units, ..
            } => {
                report.fulls += 1;
                units
                    .iter()
                    .map(|(user, market, verdict)| {
                        serde_json::json!({
                            "full": true, "shard": shard, "block": at.block, "tx": at.tx, "user": user,
                            "market": market, "verdict": format!("{verdict:?}"),
                        })
                    })
                    .collect()
            }
        };
        if let Some(out) = out.as_mut() {
            for line in doubt.into_iter().chain(lines) {
                let _ = writeln!(out, "{line}");
            }
        }
    }
    if let Some(mut out) = out {
        let _ = out.flush();
    }
    report
}

fn change_line(shard: usize, at: At, change: &Change) -> serde_json::Value {
    serde_json::json!({
        "shard": shard, "block": at.block, "tx": at.tx, "user": change.user,
        "address": change.address.to_string(), "market": change.market,
        "verdict": format!("{:?}", change.verdict),
        "balance": change.balance.map(|v| v.to_string()), "margin": change.margin.map(|v| v.to_string()),
    })
}
