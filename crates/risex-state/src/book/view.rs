//! A book's pending fills by maker: what the settlement walk would dispatch, grouped by the owner of each
//! chunk's maker, in dispatch order.
//!
//! It is derived from the levels that have a pending segment and the orders in them, and nothing else. It is
//! built the first time it is asked for and dropped by every change of such a level or of one of its orders
//! ([`Book::forget_pending_at`] and its callers), so that one maker's chunks cost a lookup while nothing that
//! is pending changes, and one walk of the pending levels, shared by every maker, when it does. It is not
//! state: not encoded, not compared, and a clone starts without it.

use super::{BookError, ProjectedChunk};
use crate::HashMap;
use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
};

/// The chunks of every maker with pending fills, or the error the walk stopped at.
pub(super) type ByMaker = Result<HashMap<u32, Vec<ProjectedChunk>>, BookError>;

/// See the module's documentation. `OnceLock` so that a view is built from a shared reference, by the first
/// of several threads that read the state.
#[derive(Debug, Default)]
pub(super) struct PendingView {
    chunks: OnceLock<ByMaker>,
    builds: AtomicU32,
}

impl PendingView {
    /// The view, built by `build` if it is not there.
    pub(super) fn get_or_build(&self, build: impl FnOnce() -> ByMaker) -> &ByMaker {
        self.chunks.get_or_init(|| {
            self.builds.fetch_add(1, Ordering::Relaxed);
            build()
        })
    }

    /// Drops the view: the next question builds it again.
    pub(super) fn forget(&mut self) {
        // Most of the time there is nothing to drop: a test costs less than moving the lock out.
        if self.chunks.get().is_some() {
            self.chunks.take();
        }
    }

    /// How many times the view was built. For tests and metrics: it says whether a change was seen as one
    /// that alters what is pending.
    pub(super) fn builds(&self) -> u32 {
        self.builds.load(Ordering::Relaxed)
    }
}

/// A clone has no view and has built none.
impl Clone for PendingView {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Derived from the book, so equal whatever it holds.
impl PartialEq for PendingView {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for PendingView {}
