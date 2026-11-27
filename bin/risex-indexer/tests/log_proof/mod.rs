//! What the proofs of the alert plugins over a recorded log share: the range, a pass that reads the state at every
//! block, and the lines of `alerts.jsonl`.
#![allow(dead_code, clippy::unwrap_used)]

use std::path::Path;

use rise_history::apply_block_with;
use rise_log::Reader;
use rise_plugin::Dapp;
use rise_source::Block;
use risex_dapp::Risex;
use risex_state::state::State;

pub(crate) fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|value| !value.is_empty())
}

/// The range the proofs cover, the one `funding_log.rs` does: 27,052,811 to 27,065,178.
pub(crate) fn range() -> (u64, u64) {
    let from = env("RISEX_ALERTS_FROM").map_or(27_052_811, |n| n.parse().unwrap());
    let to = env("RISEX_ALERTS_TO").map_or(27_065_178, |n| n.parse().unwrap());
    (from, to)
}

/// The state before block `from` and that block's predecessor's timestamp.
pub(crate) fn before(dir: &Path, from: u64) -> (State, u64) {
    let before = risex_dapp::history::open(dir)
        .unwrap()
        .state_at(from - 1, None)
        .unwrap();
    (before.state, before.timestamp)
}

/// The blocks of `from..=to` of the log, as a replay takes them.
pub(crate) fn blocks(dir: &Path, from: u64, to: u64) -> Vec<Block> {
    let reader = Reader::open(dir).unwrap();
    reader
        .blocks(from, to)
        .map(|logged| logged.unwrap().into_block())
        .collect()
}

/// Each of `blocks` applied to `start`, the state before the first, as a replay applies it, and `each` told the block
/// with the state it left: what a plugin sees at the block's time. This reads the state itself, with no host.
pub(crate) fn walk(blocks: &[Block], start: State, mut each: impl FnMut(&Block, &State)) {
    let mut d = Risex::new(start);
    for block in blocks {
        apply_block_with(&mut d, block, None, |d, tx| {
            d.apply(block.number, block.timestamp, tx, None);
        });
        each(block, d.state());
    }
}

/// A line of `alerts.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Change {
    pub(crate) block: u64,
    pub(crate) subject: u64,
    pub(crate) active: bool,
    pub(crate) severity: &'static str,
    /// What the alert measured, as the line prints it.
    pub(crate) value: String,
}

impl Change {
    pub(crate) fn new(
        block: u64,
        subject: u64,
        active: bool,
        severity: &'static str,
        value: i128,
    ) -> Self {
        Self {
            block,
            subject,
            active,
            severity,
            value: value.to_string(),
        }
    }
}

/// The lines of `out/alerts.jsonl` that are alert `name`, in order. A line with no value (an alert cleared by a full
/// set) would fail the comparison, as it should: a replay has none.
pub(crate) fn alerts(out: &Path, name: &str) -> Vec<Change> {
    let text = std::fs::read_to_string(out.join("alerts.jsonl")).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["name"] == name)
        .map(|line| Change {
            block: line["at"]["block"].as_u64().unwrap(),
            subject: line["subject"].as_u64().unwrap(),
            active: line["active"].as_bool().unwrap(),
            severity: match line["severity"].as_str().unwrap() {
                "Page" => "Page",
                "Warn" => "Warn",
                other => panic!("severity {other}"),
            },
            value: line["value"].as_str().unwrap_or("none").to_owned(),
        })
        .collect()
}
