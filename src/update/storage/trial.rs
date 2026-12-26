//! Only the supervising owner can select a pending image. Losing that
//! process loses its trial ticket and therefore selects the confirmed slot.
use super::*;
use uuid::Uuid;

const PROBATION: Duration = Duration::from_secs(30);
const STABLE: Duration = Duration::from_secs(5);

/// A single supervisor-local activation. Never serialize or pass it to the image.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Trial {
    id: Uuid,
    release: Release,
    started: Instant,
}

impl Trial {
    /// The expected candidate.
    pub fn release(self) -> Release {
        self.release
    }
    /// Start of local probation.
    pub fn started(self) -> Instant {
        self.started
    }
    /// Wake the supervisor by this instant, even with no network or process event.
    pub fn deadline(self) -> Instant {
        self.started + PROBATION
    }
}

/// Trusted local observations, never messages accepted directly from a candidate.
#[derive(Clone, Copy)]
pub enum Health {
    /// Local checks have not yet completed.
    Starting,
    /// The supervisor independently verified the live process, compatible
    /// configuration and local responsiveness for this activation.
    Ready {
        /// Fresh identity of the same observed process instance.
        boot: Uuid,
        /// Actual software build checked by the supervisor.
        build: u64,
        /// Peer availability is diagnostic only. An outage is not a bad boot.
        peer_online: bool,
    },
    /// Spawn, local configuration or liveness failed, including a crash.
    Failed,
}

/// Persisted result of the most recent unsuccessful activation.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// Could not confirm the local process or its identity.
    Local,
    /// No stable local health by the deadline.
    Timeout,
    /// Monotonic time regressed.
    Clock,
    /// A stored image failed reauthentication.
    Image,
    /// The supervisor disappeared before confirmation.
    Interrupted,
    /// The owner explicitly selected the verified previous release.
    Manual,
}

/// Outcome of a local health observation.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Progress {
    /// Keep observing without admitting new work.
    Probing,
    /// New known good release committed.
    Confirmed,
    /// Restored the verified baseline.
    RolledBack(Failure),
}

pub(super) struct Probe {
    trial: Trial,
    clock: Reference,
    last: Instant,
    boot: Option<Uuid>,
    ready: Option<Instant>,
}

impl Probe {
    fn evaluate(&mut self, health: Health, now: Instant) -> Progress {
        if now < self.last {
            return Progress::RolledBack(Failure::Clock);
        }
        if now >= self.trial.deadline() {
            return Progress::RolledBack(Failure::Timeout);
        }
        self.last = now;
        match health {
            Health::Failed => return Progress::RolledBack(Failure::Local),
            Health::Starting => self.ready = None,
            Health::Ready { boot, build, .. } => {
                // A gap in readiness resets the interval, never the identity.
                let first = *self.boot.get_or_insert(boot);
                if boot.is_nil() || first != boot || build != self.trial.release.build {
                    return Progress::RolledBack(Failure::Local);
                }
                let since = *self.ready.get_or_insert(now);
                if now.duration_since(since) >= STABLE {
                    return Progress::Confirmed;
                }
            }
        }
        Progress::Probing
    }
}

impl Slots {
    /// Reverify and read the selected image. Only the live owner has a
    /// probe. After any restart, recovery needs neither a write nor a peer.
    pub fn selected(&self) -> Result<Image> {
        let Some(probe) = &self.probe else {
            return self.confirmed();
        };
        self.ensure_state()?;
        let trial = self.state.trial.ok_or(Error::Stale)?;
        let image = self.trial_image(trial)?;
        probe.clock.admission(image.release)?;
        if probe.trial.release != image.release || Instant::now() >= probe.trial.deadline() {
            return Err(Error::Stale);
        }
        Ok(image)
    }

    /// Failed build and reason. A pending record without its original live
    /// probe is an interrupted update and never grants restart permission.
    pub fn last_failure(&self) -> Result<Option<(u64, Failure)>> {
        self.ensure_state()?;
        if self.probe.is_none() && self.state.trial.is_some() {
            return Ok(Some((self.state.highest, Failure::Interrupted)));
        }
        Ok(self.state.failure.map(|why| (self.state.highest, why)))
    }

    /// Revalidate both slots, pause admission only if drained, then durably
    /// record the trial before allowing the owner to access its bytes.
    pub fn activate(&mut self, expected: Release, clock: Reference) -> Result<Trial> {
        if self.probe.is_some() {
            return Err(Error::Busy);
        }
        let current = self.current()?;
        if self.state.transition == Some(Transition::Promoting) {
            return Err(Error::Stale);
        }
        let release = self
            .trust
            .authenticate(&self.disk.read(NEXT, MAX_PACKAGE_BYTES)?)?;
        if release != expected {
            return Err(Error::Stale);
        }
        self.check(release, current, clock, PROBATION)?;
        if let Some(previous) = self.state.previous {
            previous.verify(&self.disk, &self.trust)?;
        }
        self.disk.prepare_space(0)?;
        let record = Record {
            secondary: !self.state.current.secondary,
            digest: release.digest,
        };
        self.gate.pause()?;
        let staged = self.state.previous.is_some();
        let switched = (|| {
            if !staged {
                self.disk.rename(NEXT, record.name())?;
            }
            // Publication time counts toward this same bounded interval.
            let started = Instant::now();
            self.check(release, current, clock, PROBATION)
                .map(|trusted| (started, trusted))
        })();
        let (started, trusted) = match switched {
            Ok(validated) => validated,
            Err(error) => {
                // No selection was published. Recheck the baseline before resuming.
                self.confirm_idle()?;
                return Err(error);
            }
        };
        self.publish(State {
            transition: staged.then_some(Transition::StagedTrial),
            trial: Some(record),
            highest: release.build,
            trusted,
            failure: None,
            ..self.state
        })?;
        let trial = Trial {
            id: Uuid::new_v4(),
            release,
            started,
        };
        self.probe = Some(Probe {
            trial,
            clock,
            last: started,
            boot: None,
            ready: None,
        });
        Ok(trial)
    }

    /// Apply a supervisor observation for this exact trial. Call on timer
    /// wakeups as well. After any decision, recheck the selected installation
    /// and identities independently before reopening admission.
    pub fn observe(&mut self, trial: Trial, health: Health) -> Result<Progress> {
        self.observe_at(trial, health, Instant::now())
    }

    pub(in crate::update) fn observe_at(
        &mut self,
        trial: Trial,
        health: Health,
        now: Instant,
    ) -> Result<Progress> {
        let probe = self
            .probe
            .as_mut()
            .filter(|p| p.trial == trial)
            .ok_or(Error::Stale)?;
        let mut result = probe.evaluate(health, now);
        if result == Progress::Probing {
            return Ok(result);
        }
        // No terminal decision can leave an unconfirmed candidate accessible,
        // even when a recovery read or write subsequently fails.
        let clock = probe.clock;
        self.probe = None;
        self.current()?;
        let pending = self.state.trial.ok_or(Error::Stale)?;
        if result == Progress::Confirmed {
            if self.trial_image(pending).is_err() {
                result = Progress::RolledBack(Failure::Image);
            } else if Instant::now() >= trial.deadline() {
                result = Progress::RolledBack(Failure::Timeout);
            } else if clock.admission(trial.release).is_err() {
                result = Progress::RolledBack(Failure::Clock);
            }
        }
        let mut next = State {
            trial: None,
            transition: None,
            ..self.state
        };
        if let Progress::RolledBack(why) = result {
            next.failure = Some(why);
        } else {
            if self.state.transition == Some(Transition::StagedTrial) {
                next.transition = Some(Transition::Promoting);
            }
            next.previous = Some(next.current);
            next.current = pending;
            next.floor = Some(trial.release.version);
        }
        self.publish(next)?;
        self.finish_promotion()?;
        Ok(result)
    }

    /// Explicit one-step recovery only. An independent owner must authorize
    /// it and revalidate session authority after reopening the selected image.
    pub fn rollback(&mut self) -> Result<Release> {
        if self.probe.is_some() {
            return Err(Error::Busy);
        }
        let current = self.current()?;
        let prior = self.state.previous.ok_or(Error::Stale)?;
        let release = prior.verify(&self.disk, &self.trust)?.release;
        if release.build >= current.build {
            return Err(Error::Storage);
        }
        self.gate.pause_for_rollback()?;
        self.publish(State {
            current: prior,
            previous: None,
            trial: None,
            transition: None,
            failure: Some(Failure::Manual),
            ..self.state
        })?;
        Ok(release)
    }
}
