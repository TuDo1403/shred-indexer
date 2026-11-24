//! A sink for the frames a plugin's workers are handed.

use std::path::Path;

use crate::{dapp::At, plugin::Frame};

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
