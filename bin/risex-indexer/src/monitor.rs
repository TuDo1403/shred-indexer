//! The liquidatable monitor's settings, and the plugin and the host options they make.

use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use rise_engine::{
    glue::Plugins,
    host::{HostOptions, Hosted, Slot, SlotOptions},
};
use rise_feed::{
    Writer,
    full::{full_path, write_full},
};
use rise_plugin::{FullSet, Partition};
use risex_dapp::Risex;
use risex_risk::{RING_ID, Risk};
use risex_state::state::State;

/// The monitor's full set: every record of the accounts and markets of the state, which a reader that starts late joins
/// the ring from.
#[derive(Debug, Clone, Copy)]
pub struct RiskFull;

impl FullSet<Risex> for RiskFull {
    fn write(
        &self,
        ring: &Path,
        run: u64,
        block: u64,
        state: &State,
        partition: Partition,
    ) -> std::io::Result<()> {
        write_full::<Risex, _>(
            &full_path(ring),
            RING_ID,
            run,
            block,
            &mut Risk::new(1, false),
            state,
            &partition.keys(0, 1),
        )
        .map(|_| ())
    }
}

/// How many messages the consumer's queue holds before a shard drops one: `--monitor-queue`'s default, which `serve`
/// and the replay run with too.
pub const MONITOR_QUEUE: usize = 1_024;

/// How many updates a shard thread's queue holds before the loop drops one and marks the shard behind.
pub const SHARD_QUEUE: usize = 65_536;

/// How many shards a run without `--shards` splits the accounts into, and `serve` without `MONITOR__SHARDS`, and a
/// replay.
pub const DEFAULT_SHARDS: usize = 1;

/// Whether the wake filter is on in a run without `--monitor-no-wake`, in `serve` (which has no such setting) and in a
/// replay.
pub const DEFAULT_WAKE: bool = true;

/// How the monitor runs.
#[derive(Debug, Clone)]
pub struct MonitorOptions {
    /// How many shards the accounts are split into, each a thread; one shard is a direct call on the pending thread.
    pub shards: usize,
    /// Whether a shard re-checks only the accounts a mark move can have changed (the wake filter) and not every holder
    /// of the market that moved (the exact recheck). The units are the same.
    pub wake: bool,
    /// How many messages the consumer's queue holds before a shard drops one.
    pub queue: usize,
    /// How many updates a shard thread's queue holds before the loop drops one and marks it behind.
    pub shard_queue: usize,
    /// Where the consumer writes the changes, one JSON line each.
    pub out: Option<PathBuf>,
    /// How many transactions are noted before the plugin folds the accounts they touched, once each. One folds
    /// after every transaction.
    pub batch: usize,
    /// A test holds this lock to keep the consumer from taking messages, so that its queue fills.
    pub hold: Option<Arc<Mutex<()>>>,
    /// A test holds this lock to keep shard threads from taking updates, so that their queues fill: the one
    /// shard it is for, or every shard when that is `None`.
    pub shard_hold: Option<(Arc<Mutex<()>>, Option<usize>)>,
    /// The feed: the path of the ring file and its size in bytes. Every frame the host hands the shards is also
    /// written there, once, for readers in other processes (`rise-feed`). `None`: no ring, and nothing is paid
    /// for one but a branch per frame.
    pub feed: Option<(PathBuf, u64)>,
}

impl MonitorOptions {
    /// The monitor as the one plugin of a run. A ring that cannot be made is an error here, before any thread
    /// starts, and after it nothing the ring does can fail the run.
    pub fn plugins(&self) -> eyre::Result<Plugins<Risex>> {
        Ok(Plugins {
            hosted: vec![self.slot()?],
            options: HostOptions {
                batch: self.batch,
                effects: None,
                block: 0,
                lossless: false,
                partition: Partition::default(),
            },
        })
    }

    /// The monitor as a plugin the host runs, with its ring if it has one.
    pub fn slot(&self) -> eyre::Result<Box<dyn Hosted<Risex>>> {
        let mut slot = Slot::<Risex, Risk>::new(
            Risk::new(self.shards, self.wake),
            SlotOptions {
                workers: self.shards,
                queue: self.queue,
                worker_queue: self.shard_queue,
                out: self.out.clone(),
                hold: self.hold.clone(),
                worker_hold: self.shard_hold.clone(),
            },
        )
        .with_figures(risex_risk::figures);
        if let Some((path, size)) = &self.feed {
            let ring = Writer::create(path, *size, RING_ID)
                .map_err(|error| eyre::eyre!("creating the feed at {}: {error}", path.display()))?;
            if !ring.prefaulted() {
                tracing::warn!(
                    path = %path.display(),
                    "the ring's pages are not prefaulted: the pending thread takes a page fault at each first store of a lap; Linux 5.14 and later, on memory storage, avoids it"
                );
            }
            slot = slot
                .with_tap(Box::new(ring))
                .with_full_set(Box::new(RiskFull));
        }
        Ok(Box::new(slot))
    }
}
