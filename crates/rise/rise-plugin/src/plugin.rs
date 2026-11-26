//! The plugin, its worker and the codec of a record that goes to the feed.

use std::{io, path::Path};

use rise_source::TxLogs;
use serde::Serialize;

use crate::{
    dapp::{At, Dapp},
    effects::Effects,
    keys::{Keys, Partition},
};

/// Which workers a record is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    /// The worker that owns this key (an account number, say); the same key always reaches the same worker.
    To(u64),
    /// Every worker.
    All,
}

/// What a worker is handed, in the order the pending thread produced it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame<R> {
    /// A record extracted from the state.
    Record(R),
    /// The state is not to be trusted from this transaction until [`Frame::Settled`].
    Suspect(At),
    /// The doubt is over.
    Settled,
    /// Forget everything: a full set of records follows.
    Reset,
    /// Everything up to and including this transaction has been handed over.
    Commit(At),
    /// A block's timestamp, for a plugin that sets [`Plugin::WANTS_TIME`]. A rebuild (a full set after a `Reset`) ends
    /// its records with the last one the host sent, before its `Commit`, so that a worker that evaluates at the time
    /// holds what it did before the rebuild. That one is not a new block: a worker that counts blocks at `Time`
    /// ignores it, which it knows by the `Reset` it follows.
    Time {
        /// The block.
        block: u64,
        /// Its timestamp, seconds.
        ts: u64,
    },
}

/// A transaction as the plugin sees it after the reducer applied it.
#[derive(Debug)]
pub struct TxView<'a, D: Dapp> {
    /// Where it is in the stream.
    pub at: At,
    /// The logs it emitted.
    pub logs: &'a TxLogs,
    /// What the reducer touched applying it.
    pub touched: &'a D::Touched,
    /// Whether the reducer reported an error on it.
    pub failed: bool,
}

/// A step on the pending thread. It runs inside the hot path, so `note` and `extract` only read the state
/// and fill small buffers; whatever is slow belongs to the [`Worker`].
pub trait Plugin<D: Dapp>: Send + 'static {
    /// What `extract` produces and the worker consumes.
    type Record: Send + 'static;
    /// The off-thread half.
    type Worker: Worker<Record = Self::Record>;
    /// Names the plugin in logs and metrics.
    const NAME: &'static str;
    /// Whether the engine must stop rather than run without this plugin.
    const CRITICAL: bool = false;
    /// Whether the plugin wants [`Frame::Time`] and [`Plugin::time`] calls.
    const WANTS_TIME: bool = false;
    /// Whether the host tells a worker of a rollback as a rebuild: `Reset`, the records of `rolled_back`, and what the
    /// worker then holds as a full set, as at a start. The default `rolled_back` is `full`, which can name only the
    /// keys the restored state has, so a worker that kept a key only the rolled-back blocks knew would keep it for
    /// good; the reset is what makes it forget. A plugin whose `rolled_back` says what differs from what its workers
    /// hold (risk) sets this to false and is sent the records alone.
    const RESETS_ON_ROLLBACK: bool = true;

    /// The share of the route keys this process follows, told once before the first `note` and the first `full`.
    /// A plugin whose records are keyed leaves the keys of other partitions out of what it notes, so that `extract`
    /// pays for its own only; it need not: the host hands a worker no record of a key it does not own. Records for
    /// every worker are the same in every partition.
    fn partition(&mut self, _partition: Partition) {}
    /// Whether the plugin can run on `s`, asked once at the start, before the first `full`: the message that refuses
    /// it ends the start with an error. The default accepts.
    fn accept(&mut self, _s: &D::State) -> Result<(), String> {
        Ok(())
    }
    /// A transaction has been applied: remember what it touched, for the next `extract`.
    fn note(&mut self, tx: &TxView<'_, D>);
    /// A block's timestamp; called only when `WANTS_TIME`.
    fn time(&mut self, _block: u64, _ts: u64) {}
    /// A flush: appends a record for whatever was noted since the last one.
    fn extract(&mut self, s: &D::State, out: &mut Vec<Self::Record>);
    /// Appends the records for the whole state that `keys` owns: a record whose route is `To(k)` only when
    /// `keys.owns(k)`, and every `Route::All` record. A worker that overflowed is sent a reset and this, so
    /// building only its share keeps the pending thread's cost to that worker's size. It is called for one worker's
    /// keys while the others go on, and the host calls it straight after an extract, so a plugin may clear what it
    /// noted since the last one (every worker's): nothing is noted then.
    fn full(&mut self, s: &D::State, keys: &Keys, out: &mut Vec<Self::Record>);
    /// The state was put back to an earlier one: appends what a reader needs to catch up.
    fn rolled_back(&mut self, s: &D::State, out: &mut Vec<Self::Record>) {
        self.full(s, &Keys::all(), out);
    }
    /// A block sealed.
    fn sealed(&mut self, _block: u64) {}
    /// Which workers a record is for.
    fn route(r: &Self::Record) -> Route;
    /// A new worker. Called once per worker thread.
    fn worker(&self) -> Self::Worker;
}

/// The off-thread half of a plugin: takes frames in order, raises effects. Never blocks the pending thread.
pub trait Worker: Send + 'static {
    /// The plugin's record.
    type Record: Send + 'static;
    /// The rows the worker writes out.
    type Output: Send + Serialize + 'static;

    /// Takes one frame.
    fn on(&mut self, f: Frame<Self::Record>, fx: &mut Effects<Self::Output>);
    /// Appends the output for everything the worker holds, as of `at`, for a reader that asks for it all: what
    /// was dropped on the way to the reader is made up by this. The alerts and intents it raises are what a
    /// fresh worker raises for the same set: the alert sink takes them as all the worker has on, and clears
    /// the rest.
    fn full_output(&self, _at: At, _fx: &mut Effects<Self::Output>) {}
    /// Runs once at shutdown; `out` is the directory the plugin may write its files to.
    fn finish(&mut self, _out: &Path) -> io::Result<()> {
        Ok(())
    }
}

/// A record that did not fit the buffer it was given.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("record needs {bytes} bytes, at most {max} fit")]
pub struct TooLarge {
    /// What the record needs.
    pub bytes: usize,
    /// What [`Codec::MAX_BYTES`] allows.
    pub max: usize,
}

/// Bytes that are not a record of the given kind.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
#[error("malformed record of kind {kind}: {why}")]
pub struct Malformed {
    /// The kind byte it came with.
    pub kind: u8,
    /// What was wrong.
    pub why: &'static str,
}

/// A record that goes to the shared-memory feed: a kind byte and a bounded payload.
pub trait Codec: Sized {
    /// The most `encode` writes, so a reader can size its buffer.
    const MAX_BYTES: usize;
    /// Tells the decoder which variant the bytes are.
    fn kind(&self) -> u8;
    /// Writes the payload to the front of `out` and returns its length.
    fn encode(&self, out: &mut [u8]) -> Result<usize, TooLarge>;
    /// Reads a payload written by `encode`; never panics on other bytes.
    fn decode(kind: u8, bytes: &[u8]) -> Result<Self, Malformed>;
}
