//! The off-thread half: the users left in each delisted market, and the intents to settle them in batches.

use std::{collections::BTreeMap, num::NonZeroUsize};

use alloy::{
    primitives::{Address, B256, Bytes, keccak256},
    sol_types::SolCall,
};
use rise_plugin::{At, Effects, Frame, Intent, Worker};

use crate::extract::DelistRecord;

alloy::sol! {
    function settleDelisted(uint16 marketId, uint32[] userIds);
}

/// How many blocks after the one an intent was raised in it is still worth sending.
pub const DEADLINE_BLOCKS: u64 = 600;

/// The key of the intent to settle `users` of `market`: keccak256 of `abi.encode(uint16 market, uint32[] users)`. The head
/// is the market's word and the offset of the array (two words), then the array: its length and a word per user.
pub(crate) fn batch_key(market: u16, users: &[u32]) -> B256 {
    let mut bytes = Vec::with_capacity(32 * (3 + users.len()));
    let mut word = |value: u64| {
        bytes.extend_from_slice(&[0; 24]);
        bytes.extend_from_slice(&value.to_be_bytes());
    };
    word(u64::from(market));
    word(0x40);
    word(users.len() as u64);
    for &user in users {
        word(u64::from(user));
    }
    keccak256(bytes)
}

/// What a worker knows of one market.
#[derive(Debug)]
struct Window {
    /// The cross-margin users left to settle, ascending.
    users: Vec<u32>,
    /// The isolated-margin ones, ascending.
    isolated: Vec<u32>,
    /// The deadline block of the intents raised for these users, if they were.
    raised: Option<u64>,
}

/// The delisted markets' users, and the intents raised for them.
#[derive(Debug)]
pub struct DelistWorker {
    /// How many users a batch holds at most.
    batch: NonZeroUsize,
    /// The contract to call, as the records say.
    to: Address,
    /// The latest block. 0 until the first `Time`: no deadline is known before then.
    block: u64,
    /// By market id, so that intents come out in one order whatever the order records came in.
    windows: BTreeMap<u16, Window>,
}

impl DelistWorker {
    /// A worker that has seen nothing, naming at most `batch` users in an intent.
    pub const fn new(batch: NonZeroUsize) -> Self {
        Self {
            batch,
            to: Address::ZERO,
            block: 0,
            windows: BTreeMap::new(),
        }
    }
}

/// The intents to settle what `window` holds of `market`, to be sent no later than 600 blocks after `block`: the
/// cross-margin users in batches of at most `batch`, then each isolated user alone, because the contract reverts a whole
/// call that holds an isolated user in deficit (`PositionMustBeTakenOverByRLP`) and checks no cross-margin one.
fn raise(
    to: Address,
    batch: NonZeroUsize,
    market: u16,
    window: &Window,
    block: u64,
    out: &mut Vec<Intent>,
) {
    let batches = window
        .users
        .chunks(batch.get())
        .chain(window.isolated.chunks(1));
    out.extend(batches.map(|users| {
        Intent {
            key: batch_key(market, users),
            to,
            data: Bytes::from(
                settleDelistedCall {
                    marketId: market,
                    userIds: users.to_vec(),
                }
                .abi_encode(),
            ),
            deadline_block: block.saturating_add(DEADLINE_BLOCKS),
            priority: 0,
        }
    }));
}

impl Worker for DelistWorker {
    type Record = DelistRecord;
    /// A keeper writes no rows: what it asks for is the intents.
    type Output = ();

    fn on(&mut self, frame: Frame<DelistRecord>, fx: &mut Effects<()>) {
        match frame {
            // Nothing to settle (or the market was relisted): it is forgotten until a record gives it users.
            Frame::Record(record) if record.users.is_empty() && record.isolated.is_empty() => {
                self.windows.remove(&record.market);
            }
            Frame::Record(record) => {
                self.to = record.perps_manager;
                // The same users said again are not new. Others (some were settled) are another wish, raised
                // at the next time without waiting for the deadline of the old one.
                if self
                    .windows
                    .get(&record.market)
                    .is_none_or(|w| (&w.users, &w.isolated) != (&record.users, &record.isolated))
                {
                    self.windows.insert(
                        record.market,
                        Window {
                            users: record.users,
                            isolated: record.isolated,
                            raised: None,
                        },
                    );
                }
            }
            Frame::Time { block, .. } => {
                self.block = block;
                for (&market, window) in &mut self.windows {
                    // Raised again once its deadline passed unsettled: that is when the executor sends a key again.
                    if window.raised.is_none_or(|deadline| block > deadline) {
                        window.raised = Some(block.saturating_add(DEADLINE_BLOCKS));
                        raise(self.to, self.batch, market, window, block, &mut fx.intents);
                    }
                }
            }
            // Everything is told again after a reset, the time included (the host ends a rebuild with the last
            // `Time`): a rebuilt worker is a fresh one.
            Frame::Reset => *self = Self::new(self.batch),
            // The doubt is the host's, and an intent is dry-run: it is a wish whoever sends it checks again.
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// An intent that was dropped on the way (a full queue) is raised again: everything held, at the last block.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        // Before the first time there is no block to give a deadline.
        if self.block == 0 {
            return;
        }
        for (&market, window) in &self.windows {
            raise(
                self.to,
                self.batch,
                market,
                window,
                self.block,
                &mut fx.intents,
            );
        }
    }
}
