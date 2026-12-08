//! What one request has used against its bounds, and the permits for heavy work.

use std::{
    sync::atomic::{AtomicUsize, Ordering},
    time::Instant,
};

use crate::{ApiError, source::Shared};

/// One of the permits for work that decompresses or replays; given back when dropped.
#[derive(Debug)]
pub(crate) struct Permit<'a>(&'a AtomicUsize);

impl<'a> Permit<'a> {
    pub(crate) fn try_acquire(counter: &'a AtomicUsize, max: usize) -> Option<Self> {
        let mut now = counter.load(Ordering::Acquire);
        loop {
            if now >= max {
                return None;
            }
            match counter.compare_exchange(now, now + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self(counter)),
                Err(seen) => now = seen,
            }
        }
    }
}

impl Drop for Permit<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// One of the permits for heavy work, held until dropped: what a request that decompresses a segment or
/// replays state holds while it runs.
#[derive(Debug)]
pub struct HeavyGuard<'a>(
    #[expect(dead_code, reason = "held for its drop, which gives the permit back")] Permit<'a>,
);

impl<'a> HeavyGuard<'a> {
    pub(crate) const fn new(permit: Permit<'a>) -> Self {
        Self(permit)
    }
}

/// What one request has used, against its bounds.
pub(crate) struct Work<'a> {
    shared: &'a Shared,
    pub(crate) started: Instant,
    pub(crate) cold: usize,
    pub(crate) cap: usize,
    permit: Option<Permit<'a>>,
}

impl<'a> Work<'a> {
    pub(crate) fn new(shared: &'a Shared, cap: usize) -> Self {
        Self {
            shared,
            started: Instant::now(),
            cold: 0,
            cap,
            permit: None,
        }
    }

    pub(crate) fn check_time(&self) -> Result<(), ApiError> {
        if self.started.elapsed() > self.shared.limits.request_timeout {
            return Err(ApiError::Timeout);
        }
        Ok(())
    }

    /// Takes the request's permit, once, and refuses at once when every permit is out: `Busy`. For state
    /// replays, which a burst should not queue behind each other.
    pub(crate) fn heavy(&mut self) -> Result<(), ApiError> {
        if self.permit.is_none() {
            self.permit = Some(
                Permit::try_acquire(
                    &self.shared.heavy,
                    self.shared.limits.heavy_concurrency.max(1),
                )
                .ok_or(ApiError::Busy)?,
            );
        }
        Ok(())
    }

    /// Takes the request's permit, once, waiting for one while the request has time left: `Timeout` when it
    /// has none. For decompressing a segment, whose cost is a fixed part of a page: a burst waits its turn
    /// instead of bouncing.
    pub(crate) fn heavy_wait(&mut self) -> Result<(), ApiError> {
        while self.permit.is_none() {
            let max = self.shared.limits.heavy_concurrency.max(1);
            if let Some(permit) = Permit::try_acquire(&self.shared.heavy, max) {
                self.permit = Some(permit);
            } else {
                self.check_time()?;
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
        Ok(())
    }
}
