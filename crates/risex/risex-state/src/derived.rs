//! A value derived from a book's levels and orders (or from the state's, for `State::user_markets`), which is
//! built when it is first asked for and then kept right (or dropped, to be built again).
//!
//! It is not state: not encoded, not compared, and a clone starts without it. Three such values exist: each
//! maker's pending fills (`query.rs`: dropped by every change that can alter the settlement walk), each
//! user's resting totals (`totals.rs`: kept right by every change of an order's open steps) and each user's
//! candidate markets (`state.rs`: kept by every write that adds one). A value nobody asks for
//! costs nothing: a mutator finds an empty slot and goes on.

use std::sync::{
    OnceLock,
    atomic::{AtomicU32, Ordering},
};

/// See the module's documentation. `OnceLock` so that a value is built from a shared reference, by the first
/// of several threads that read the state.
#[derive(Debug)]
pub(crate) struct Derived<T> {
    value: OnceLock<T>,
    builds: AtomicU32,
}

impl<T> Default for Derived<T> {
    fn default() -> Self {
        Self {
            value: OnceLock::new(),
            builds: AtomicU32::new(0),
        }
    }
}

impl<T> Derived<T> {
    /// The value, built by `build` if it is not there.
    pub(crate) fn get_or_build(&self, build: impl FnOnce() -> T) -> &T {
        self.value.get_or_init(|| {
            self.builds.fetch_add(1, Ordering::Relaxed);
            build()
        })
    }

    /// The value to keep right, if it was built.
    pub(crate) fn built_mut(&mut self) -> Option<&mut T> {
        self.value.get_mut()
    }

    /// Whether the value was built and not dropped since.
    pub(crate) fn is_built(&self) -> bool {
        self.value.get().is_some()
    }

    /// Drops the value: the next question builds it again.
    pub(crate) fn forget(&mut self) {
        // Most of the time there is nothing to drop: a test costs less than moving the lock out.
        if self.is_built() {
            self.value.take();
        }
    }

    /// How many times the value was built. For tests and metrics: it says whether a change was seen as one
    /// that alters the value.
    pub(crate) fn builds(&self) -> u32 {
        self.builds.load(Ordering::Relaxed)
    }
}

/// A clone has no value and has built none.
impl<T> Clone for Derived<T> {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Derived from what the owner holds, so equal whatever it holds.
impl<T> PartialEq for Derived<T> {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl<T> Eq for Derived<T> {}
