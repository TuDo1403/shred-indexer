//! The cache of decoded sealed segments, bounded in bytes.
//!
//! Opening a sealed segment decompresses all of it (one zstd frame, 75 to 80 ms) and decodes its blocks; a
//! page of an account's history reads a few transactions out of each segment it touches, so what is kept is
//! the whole decoded segment, and the least recently used ones leave when the bytes are over the budget.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
};

use risex_log::LoggedBlock;

/// A segment's blocks, as the log holds them.
pub type Blocks = Arc<Vec<LoggedBlock>>;

/// A segment is named by the range its file holds.
pub type Key = (u64, u64);

#[derive(Debug)]
struct Entry {
    blocks: Blocks,
    bytes: u64,
    used: u64,
}

#[derive(Debug, Default)]
struct Inner {
    entries: HashMap<Key, Entry>,
    bytes: u64,
    clock: u64,
}

/// Decoded segments, least recently used out, never holding more than its budget.
#[derive(Debug)]
pub struct SegmentCache {
    budget: u64,
    inner: Mutex<Inner>,
}

impl SegmentCache {
    /// A cache that holds at most `budget` bytes of decoded blocks.
    pub fn new(budget: u64) -> Self {
        Self {
            budget,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// The segment, if held; it counts as used now.
    pub fn get(&self, key: Key) -> Option<Blocks> {
        let mut inner = self.inner.lock().ok()?;
        inner.clock += 1;
        let clock = inner.clock;
        let entry = inner.entries.get_mut(&key)?;
        entry.used = clock;
        Some(Arc::clone(&entry.blocks))
    }

    /// Whether the segment is held, without counting as a use.
    pub fn contains(&self, key: Key) -> bool {
        self.inner
            .lock()
            .is_ok_and(|inner| inner.entries.contains_key(&key))
    }

    /// Keeps `blocks` of `bytes`, and drops the least recently used until the budget holds. A segment larger
    /// than the whole budget is not kept: the caller has it for the request that decoded it.
    pub fn insert(&self, key: Key, blocks: Blocks, bytes: u64) {
        if bytes > self.budget {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        inner.clock += 1;
        let used = inner.clock;
        if let Some(old) = inner.entries.insert(
            key,
            Entry {
                blocks,
                bytes,
                used,
            },
        ) {
            inner.bytes -= old.bytes;
        }
        inner.bytes += bytes;
        while inner.bytes > self.budget {
            let Some(oldest) = inner
                .entries
                .iter()
                .min_by_key(|(_, e)| e.used)
                .map(|(k, _)| *k)
            else {
                break;
            };
            if let Some(gone) = inner.entries.remove(&oldest) {
                inner.bytes -= gone.bytes;
            }
        }
    }

    /// Bytes held now, and segments held.
    pub fn held(&self) -> (u64, usize) {
        self.inner
            .lock()
            .map_or((0, 0), |inner| (inner.bytes, inner.entries.len()))
    }
}

/// What a decoded segment costs in memory: its logs' bytes plus a fixed cost per level, which is the size of
/// the structures that hold them. An estimate, always at least the data itself.
pub fn size_of(blocks: &[LoggedBlock]) -> u64 {
    blocks
        .iter()
        .map(|b| {
            64 + b
                .txs
                .iter()
                .map(|t| {
                    96 + t
                        .logs
                        .iter()
                        .map(|l| 96 + 32 * l.topics.len() as u64 + l.data.len() as u64)
                        .sum::<u64>()
                })
                .sum::<u64>()
        })
        .sum()
}
