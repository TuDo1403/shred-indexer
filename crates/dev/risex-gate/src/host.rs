use std::hint::black_box;

use rise_engine::host::{Host, HostOptions, HostReport, Hosted, Slot, SlotOptions};
use rise_plugin::{At, Dapp, Partition};
use rise_source::Block;
use risex_dapp::Risex;
use risex_delist::Delist;
use risex_drift::Drift;
use risex_funding::Funding;
use risex_limits::Limits;
use risex_risk::Risk;
use risex_stale::Stale;
use risex_state::state::State;

use super::{blocks, start_state};

/// How many transactions the host notes before it flushes: the default monitor's `--monitor-batch`.
const BATCH: usize = 32;

/// A slot of one worker with room for the whole pass in its queues, as the binary gives a keeper.
const fn one_worker() -> SlotOptions {
    SlotOptions {
        workers: 1,
        queue: 1_024,
        worker_queue: 1_024,
        out: None,
        hold: None,
        worker_hold: None,
    }
}

/// Case 18: the shred path through the [`Host`], the one the other cases measure in pieces: the reducer's
/// transactions noted for risk at one shard and the five keepers (funding, stale, drift, delist, limits), the
/// extract on this thread, the routing, a direct call for risk (critical, one worker) and a channel hand-off to
/// the thread of each keeper, and the end of the run, which waits for every thread.
///
/// The host is lossless, as a replay's is, so that a keeper's queue that is full waits and nothing is dropped:
/// every thread gets the same frames in every pass, whatever the order the threads run in. The counting allocator
/// counts the whole process, so the keepers' and the consumers' threads are in its counts, and those are not exact
/// (see `DESIGN.md`); Valgrind counts the instructions of the bench thread only, which the threads spawned from it
/// are not part of.
#[allow(
    missing_debug_implementations,
    reason = "it holds the host, which holds plugins that need not be Debug"
)]
pub struct HostPass {
    dapp: Risex,
    host: Option<Host<Risex>>,
    blocks: Vec<Block>,
    /// What the host did, once [`HostPass::run`] has ended it.
    pub report: Option<HostReport>,
}

impl HostPass {
    /// The host started on the fixture's start state, as a run starts it; the threads are up and have the start's
    /// full sets, which the pass is not charged for.
    pub fn new() -> Self {
        let hosted: Vec<Box<dyn Hosted<Risex>>> = vec![
            Box::new(Slot::<Risex, _>::new(
                Risk::new(1, true),
                SlotOptions {
                    queue: 1_024,
                    worker_queue: 65_536,
                    ..one_worker()
                },
            )),
            Box::new(Slot::<Risex, _>::new(Funding::default(), one_worker())),
            Box::new(Slot::<Risex, _>::new(
                Stale::from_options(None).expect("the default option is valid"),
                one_worker(),
            )),
            Box::new(Slot::<Risex, _>::new(
                Drift::from_options(None).expect("the default option is valid"),
                one_worker(),
            )),
            Box::new(Slot::<Risex, _>::new(
                Delist::from_options(None).expect("the default option is valid"),
                one_worker(),
            )),
            Box::new(Slot::<Risex, _>::new(
                Limits::from_options(None).expect("the default option is valid"),
                one_worker(),
            )),
        ];
        let mut dapp = <Risex as Dapp>::new(start_state());
        let mut host = Host::start(
            hosted,
            &HostOptions {
                batch: BATCH,
                effects: None,
                block: 0,
                lossless: true,
                partition: Partition::default(),
            },
            &mut dapp,
        )
        .expect("the plugins start on the fixture's state");
        // A probe is answered once the keeper's thread has taken everything sent before it, the start's batch
        // included: the pass starts when no thread is still at it, which the allocation count would catch.
        host.probe::<Funding, _>(|_| ());
        host.probe::<Stale, _>(|_| ());
        host.probe::<Drift, _>(|_| ());
        host.probe::<Delist, _>(|_| ());
        host.probe::<Limits, _>(|_| ());
        Self {
            dapp,
            host: Some(host),
            blocks: blocks(),
            report: None,
        }
    }

    /// The state the pass applies to, which ends as the fixture's end state.
    pub fn state(&self) -> &State {
        self.dapp.state()
    }

    /// One pass, once: what a replay does for each block (see `rise-engine`'s `replay`), then the end of the run.
    pub fn run(&mut self) {
        let mut host = self.host.take().expect("a pass runs once");
        for block in &self.blocks {
            self.dapp.begin_block(block.number, block.timestamp);
            for tx in &block.txs {
                host.before_tx(&self.dapp, block.number);
                let errors = self
                    .dapp
                    .apply(block.number, block.timestamp, tx, None)
                    .errors;
                let at = At {
                    block: block.number,
                    tx: tx.tx_index,
                };
                host.note_tx(&mut self.dapp, tx, errors > 0, at, None);
            }
            host.flush(&self.dapp);
            let at = At {
                block: block.number,
                tx: 0,
            };
            host.time_moved(&self.dapp, at, block.timestamp);
            host.sealed(&self.dapp, block.number);
        }
        self.report = Some(black_box(host.finish()));
    }
}

impl Default for HostPass {
    fn default() -> Self {
        Self::new()
    }
}
