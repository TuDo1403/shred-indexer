//! What a worker raises: output rows, transactions it wants sent, alerts.

use alloy::primitives::{Address, B256, Bytes};

/// What a worker produced while handling frames. The caller drains the three lists after each call.
#[derive(Debug)]
pub struct Effects<O> {
    /// Rows for the plugin's output.
    pub out: Vec<O>,
    /// Transactions the plugin wants sent.
    pub intents: Vec<Intent>,
    /// Alerts raised or cleared.
    pub alerts: Vec<Alert>,
}

// Not derived: a derive would ask `O: Default`, which an output row has no reason to be.
impl<O> Default for Effects<O> {
    fn default() -> Self {
        Self {
            out: Vec::new(),
            intents: Vec::new(),
            alerts: Vec::new(),
        }
    }
}

/// A transaction a plugin wants sent. It is a wish, not an order: whoever sends it may drop it once
/// `deadline_block` has passed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Intent {
    /// Identifies the wish: an intent whose key is in flight is dropped until its deadline passes.
    pub key: B256,
    /// The contract to call.
    pub to: Address,
    /// The calldata.
    pub data: Bytes,
    /// The last block in which sending is still useful.
    pub deadline_block: u64,
    /// Larger is more urgent when intents compete for a slot.
    pub priority: u8,
}

/// How loud an alert is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    /// Worth a look in the morning.
    Warn,
    /// Worth waking someone.
    Page,
}

/// A condition that is on or off, for one subject.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    /// The condition, a stable name of letters, digits and underscores: it is a metric label as it is.
    pub name: &'static str,
    /// What it is about (a market id, an account number); 0 when it is global.
    pub subject: u64,
    /// Whether the condition holds now; the same name and subject with `false` clears it.
    pub active: bool,
    /// How loud.
    pub severity: Severity,
    /// The measured value, for the message.
    pub value: i128,
}
