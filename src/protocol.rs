//! The device side of the independently versioned DN7 Agent V1 protocol.
//!
//! These state machines have no transport or secret store. Deliver replies only
//! from the authenticated channel that sent the corresponding request.

mod control;
mod enrollment;

pub use control::{
    Client, ControlEvent, Event, PinnedRelay, RouteAction, Routes, Schedule, StandbyOpen,
};
pub use enrollment::{AwaitingOwner, Enrollment};

use crate::{coordinator as local, metrics::Report};
use dn7_protocol::agent::v1::{self as wire, Body, Direction, Message};
use dn7_types::InvalidId;
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use thiserror::Error;
use uuid::Uuid;

/// Local diagnostic categories. No enrollment code, credential or payload is logged.
#[derive(Debug, Clone, Copy, Error, Eq, PartialEq)]
pub enum Error {
    /// Invalid wire representation, version or direction.
    #[error(transparent)]
    Codec(#[from] wire::CodecError),
    /// Malformed or misdirected route frame.
    #[error(transparent)]
    Route(#[from] dn7_protocol::route::v1::Error),
    /// Malformed or misdirected placement observation.
    #[error(transparent)]
    Placement(#[from] dn7_protocol::placement::v1::Error),
    /// Transition rejected by the device coordinator.
    #[error(transparent)]
    Coordinator(#[from] local::Rejection),
    /// A value could not be represented in the local identity domain.
    #[error("invalid device identity")]
    Identity(#[from] InvalidId),
    /// Unexpected, replayed or misdirected reply.
    #[error("reply does not match the active operation")]
    Mismatch,
    /// No current operation accepts this input.
    #[error("operation unavailable")]
    State,
    /// An exclusive deadline has elapsed.
    #[error("operation expired")]
    Expired,
    /// The authenticated Server declined enrollment.
    #[error("enrollment refused")]
    Refused(wire::Failure),
    /// No positive sample interval, or invalid local counter relationships.
    #[error("invalid host measurements")]
    Metrics,
}

type Result<T> = std::result::Result<T, Error>;

fn uuid(value: impl ToString) -> Result<Uuid> {
    Uuid::parse_str(&value.to_string()).map_err(|_| Error::Identity(InvalidId))
}

impl TryFrom<wire::Binding> for local::Binding {
    type Error = Error;
    fn try_from(value: wire::Binding) -> Result<Self> {
        Ok(Self {
            device: value.device_id,
            agent: uuid(value.agent_id)?.try_into()?,
        })
    }
}

impl TryFrom<local::Binding> for wire::Binding {
    type Error = Error;
    fn try_from(value: local::Binding) -> Result<Self> {
        Ok(Self {
            device_id: value.device,
            agent_id: value.agent.as_uuid().to_string().parse()?,
        })
    }
}

impl TryFrom<Report> for wire::Metrics {
    type Error = Error;
    fn try_from(report: Report) -> Result<Self> {
        let mem = report.memory;
        let fs = report.root_filesystem;
        let net = report.network;
        let metrics = Self {
            elapsed_ms: NonZeroU32::new(report.elapsed_ms.get()).ok_or(Error::Metrics)?,
            cpu_busy_bp: report.cpu_busy_bp,
            memory: wire::Memory {
                total_bytes: mem.total_bytes,
                available_bytes: mem.available_bytes,
            },
            root_filesystem: wire::Filesystem {
                total_bytes: fs.total_bytes,
                used_bytes: fs.used_bytes,
                available_bytes: fs.available_bytes,
            },
            network: wire::Network {
                received_bytes: net.received_bytes,
                sent_bytes: net.sent_bytes,
                receive_bps: net.receive_bps,
                send_bps: net.send_bps,
            },
        };
        metrics.is_valid().then_some(metrics).ok_or(Error::Metrics)
    }
}
