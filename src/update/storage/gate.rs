use super::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

// The high bit blocks new work and the remaining bits count live leases.
// No thread waits for I/O, hashing or another session to finish.
const CLOSED: usize = 1 << (usize::BITS - 1);

/// Shared admission point for all future sessions and transfers.
/// It starts closed and never substitutes for device or user authorization.
#[derive(Clone)]
pub struct Admission(Arc<AtomicUsize>);

/// Hold for the whole operation, including cleanup or uncertain writes.
#[must_use]
pub struct Work(Arc<AtomicUsize>);

impl Admission {
    pub(super) fn closed() -> Self {
        Self(Arc::new(AtomicUsize::new(CLOSED)))
    }

    /// Claim one active operation or immediately return busy.
    pub fn enter(&self) -> Result<Work> {
        let mut active = self.0.load(Ordering::Acquire);
        while active < CLOSED - 1 {
            match self.0.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Ok(Work(Arc::clone(&self.0))),
                Err(current) => active = current,
            }
        }
        Err(Error::Busy)
    }

    pub(super) fn pause(&self) -> Result<()> {
        self.0
            .compare_exchange(0, CLOSED, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::Busy)
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        self.gate.0.fetch_or(CLOSED, Ordering::AcqRel);
    }
}

impl Slots {
    /// Share this gate before admitting any work. Connection liveness
    /// and heartbeat processing remain independent.
    pub fn admission(&self) -> Admission {
        self.gate.clone()
    }

    /// The independent owner has checked that no untracked work exists
    /// and that the selected installation can resume normal admission.
    pub fn confirm_idle(&mut self) -> Result<()> {
        if self.probe.is_some() {
            return Err(Error::Busy);
        }
        self.current()?;
        self.gate
            .0
            .compare_exchange(CLOSED, 0, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::Busy)
    }
}
