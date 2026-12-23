//! Local event keys. The transport must authenticate and correlate each reply
//! before submitting these values. No wire format is implied by these types.

use dn7_types::{DeviceId, InvalidId, RelayId};
use std::{num::NonZeroU64, time::Instant};
use uuid::{Uuid, Variant, Version};

macro_rules! id {
    ($name:ident, $doc:literal) => {
        #[doc = $doc]
        #[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
        pub struct $name(Uuid);

        impl TryFrom<Uuid> for $name {
            type Error = InvalidId;

            fn try_from(value: Uuid) -> Result<Self, Self::Error> {
                if value.get_variant() != Variant::RFC4122
                    || value.get_version() != Some(Version::Random)
                {
                    return Err(InvalidId);
                }
                Ok(Self(value))
            }
        }
        impl $name {
            /// Borrow the validated identifier.
            pub fn as_uuid(&self) -> &Uuid {
                &self.0
            }
        }
    };
}

id!(AgentId, "One installation, replaced on re-enrollment.");
id!(ControlId, "One authenticated Server connection.");
id!(AssignmentId, "One Server-issued assignment.");
id!(
    RelayInstanceId,
    "One running Relay instance, distinct from its logical node."
);

/// An installation paired to a specific DN7 device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Binding {
    /// Server-approved installation.
    pub agent: AgentId,
    /// Logical device retained on a confirmed re-install.
    pub device: DeviceId,
}

/// One short-lived local confirmation attempt. A pairing code cannot create a binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pairing(pub(super) Uuid);

impl Pairing {
    /// Match the authenticated confirmation to this attempt.
    pub fn id(self) -> Uuid {
        self.0
    }
}

/// One attempt to authenticate to the Server from this boot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Registration {
    pub(super) binding: Binding,
    pub(super) boot: Uuid,
    pub(super) id: Uuid,
}

impl Registration {
    /// Local boot identifier. Never restored from disk.
    pub fn boot(self) -> Uuid {
        self.boot
    }
    /// Changes on every reconnect.
    pub fn attempt(self) -> Uuid {
        self.id
    }
    /// Device identity to authenticate to Server.
    pub fn binding(self) -> Binding {
        self.binding
    }
}

/// A control handle is valid only while its exact Server connection lives.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Control {
    pub(super) registration: Registration,
    pub(super) id: ControlId,
}

impl Control {
    /// Server-issued connection identifier.
    pub fn id(self) -> ControlId {
        self.id
    }
    /// Includes the installation, boot and local connection attempt.
    pub fn registration(self) -> Registration {
        self.registration
    }
}

/// Exact routing identity. The standby credential and endpoint are separate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Assignment {
    /// Unique assignment identifier.
    pub id: AssignmentId,
    /// Increasing route generation for the installation.
    pub epoch: NonZeroU64,
    /// Logical node.
    pub relay: RelayId,
    /// Approved process on that node.
    pub instance: RelayInstanceId,
}

/// A request to allocate a route or refresh an existing one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub(super) id: Uuid,
    pub(super) control: Control,
    pub(super) sent: Instant,
    pub(super) refresh: Option<Assignment>,
}

impl Request {
    /// Correlation identifier generated once per request.
    pub fn id(self) -> Uuid {
        self.id
    }
    /// Exact control link on which this request can be sent.
    pub fn control(self) -> Control {
        self.control
    }
    pub(crate) fn deadline(self) -> Instant {
        self.sent + super::RESPONSE_LIMIT
    }
    /// Existing assignment for a refresh, absent on a new allocation.
    pub fn refresh(self) -> Option<Assignment> {
        self.refresh
    }
}

/// Correlates events for one standby connection. It never grants SSH access.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Route {
    pub(super) control: Control,
    pub(super) target: Assignment,
}

impl Route {
    /// Control incarnation to which this route belongs.
    pub fn control(self) -> Control {
        self.control
    }
    /// Exact assignment and Relay instance.
    pub fn target(self) -> Assignment {
        self.target
    }
}

/// Lifecycle of the local device identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Enrollment {
    /// Cannot contact a Relay or authenticate a bound session.
    Unpaired,
    /// Waiting for account confirmation on the Server.
    Pending,
    /// Confirmed binding.
    Bound,
    /// Re-pairing is required. No automatic reconnect.
    Revoked,
}

/// Reachability of the Server, independent of Relay availability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Presence {
    /// No definitive result since boot.
    Unknown,
    /// Authenticated control connection with a live heartbeat.
    Online,
    /// Disconnect, timeout or revoked installation.
    Offline,
}

/// Whether an assigned Relay can accept new session requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// No current route.
    Unassigned,
    /// Registration or one of the two confirmations is outstanding.
    Connecting,
    /// Relay and Server both confirmed the current standby.
    Ready,
    /// Stop admitting new sessions.
    Draining,
    /// Route expired or lost.
    Unavailable,
}

/// Local status at one observation time. Even a ready link requires per-session authorization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Status {
    /// State of device enrollment.
    pub enrollment: Enrollment,
    /// Control connection reachability.
    pub presence: Presence,
    /// State of the standby connection.
    pub relay: Link,
    /// A verified route that can receive new work.
    pub ready: Option<Route>,
    /// A live route needs a refresh request now.
    pub refresh_due: bool,
    /// Earliest time a Server registration may be retried after failure.
    pub retry_at: Option<Instant>,
    /// Earliest fresh route request after Server declined a route.
    pub route_retry_at: Option<Instant>,
    /// Earliest outstanding timer, including heartbeat expiry and route refresh.
    pub next_check: Option<Instant>,
}
