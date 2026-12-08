//! The off-thread half: the TVL and the one the buckets stand on, and the intent to sync once they are far apart.

use alloy::{
    primitives::{Address, B256, Bytes, U256, U512, keccak256},
    sol_types::SolCall,
};
use rise_plugin::{At, Effects, Frame, Intent, Worker};

use crate::extract::LimitsRecord;

alloy::sol! {
    function sync();
}

/// How many blocks after the one whose time found the TVL moved an intent for it is still worth sending.
pub const DEADLINE_BLOCKS: u64 = 600;

/// The key of the intent to sync the limits derived from `derived`: keccak256 of `abi.encode(uint256 derived)`. The
/// executor drops a key in flight until its deadline, so there is one intent for each derived TVL until a sync moves
/// it (a sync gives the next derived TVL, and with it a new key), and the worker raises it again after its deadline.
pub fn derived_key(derived: U256) -> B256 {
    keccak256(derived.to_be_bytes::<32>())
}

/// Whether `tvl` differs from `derived` by more than `move_bps` basis points of `derived`: the difference times 10,000
/// is more than `move_bps` times `derived`, exactly, in integers. A move of exactly `move_bps` is not more. A derived
/// TVL of zero is moved by any TVL above zero.
pub fn moved(tvl: U256, derived: U256, move_bps: u32) -> bool {
    let apart = U512::from(tvl.abs_diff(derived)) * U512::from(10_000_u32);
    apart > U512::from(derived) * U512::from(move_bps)
}

/// The TVLs, and the intent raised for the derived one.
#[derive(Debug)]
pub struct LimitsWorker {
    move_bps: u32,
    /// The contract to call, as the records say.
    to: Address,
    /// The latest block. 0 until the first `Time`: nothing is due before then.
    block: u64,
    tvl: U256,
    /// What the buckets were derived from; `None` when unknown, and then nothing is due.
    derived: Option<U256>,
    /// The deadline block of the intent raised for `derived`, if one was.
    raised: Option<u64>,
}

impl LimitsWorker {
    /// A worker that wants a sync once the TVL has moved more than `move_bps` basis points.
    pub const fn new(move_bps: u32) -> Self {
        Self {
            move_bps,
            to: Address::ZERO,
            block: 0,
            tvl: U256::ZERO,
            derived: None,
            raised: None,
        }
    }

    /// The intent to sync, if the TVL has moved too far from the one the buckets stand on, dated by the latest block.
    fn due(&self) -> Option<Intent> {
        let derived = self.derived?;
        (self.block != 0 && moved(self.tvl, derived, self.move_bps)).then(|| Intent {
            key: derived_key(derived),
            to: self.to,
            data: Bytes::from(syncCall {}.abi_encode()),
            deadline_block: self.block.saturating_add(DEADLINE_BLOCKS),
            priority: 0,
        })
    }
}

impl Worker for LimitsWorker {
    type Record = LimitsRecord;
    /// A keeper writes no rows: what it asks for is the intents.
    type Output = ();

    fn on(&mut self, frame: Frame<LimitsRecord>, fx: &mut Effects<()>) {
        match frame {
            Frame::Record(record) => {
                self.to = record.keeper;
                self.tvl = record.tvl;
                // A sync moves the derived TVL, and the next one is a new wish. The same one said again is not.
                if self.derived != record.derived {
                    self.derived = record.derived;
                    self.raised = None;
                }
            }
            Frame::Time { block, .. } => {
                self.block = block;
                // Raised again once its deadline passed unsynced: that is when the executor sends a key again.
                if self.raised.is_none_or(|deadline| block > deadline)
                    && let Some(intent) = self.due()
                {
                    self.raised = Some(intent.deadline_block);
                    fx.intents.push(intent);
                }
            }
            // Everything is told again after a reset, the time included (the host ends a rebuild with the last
            // `Time`): a rebuilt worker is a fresh one.
            Frame::Reset => *self = Self::new(self.move_bps),
            // The doubt is the host's, and an intent is dry-run: it is a wish whoever sends it checks again.
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// An intent that was dropped on the way (a full queue) is raised again: what is due at the last time.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.intents.extend(self.due());
    }
}
