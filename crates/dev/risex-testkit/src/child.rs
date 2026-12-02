//! A child process a test cannot leave behind.

use std::{
    io,
    ops::{Deref, DerefMut},
    process::{Child, Output},
};

/// A child process that is killed and waited on when dropped, so that a test that fails before it waits for the child
/// does not leave it running, holding the test's output open. A test that waits for it as it did before still does:
/// [`wait`](Child::wait) and [`try_wait`](Child::try_wait) are the child's own, and [`Reaped::wait_with_output`] takes
/// it, after which there is nothing left to kill.
#[derive(Debug)]
pub struct Reaped(Option<Child>);

impl Reaped {
    /// Guards `child`.
    pub const fn new(child: Child) -> Self {
        Self(Some(child))
    }

    /// Waits for the child and collects what it wrote to its pipes, as [`Child::wait_with_output`] does.
    pub fn wait_with_output(mut self) -> io::Result<Output> {
        self.0
            .take()
            .expect("held until it is taken")
            .wait_with_output()
    }
}

impl Deref for Reaped {
    type Target = Child;

    fn deref(&self) -> &Child {
        self.0.as_ref().expect("held until it is taken")
    }
}

impl DerefMut for Reaped {
    fn deref_mut(&mut self) -> &mut Child {
        self.0.as_mut().expect("held until it is taken")
    }
}

impl Drop for Reaped {
    fn drop(&mut self) {
        // A child already waited on is gone: on 1.96 `Child::kill` returns `Ok(())` for it without signalling (its pid
        // may be another process's now). Neither result is acted on.
        if let Some(child) = &mut self.0 {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
