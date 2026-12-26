//! Offline verification of independently supplied Agent releases.
//!
//! No embedded trust roots, transport, process launch or installation. The
//! owner supplies a channel key and an independently trusted clock reference.

mod elf;
mod manifest;
#[cfg(unix)]
mod storage;
#[cfg(unix)]
pub use storage::{Admission, Failure, Health, Image, Progress, Slots, Trial, Work};

use dn7_types::UtcTimestamp;
use ed25519_dalek::VerifyingKey;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use thiserror::Error;

/// Bound a complete offline package before buffering it.
pub const MAX_PACKAGE_BYTES: usize = MAX_IMAGE + MAX_MANIFEST + 132;
const MAX_IMAGE: usize = 32 * 1024 * 1024;
const MAX_MANIFEST: usize = 4096;

/// Only agent-specific diagnostics are returned. Never echo downloaded input.
#[derive(Clone, Copy, Debug, Eq, Error, PartialEq)]
pub enum Error {
    /// Incomplete, oversized or ambiguous input.
    #[error("invalid release package")]
    Package,
    /// Unknown signing identity or invalid signature.
    #[error("release authentication failed")]
    Signature,
    /// A signed release is outside the local compatibility policy.
    #[error("incompatible release")]
    Compatibility,
    /// A digest, byte count or static Linux executable check failed.
    #[error("invalid release image")]
    Image,
    /// Expired, not yet valid or missing trustworthy time.
    #[error("cannot establish release validity")]
    Time,
    /// Replayed build, previous failure or version downgrade.
    #[error("release does not advance the installation")]
    Downgrade,
    /// Another supervisor or active operation prevents a change.
    #[error("release operation is busy")]
    Busy,
    /// Available storage cannot cover staging and the recovery reserve.
    #[error("insufficient space for release")]
    Space,
    /// A bounded file buffer could not be reserved.
    #[error("insufficient memory for release")]
    Memory,
    /// Unsafe permissions, an invalid record or an uncertain write.
    #[error("cannot verify release storage")]
    Storage,
    /// The requested image or trial was superseded.
    #[error("release operation is stale")]
    Stale,
}

type Result<T> = std::result::Result<T, Error>;

/// A caller selects one channel and its independently provisioned public key.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Channel {
    /// Approved production builds.
    Stable,
    /// Explicitly selected test builds.
    Test,
}

/// An authenticated release. These facts convey no device or session authority.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Release {
    version: [u16; 3],
    build: u64,
    channel: Channel,
    digest: [u8; 32],
    length: usize,
    issued: UtcTimestamp,
    expires: UtcTimestamp,
}

impl Release {
    /// Three numeric components compatible with the Agent V1 registration.
    pub fn version(self) -> [u16; 3] {
        self.version
    }

    /// Positive, independently increasing release number.
    pub fn build(self) -> u64 {
        self.build
    }

    /// Check the known good release and the highest attempted build, including failures.
    pub fn upgrade_from(self, current: Self, highest: u64) -> Result<()> {
        if self.channel != current.channel {
            return Err(Error::Compatibility);
        }
        if self.version < current.version || self.build <= highest.max(current.build) {
            return Err(Error::Downgrade);
        }
        Ok(())
    }
}

/// A recent UTC observation from an independent trusted source, paired with
/// its local monotonic instant. Never derive this from the package or mirror.
#[derive(Clone, Copy)]
pub struct Reference {
    utc: UtcTimestamp,
    at: Instant,
}

impl Reference {
    /// Supply a trusted observation for this process. Never restore across boots.
    pub fn new(utc: UtcTimestamp, at: Instant) -> Self {
        Self { utc, at }
    }

    fn admission(self, release: Release) -> Result<i64> {
        self.admission_for(release, Duration::ZERO)
    }

    fn admission_for(self, release: Release, duration: Duration) -> Result<i64> {
        let ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Error::Time)?
            .as_millis();
        let wall = UtcTimestamp::from_unix_millis(i64::try_from(ms).map_err(|_| Error::Time)?)
            .map_err(|_| Error::Time)?;
        self.check_for(release, wall, Instant::now(), duration)
    }

    fn check_for(
        self,
        release: Release,
        wall: UtcTimestamp,
        now: Instant,
        duration: Duration,
    ) -> Result<i64> {
        let trusted = self.check(release, wall, now)?;
        if !duration.is_zero() {
            // The same strict checks must still pass at the projected end.
            // Persist only the observation made now, never the projection.
            let end = now.checked_add(duration).ok_or(Error::Time)?;
            let ms = i64::try_from(duration.as_millis()).map_err(|_| Error::Time)?;
            let later = wall.unix_millis().checked_add(ms).ok_or(Error::Time)?;
            let projected = UtcTimestamp::from_unix_millis(later).map_err(|_| Error::Time)?;
            self.check(release, projected, end)?;
        }
        Ok(trusted)
    }

    fn check(self, release: Release, wall: UtcTimestamp, now: Instant) -> Result<i64> {
        let elapsed = now.checked_duration_since(self.at).ok_or(Error::Time)?;
        if elapsed > Duration::from_secs(300) {
            return Err(Error::Time);
        }
        let trusted = self.utc.unix_millis() + elapsed.as_millis() as i64;
        let wall = wall.unix_millis();
        // Tolerance never extends either end of the signed validity interval.
        if wall.abs_diff(trusted) > 2_000
            || wall.min(trusted) < release.issued.unix_millis()
            || wall.max(trusted) >= release.expires.unix_millis()
        {
            return Err(Error::Time);
        }
        Ok(trusted)
    }
}

/// Channel-specific trust provided by the future installation owner.
pub struct Trust {
    key: VerifyingKey,
    channel: Channel,
}

impl Trust {
    /// Pin a provisioned Ed25519 key. A package can never supply this key.
    pub fn new(channel: Channel, key: [u8; 32]) -> Result<Self> {
        let key = VerifyingKey::from_bytes(&key).map_err(|_| Error::Signature)?;
        if key.is_weak() {
            return Err(Error::Signature);
        }
        Ok(Self { channel, key })
    }

    /// Check both signatures, the exact release policy, image format and freshness.
    /// Run on a dedicated worker, outside the connection and heartbeat loop.
    pub fn verify(&self, package: &[u8], clock: Reference) -> Result<Release> {
        let release = self.authenticate(package)?;
        clock.admission(release)?;
        Ok(release)
    }
}

#[cfg(test)]
mod tests;
