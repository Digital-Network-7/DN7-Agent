//! Private, inert release packages. No external paths are derived from bytes.
mod disk;
mod gate;
mod transition;
mod trial;
pub use gate::{Admission, Work};
use transition::Transition;
use trial::Probe;
pub use trial::{Failure, Health, Progress, Trial};

use super::*;
use disk::Disk;
use serde::Serialize;
use std::path::Path;

const STATE: &str = "release-state";
const NEXT: &str = "release-next";

/// An authenticated in-memory image. This library never executes it.
pub struct Image {
    release: Release,
    package: Vec<u8>,
}

impl Image {
    /// Signed version and build information.
    pub fn release(&self) -> Release {
        self.release
    }

    /// The same bytes checked during authentication, without reopening a path.
    pub fn image(&self) -> &[u8] {
        &self.package[self.package.len() - self.release.length..]
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    secondary: bool,
    digest: [u8; 32],
}

impl Record {
    fn name(self) -> &'static str {
        if self.secondary {
            "release-b"
        } else {
            "release-a"
        }
    }

    fn verify(self, disk: &Disk, trust: &Trust) -> Result<Image> {
        self.verify_at(disk, trust, self.name())
    }

    fn verify_at(self, disk: &Disk, trust: &Trust, name: &str) -> Result<Image> {
        let package = disk.read(name, MAX_PACKAGE_BYTES)?;
        let release = trust.authenticate(&package)?;
        if release.digest != self.digest {
            return Err(Error::Storage);
        }
        Ok(Image { release, package })
    }
}

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
struct State {
    format: u8,
    current: Record,
    previous: Option<Record>,
    trial: Option<Record>,
    highest: u64,
    trusted: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    floor: Option<[u16; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    failure: Option<Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    transition: Option<Transition>,
}

impl State {
    fn read(disk: &Disk) -> Result<Self> {
        let data = disk.read(STATE, 4096)?;
        let (sum, raw) = data.split_first_chunk::<32>().ok_or(Error::Storage)?;
        if sum != Sha256::digest(raw).as_slice() {
            return Err(Error::Storage);
        }
        let value: Self = serde_json::from_slice(raw).map_err(|_| Error::Storage)?;
        if value.format != 1
            || value.highest == 0
            || value.trusted <= 0
            || !value.valid_placement()
            || serde_json::to_vec(&value).map_err(|_| Error::Storage)? != raw
        {
            return Err(Error::Storage);
        }
        Ok(value)
    }

    fn persist(self, disk: &Disk) -> Result<()> {
        if !self.valid_placement() {
            return Err(Error::Storage);
        }
        let raw = serde_json::to_vec(&self).map_err(|_| Error::Storage)?;
        // Detect partial writes/corruption. The trusted owner and private
        // directory protect this state from other users.
        let mut data = Sha256::digest(&raw).to_vec();
        data.extend_from_slice(&raw);
        disk.replace(STATE, &data)
    }
}

/// Exclusive offline supervisor storage. The caller owns a dedicated
/// private directory and must never point this at configuration or identities.
pub struct Slots {
    pub(super) disk: Disk,
    trust: Trust,
    state: State,
    gate: Admission,
    probe: Option<Probe>,
    uncertain: bool,
}

impl Slots {
    /// Explicitly seed an empty directory with a verified, already healthy
    /// baseline. A missing or damaged ledger never causes implicit reseeding.
    pub fn provision(path: &Path, trust: Trust, current: &[u8], clock: Reference) -> Result<Self> {
        let release = trust.verify(current, clock)?;
        let disk = Disk::open(path, true)?;
        disk.prepare_space(current.len())?;
        let record = Record {
            secondary: false,
            digest: release.digest,
        };
        disk.replace(record.name(), current)?;
        record.verify(&disk, &trust)?;
        let state = State {
            format: 1,
            current: record,
            previous: None,
            trial: None,
            highest: release.build,
            trusted: clock.admission(release)?,
            floor: None,
            failure: None,
            transition: None,
        };
        state.persist(&disk)?;
        Ok(Self::loaded(disk, trust, state))
    }

    /// Reopen only a verified baseline. The validity window restricts new
    /// releases, so expiry cannot disable an already approved local release.
    pub fn open(path: &Path, trust: Trust) -> Result<Self> {
        let disk = Disk::open(path, false)?;
        let state = State::read(&disk)?;
        let slots = Self::loaded(disk, trust, state);
        slots.current()?;
        Ok(slots)
    }

    /// Reauthenticate the known good package and its exact persisted identity.
    pub fn current(&self) -> Result<Release> {
        Ok(self.confirmed()?.release)
    }

    fn loaded(disk: Disk, trust: Trust, state: State) -> Self {
        let gate = Admission::closed(&disk);
        Self {
            disk,
            trust,
            state,
            gate,
            probe: None,
            uncertain: false,
        }
    }

    fn ensure_state(&self) -> Result<()> {
        if self.uncertain || State::read(&self.disk)? != self.state {
            return Err(Error::Storage);
        }
        Ok(())
    }

    fn confirmed(&self) -> Result<Image> {
        self.confirmed_location().map(|(image, _)| image)
    }

    fn check(
        &self,
        candidate: Release,
        current: Release,
        clock: Reference,
        duration: Duration,
    ) -> Result<i64> {
        candidate.upgrade_from(current, self.state.highest)?;
        if self
            .state
            .floor
            .is_some_and(|floor| candidate.version < floor)
        {
            return Err(Error::Downgrade);
        }
        let utc = clock.admission_for(candidate, duration)?;
        if utc < self.state.trusted {
            return Err(Error::Time);
        }
        Ok(utc)
    }

    /// Verify and stage a package privately. This operation alone never
    /// selects a new release or changes the highest attempted build.
    pub fn stage(&mut self, package: &[u8], clock: Reference) -> Result<Release> {
        if self.probe.is_some() {
            return Err(Error::Busy);
        }
        let candidate = self.trust.verify(package, clock)?;
        let current = self.current()?;
        self.check(candidate, current, clock, Duration::ZERO)?;
        self.prepare_stage()?;
        self.disk.stage(package)?;
        Ok(candidate)
    }
}
