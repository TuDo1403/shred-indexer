//! The off-thread half: the last interval of each market, and the intent to settle one that has passed.

use std::collections::BTreeMap;

use alloy::{
    primitives::{Address, B256, Bytes, keccak256},
    sol_types::SolCall,
};
use rise_plugin::{At, Effects, Frame, Intent, Worker};

use crate::extract::FundingRecord;

alloy::sol! {
    function settleFundingRate(uint16 marketId);
}

/// The length of a funding interval, seconds: `LibConstant.SETTLE_FUNDING_RATE_INTERVAL` of the contracts
/// (`src/libraries/misc/LibConstant.sol`).
pub(crate) const INTERVAL: u64 = 3_600;

/// How many blocks after the one whose time passed an interval an intent for it is still worth sending.
pub const DEADLINE_BLOCKS: u64 = 600;

/// The key of the intent to settle `market`'s interval that ends at `interval_end`: keccak256 of
/// `abi.encode(uint16 market, uint32 interval_end)`, a word each (the width of an unsigned integer does not
/// change its word, so `uint256` for either gives the same key).
pub fn interval_key(market: u16, interval_end: u64) -> B256 {
    let mut words = [0u8; 64];
    words[30..32].copy_from_slice(&market.to_be_bytes());
    words[56..64].copy_from_slice(&interval_end.to_be_bytes());
    keccak256(words)
}

/// What a worker knows of one market.
#[derive(Debug)]
struct Window {
    /// The end of the last settled interval, seconds: the current interval begins here.
    last: u32,
    /// The deadline block of the intent raised for the interval that `last` begins, if one was.
    raised: Option<u64>,
}

/// The markets' intervals, and the intents raised for those that have passed.
#[derive(Debug, Default)]
pub struct FundingWorker {
    /// The contract to call, as the records say.
    to: Address,
    /// The latest block and its time. 0 until the first `Time`: nothing is due before then.
    now: (u64, u64),
    /// By market id, so that intents come out in one order whatever the order records came in.
    windows: BTreeMap<u16, Window>,
}

/// The intent to settle `market` for the interval that the cursor `last` begins, to be sent no later than 600 blocks after
/// `block`, once the next block can settle it.
fn due(to: Address, market: u16, last: u32, (block, ts): (u64, u64)) -> Option<Intent> {
    // The contract settles at the next point of its hourly grid after the cursor (`nextSettleTarget`,
    // `LibFundingRateMath.sol`). A cursor is on the grid after a settlement and off it after a market's first call or
    // a relist, which set it to the block's time.
    let interval_end = (u64::from(last) / INTERVAL + 1) * INTERVAL;
    // A transaction sent after this block lands in a block stamped at least a second later, so the intent is raised a
    // second ahead: for the first block that can settle the interval, not after a keeper that waits for it.
    (ts.saturating_add(1) >= interval_end).then(|| Intent {
        key: interval_key(market, interval_end),
        to,
        data: Bytes::from(settleFundingRateCall { marketId: market }.abi_encode()),
        deadline_block: block.saturating_add(DEADLINE_BLOCKS),
        priority: 0,
    })
}

impl Worker for FundingWorker {
    type Record = FundingRecord;
    /// A keeper writes no rows: what it asks for is the intents.
    type Output = ();

    fn on(&mut self, frame: Frame<FundingRecord>, fx: &mut Effects<()>) {
        match frame {
            // Nothing is due: no cursor, or a locked market. It is forgotten until a record gives it a cursor.
            Frame::Record(record) if record.last_updated_at == 0 => {
                self.windows.remove(&record.market);
            }
            Frame::Record(record) => {
                self.to = record.funding;
                let window = self.windows.entry(record.market).or_insert(Window {
                    last: record.last_updated_at,
                    raised: None,
                });
                // A settlement moves the cursor, and the next interval is a new one. The same cursor said again
                // is not.
                if window.last != record.last_updated_at {
                    *window = Window {
                        last: record.last_updated_at,
                        raised: None,
                    };
                }
            }
            Frame::Time { block, ts } => {
                self.now = (block, ts);
                for (&market, window) in &mut self.windows {
                    // Raised again once its deadline passed unsettled: that is when the executor sends a key again.
                    if window.raised.is_none_or(|deadline| block > deadline)
                        && let Some(intent) = due(self.to, market, window.last, self.now)
                    {
                        window.raised = Some(intent.deadline_block);
                        fx.intents.push(intent);
                    }
                }
            }
            // Everything is told again after a reset, the time included (the host ends a rebuild with the last
            // `Time`): a rebuilt worker is a fresh one.
            Frame::Reset => *self = Self::default(),
            // The doubt is the host's, and an intent is dry-run: it is a wish whoever sends it checks again.
            Frame::Suspect(_) | Frame::Settled | Frame::Commit(_) => {}
        }
    }

    /// An intent that was dropped on the way (a full queue) is raised again: everything due at the last time.
    fn full_output(&self, _at: At, fx: &mut Effects<()>) {
        fx.intents.extend(
            self.windows
                .iter()
                .filter_map(|(&market, window)| due(self.to, market, window.last, self.now)),
        );
    }
}
