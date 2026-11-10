//! Decode coverage over a range of blocks.
//!
//! Every log lands in exactly one of three buckets: decoded, undecodable although its emitter is one of
//! ours, or emitted by a contract we do not track. Only the second is a failure: it means a tracked
//! contract emits something the embedded ABI does not describe, which is how a contract upgrade shows up.

use std::{collections::BTreeMap, fmt};

use alloy::primitives::{Address, B256};
use risex_abi::{decode, event_name};
use risex_source::Block;

use crate::config::Emitters;

/// A log from a tracked contract that did not decode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Undecodable {
    /// Block of the log.
    pub block: u64,
    /// Transaction index within the block.
    pub tx_index: u32,
    /// Configured name of the emitting contract.
    pub emitter: String,
    /// The log's topic0, or `None` for a log without topics.
    pub topic0: Option<B256>,
    /// The decoder's complaint.
    pub reason: String,
}

/// Running totals of a scan.
#[derive(Debug, Default)]
pub struct Report {
    /// Decoded logs by (emitter name, event name).
    pub decoded: BTreeMap<(String, &'static str), u64>,
    /// Logs from tracked contracts that failed to decode.
    pub undecodable: Vec<Undecodable>,
    /// Logs from untracked contracts by (address, topic0).
    pub unconfigured: BTreeMap<(Address, Option<B256>), u64>,
}

impl Report {
    /// True when every log from a tracked contract decoded.
    pub const fn ok(&self) -> bool {
        self.undecodable.is_empty()
    }
}

/// Sorts every log of `block` into `report`.
pub fn scan_block(block: &Block, emitters: &Emitters, report: &mut Report) {
    for tx in &block.txs {
        for log in &tx.logs {
            let topic0 = log.topics().first().copied();
            let Some(emitter) = emitters.name(&log.address) else {
                *report
                    .unconfigured
                    .entry((log.address, topic0))
                    .or_default() += 1;
                continue;
            };
            match decode(log) {
                // `decode` succeeded, so the log has a topic0 and that topic0 has a name.
                Ok(_) => {
                    let name = topic0.as_ref().and_then(event_name).unwrap_or("?");
                    *report
                        .decoded
                        .entry((emitter.to_owned(), name))
                        .or_default() += 1;
                }
                Err(e) => report.undecodable.push(Undecodable {
                    block: block.number,
                    tx_index: tx.tx_index,
                    emitter: emitter.to_owned(),
                    topic0,
                    reason: e.to_string(),
                }),
            }
        }
    }
}

impl fmt::Display for Report {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let decoded: u64 = self.decoded.values().sum();
        let unconfigured: u64 = self.unconfigured.values().sum();
        writeln!(f, "decoded {decoded}")?;
        for ((emitter, event), n) in &self.decoded {
            writeln!(f, "  {emitter:<20} {event:<34} {n}")?;
        }
        writeln!(f, "unconfigured emitters {unconfigured}")?;
        for ((address, topic0), n) in &self.unconfigured {
            // A name here means an untracked contract emits an event we know: it probably belongs in the config.
            let known = topic0.as_ref().and_then(event_name).unwrap_or("-");
            let topic0 = topic0.map_or_else(|| "none".to_owned(), |t| t.to_string());
            writeln!(f, "  {address} {topic0} {known:<28} {n}")?;
        }
        writeln!(f, "undecodable {}", self.undecodable.len())?;
        for u in &self.undecodable {
            let topic0 = u
                .topic0
                .map_or_else(|| "none".to_owned(), |t| t.to_string());
            writeln!(
                f,
                "  block {} tx {} {} {topic0}: {}",
                u.block, u.tx_index, u.emitter, u.reason
            )?;
        }
        Ok(())
    }
}
