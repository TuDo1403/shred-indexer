//! A sink for the frames a plugin's workers are handed.

use std::{io, path::Path};

use crate::{
    dapp::{At, Dapp},
    keys::Partition,
    plugin::Frame,
};

/// What a sink wrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Written {
    /// Frames written.
    pub frames: u64,
    /// Eight-byte words they took.
    pub words: u64,
    /// Records the sink could not carry.
    pub lost: u64,
}

/// A plugin's frame sink, called on the pending thread: the ring of the feed writes one. It never waits and,
/// once it is made, nothing it does may fail the run.
pub trait Tap<R>: Send {
    /// A frame the workers are handed, once, before it is routed. A [`Frame::Time`] is handed here too, and the feed ignores it.
    fn frame(&mut self, frame: &Frame<R>);
    /// The pending state is about to start a block above every one so far, with the doubt in force: a reader
    /// that joins can follow from here.
    fn block_starts(&mut self, block: u64, doubt: Option<At>);
    /// What was written so far.
    fn written(&self) -> Written;
    /// The file written and the run it began, for the full set written beside it, if the sink has a file.
    fn file(&self) -> Option<(&Path, u64)>;
}

/// A plugin's full set: what a reader that starts late joins its ring from. The sealed side writes it beside the
/// ring, from a copy of the sealed state, off both loops; a plugin with a ring and no full set leaves its readers to
/// start at the ring's first frame.
pub trait FullSet<D: Dapp>: Send + Sync + 'static {
    /// Writes the records of all of `partition`'s keys in `state`, as of `block`, beside the ring at `ring`, which its
    /// writer began as run `run`: a reader that joins through it and follows the ring must not hold the keys of
    /// another partition, frozen at this block.
    fn write(
        &self,
        ring: &Path,
        run: u64,
        block: u64,
        state: &D::State,
        partition: Partition,
    ) -> io::Result<()>;
}
