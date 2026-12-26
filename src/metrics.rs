//! Bounded Linux host observations for local diagnostics.
//!
//! All rates are derived from two observations with monotonic timestamps.
//! Output contains no interface names, paths, addresses or host identifiers.
//! This local representation is independent of the Server reporting protocol.

mod procfs;

use dn7_types::{BasisPoints, BitsPerSecond, ByteCount, Milliseconds};
use serde::Serialize;
use std::{collections::BTreeMap, time::Instant};
use thiserror::Error;

/// Local errors disclose no host-specific input.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum Error {
    /// A required kernel counter could not be read.
    #[error("could not read host counters")]
    Read,
    /// Input exceeded its per-source size bound.
    #[error("host counter input is too large")]
    Oversize,
    /// A counter is missing, duplicated, malformed, or outside its domain.
    #[error("invalid host counters")]
    Invalid,
    /// Two observations must be ordered and at least 1 ms apart.
    #[error("invalid sample interval")]
    Interval,
    /// Only Linux exposes the required procfs files.
    #[error("host metrics require Linux")]
    Unsupported,
}

/// How much main memory the kernel expects to be available to new applications.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Memory {
    /// Total RAM reported by MemTotal.
    pub total_bytes: ByteCount,
    /// Kernel MemAvailable estimate, including reclaimable memory.
    pub available_bytes: ByteCount,
}

/// Capacity on the root filesystem of this process's mount namespace.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Filesystem {
    /// Total space in bytes.
    pub total_bytes: ByteCount,
    /// Allocated space. Reserved free blocks do not count as allocated.
    pub used_bytes: ByteCount,
    /// Available to an unprivileged process.
    pub available_bytes: ByteCount,
}

impl Filesystem {
    /// Convert the block fields of statvfs with checked arithmetic.
    pub fn from_blocks(
        fragment_bytes: u64,
        blocks: u64,
        free: u64,
        available: u64,
    ) -> Result<Self, Error> {
        if fragment_bytes == 0 || blocks == 0 || free > blocks || available > free {
            return Err(Error::Invalid);
        }
        let total = blocks.checked_mul(fragment_bytes).ok_or(Error::Invalid)?;
        Ok(Self {
            total_bytes: ByteCount::new(total),
            used_bytes: ByteCount::new(total - free * fragment_bytes),
            available_bytes: ByteCount::new(available * fragment_bytes),
        })
    }
}

/// Aggregate counters for the current set of non-loopback interfaces.
/// An unverified or changed interface set, or a decreasing counter, suppresses both rates.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Network {
    /// Incoming bytes across all observed interfaces.
    pub received_bytes: ByteCount,
    /// Outgoing bytes across all observed interfaces.
    pub sent_bytes: ByteCount,
    /// Observed inbound rate in bits per second, when comparable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub receive_bps: Option<BitsPerSecond>,
    /// Observed outbound rate in bits per second, when comparable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub send_bps: Option<BitsPerSecond>,
}

/// Local diagnostic output. DN7 byte totals and bit rates serialize as decimal strings.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
pub struct Report {
    /// Elapsed whole milliseconds.
    pub elapsed_ms: Milliseconds,
    /// Busy CPU time, where 10,000 means 100%. Omitted on missing data, resets or no ticks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_busy_bp: Option<BasisPoints>,
    /// RAM available to applications.
    pub memory: Memory,
    /// Root filesystem.
    pub root_filesystem: Filesystem,
    /// Interface observations, unsuitable for billing.
    pub network: Network,
}

type Counters = [u64; 2];
type Interfaces = BTreeMap<Box<[u8]>, Counters>;

#[derive(PartialEq)]
enum InterfaceIdentity {
    // A caller supplying only procfs bytes retains the name-based API.
    NamesOnly,
    #[cfg(any(target_os = "linux", test))]
    Checked(Vec<std::num::NonZeroU32>),
    Unknown,
}

/// A single sample remains private until a second sample supplies a time interval.
pub struct Sample {
    at: Instant,
    network_at: Instant,
    cpu: Option<[u64; 8]>,
    memory: Memory,
    root: Filesystem,
    interfaces: Interfaces,
    identity: InterfaceIdentity,
}

impl Sample {
    /// Read one local snapshot. CPU counters are optional. This never makes a network request.
    #[cfg(target_os = "linux")]
    pub fn collect() -> Result<Self, Error> {
        use std::{fs::File, io::BufReader, os::unix::net::UnixDatagram};
        let read = |path| {
            File::open(path)
                .map(BufReader::new)
                .map_err(|_| Error::Read)
        };
        let meminfo = procfs::read_file(read("/proc/meminfo")?, procfs::MEMORY_LIMIT)?;
        let fs = rustix::fs::statvfs("/").map_err(|_| Error::Read)?;
        let root = Filesystem::from_blocks(fs.f_frsize, fs.f_blocks, fs.f_bfree, fs.f_bavail)?;
        // SIOCGIFINDEX on an unbound local socket uses the same network
        // namespace as /proc/net/dev. No connection or packet is needed.
        let socket = UnixDatagram::unbound().ok();
        // Read CPU last before timestamping it. A slow root filesystem must
        // not shift the time attributed to an earlier CPU counter snapshot.
        // V1 can omit CPU usage on restricted procfs mounts.
        let stat = read("/proc/stat")
            .and_then(procfs::read_cpu)
            .unwrap_or_default();
        Self::from_host(
            &stat,
            &meminfo,
            root,
            || procfs::read_file(read("/proc/net/dev")?, procfs::NETWORK_LIMIT),
            |name| {
                rustix::net::netdevice::name_to_index(
                    socket.as_ref()?,
                    std::str::from_utf8(name).ok()?,
                )
                .ok()
            },
        )
    }

    #[cfg(any(target_os = "linux", test))]
    fn from_host(
        cpu_line: &[u8],
        meminfo: &[u8],
        root: Filesystem,
        mut read_net: impl FnMut() -> Result<Vec<u8>, Error>,
        mut lookup: impl FnMut(&[u8]) -> Option<u32>,
    ) -> Result<Self, Error> {
        let at = Instant::now();
        // Discover names first, then bracket the actual counter read with
        // index lookups. A replacement during the read invalidates the rates.
        let before = procfs::network(&read_net()?)?;
        let indexes = procfs::indexes(&before, &mut lookup);
        let net = read_net()?;
        let network_at = Instant::now();
        let mut sample = Self::from_counters(at, procfs::cpu(cpu_line).ok(), meminfo, &net, root)?;
        sample.network_at = network_at;
        sample.identity = indexes
            .filter(|first| {
                before.keys().eq(sample.interfaces.keys())
                    && procfs::indexes(&sample.interfaces, lookup).as_ref() == Some(first)
            })
            .map_or(InterfaceIdentity::Unknown, InterfaceIdentity::Checked);
        Ok(sample)
    }

    /// Unsupported hosts never synthesize device data.
    #[cfg(not(target_os = "linux"))]
    pub fn collect() -> Result<Self, Error> {
        Err(Error::Unsupported)
    }

    /// Strictly parse the supplied aggregate CPU line, whole meminfo and net/dev sources.
    /// These buffers contain names only. Use [Self::collect] for live interface checks.
    /// All source sizes are limited. Supply block counts from [Filesystem::from_blocks].
    pub fn from_proc(
        at: Instant,
        cpu_line: &[u8],
        meminfo: &[u8],
        net: &[u8],
        root: Filesystem,
    ) -> Result<Self, Error> {
        Self::from_counters(at, Some(procfs::cpu(cpu_line)?), meminfo, net, root)
    }

    fn from_counters(
        at: Instant,
        cpu: Option<[u64; 8]>,
        meminfo: &[u8],
        net: &[u8],
        root: Filesystem,
    ) -> Result<Self, Error> {
        if root.total_bytes.get() == 0
            || root
                .used_bytes
                .get()
                .checked_add(root.available_bytes.get())
                .is_none_or(|n| n > root.total_bytes.get())
        {
            return Err(Error::Invalid);
        }
        Ok(Self {
            at,
            network_at: at,
            cpu,
            memory: procfs::memory(meminfo)?,
            root,
            interfaces: procfs::network(net)?,
            identity: InterfaceIdentity::NamesOnly,
        })
    }

    /// Calculate utilization and rates over the interval, taking capacities from this sample.
    pub fn since(&self, previous: &Self) -> Result<Report, Error> {
        let elapsed = self
            .at
            .checked_duration_since(previous.at)
            .ok_or(Error::Interval)?;
        let ms = u32::try_from(elapsed.as_millis()).map_err(|_| Error::Interval)?;
        if ms == 0 {
            return Err(Error::Interval);
        }
        let totals = aggregate(self.interfaces.values().copied()).ok_or(Error::Invalid)?;
        let deltas =
            if self.identity == InterfaceIdentity::Unknown || self.identity != previous.identity {
                None
            } else {
                network_deltas(&self.interfaces, &previous.interfaces)
            };
        let network_elapsed = self.network_at.checked_duration_since(previous.network_at);
        let rate = |n: u64| {
            let bits_per_sec =
                (u128::from(n) * 8_000_000_000).checked_div(network_elapsed?.as_nanos())?;
            u64::try_from(bits_per_sec).ok().map(BitsPerSecond::new)
        };
        Ok(Report {
            elapsed_ms: Milliseconds::new(ms),
            cpu_busy_bp: self
                .cpu
                .as_ref()
                .zip(previous.cpu.as_ref())
                .and_then(|(now, before)| cpu_busy(now, before)),
            memory: self.memory,
            root_filesystem: self.root,
            network: Network {
                received_bytes: ByteCount::new(totals[0]),
                sent_bytes: ByteCount::new(totals[1]),
                receive_bps: deltas.and_then(|d| rate(d[0])),
                send_bps: deltas.and_then(|d| rate(d[1])),
            },
        })
    }
}

fn cpu_busy(current: &[u64; 8], previous: &[u64; 8]) -> Option<BasisPoints> {
    // Guest ticks are already included in user/nice. Count idle and iowait
    // as non-busy. A decrease in any individual field invalidates this interval.
    let mut total = 0u128;
    let mut idle = 0u128;
    for (i, (&a, &b)) in current.iter().zip(previous).enumerate() {
        let ticks = u128::from(a.checked_sub(b)?);
        total += ticks;
        if matches!(i, 3 | 4) {
            idle += ticks;
        }
    }
    let bp = ((total - idle) * 10_000 + total / 2).checked_div(total)?;
    BasisPoints::try_from(u16::try_from(bp).ok()?).ok()
}

fn aggregate(mut counters: impl Iterator<Item = Counters>) -> Option<Counters> {
    counters.try_fold([0u64, 0], |[rx, tx], [a, b]| {
        Some([rx.checked_add(a)?, tx.checked_add(b)?])
    })
}

fn network_deltas(new: &Interfaces, old: &Interfaces) -> Option<Counters> {
    if new.len() != old.len() {
        return None;
    }
    let mut deltas = [0u64; 2];
    for (name, current) in new {
        let previous = old.get(name)?;
        for i in 0..2 {
            deltas[i] = deltas[i].checked_add(current[i].checked_sub(previous[i])?)?;
        }
    }
    Some(deltas)
}

#[cfg(test)]
mod tests;
