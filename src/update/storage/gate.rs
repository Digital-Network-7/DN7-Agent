use super::*;
use std::fs::File;
use std::sync::{
    Arc, Weak,
    atomic::{AtomicUsize, Ordering},
};

// The high bit blocks new work and the remaining bits count live leases.
// No thread waits for I/O, hashing or another session to finish.
const CLOSED: usize = 1 << (usize::BITS - 1);

/// Shared admission point for all future sessions and transfers.
/// It starts closed and never substitutes for device or user authorization.
#[derive(Clone)]
pub struct Admission {
    count: Arc<AtomicUsize>,
    owner: Weak<File>,
}

/// Hold for the whole operation, including cleanup or uncertain writes.
#[must_use]
pub struct Work {
    count: Arc<AtomicUsize>,
    // Keep the supervisor's existing directory lock until this work drains.
    // Stale admission handles alone cannot keep the store locked.
    _owner: Arc<File>,
}

impl Admission {
    pub(super) fn closed(disk: &Disk) -> Self {
        Self {
            count: Arc::new(AtomicUsize::new(CLOSED)),
            owner: disk.ownership(),
        }
    }

    /// Claim one active operation or immediately return busy.
    pub fn enter(&self) -> Result<Work> {
        let owner = self.owner.upgrade().ok_or(Error::Busy)?;
        let mut active = self.count.load(Ordering::Acquire);
        while active < CLOSED - 1 {
            match self.count.compare_exchange_weak(
                active,
                active + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => {
                    return Ok(Work {
                        count: Arc::clone(&self.count),
                        _owner: owner,
                    });
                }
                Err(current) => active = current,
            }
        }
        Err(Error::Busy)
    }

    pub(super) fn pause(&self) -> Result<()> {
        self.count
            .compare_exchange(0, CLOSED, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::Busy)
    }

    pub(super) fn pause_for_rollback(&self) -> Result<()> {
        // An authorized recovery can remain closed after confirmation or
        // a restart. Never reopen the gate just to test for active work.
        match self
            .count
            .compare_exchange(0, CLOSED, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) | Err(CLOSED) => Ok(()),
            Err(_) => Err(Error::Busy),
        }
    }
}

impl Drop for Work {
    fn drop(&mut self) {
        self.count.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Drop for Slots {
    fn drop(&mut self) {
        self.gate.count.fetch_or(CLOSED, Ordering::AcqRel);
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
            .count
            .compare_exchange(CLOSED, 0, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Error::Busy)
    }
}
