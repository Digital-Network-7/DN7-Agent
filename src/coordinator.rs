//! Single owner of admission to the Server and Relay control connections.
//!
//! All methods use one monotonic clock supplied by the caller. An I/O owner
//! must wake by the next deadline, recheck before dispatching work, and drop
//! sockets whose handles are no longer current. Network adapters own secrets
//! and supply only independently authenticated replies here.

mod model;
pub(crate) mod retry;
mod timers;
pub use model::*;

use dn7_types::Milliseconds;
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use thiserror::Error;
use uuid::Uuid;

const RESPONSE_LIMIT: Duration = Duration::from_secs(10);
const DEFAULT_PERIOD: NonZeroU32 = NonZeroU32::new(30_000).unwrap();
const STABLE_CONTROL: Duration = Duration::from_secs(30);

/// A rejection never selects another Relay or recovers a historical route.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum Rejection {
    /// Unpaired or revoked installation.
    #[error("a confirmed device binding is required")]
    NotBound,
    /// The Server's retry deadline is still in force.
    #[error("registration deferred")]
    Backoff,
    /// A local command cannot run in this phase.
    #[error("invalid lifecycle transition")]
    State,
    /// A callback belongs to an inactive attempt or old routing generation.
    #[error("stale event")]
    Stale,
    /// A time budget was empty, expired or unrepresentable.
    #[error("invalid or expired time budget")]
    Expired,
    /// A regressing monotonic clock invalidates pending work.
    #[error("monotonic clock regressed")]
    Clock,
}

type Result<T> = std::result::Result<T, Rejection>;

#[derive(Clone, Copy)]
enum Identity {
    Unpaired,
    Pending(Pairing, Instant),
    Bound(Binding),
    Revoked,
}

#[derive(Clone, Copy)]
enum Server {
    Unknown,
    Offline {
        retry_at: Instant,
    },
    Connecting {
        attempt: Registration,
        until: Instant,
    },
    Online {
        link: Control,
        since: Instant,
        idle: Duration,
        until: Instant,
    },
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    Allocated,
    Registering {
        relay: bool,
        server: bool,
        until: Instant,
    },
    Ready,
    Draining,
}

struct Standby {
    key: Route,
    until: Instant,
    refresh_at: Instant,
    phase: Phase,
}

impl Standby {
    fn link(&self) -> Link {
        match self.phase {
            Phase::Allocated | Phase::Registering { .. } => Link::Connecting,
            Phase::Ready => Link::Ready,
            Phase::Draining => Link::Draining,
        }
    }
}

/// No sockets, credentials or prior assignments can be deserialized into this owner.
pub struct Agent {
    boot: Uuid,
    identity: Identity,
    server: Server,
    failures: u8,
    last: Instant,
    highest_epoch: u64,
    pending: Option<Request>,
    route_retry_at: Option<Instant>,
    standby: Option<Standby>,
    unavailable: bool,
}

impl Agent {
    /// Start one process with a fresh boot ID and an optional trusted binding.
    /// A binding is a reference to an installation, never proof of possession.
    pub fn start(binding: Option<Binding>, now: Instant) -> Self {
        Self {
            boot: Uuid::new_v4(),
            identity: binding.map_or(Identity::Unpaired, Identity::Bound),
            server: Server::Unknown,
            failures: 0,
            last: now,
            highest_epoch: 0,
            pending: None,
            route_retry_at: None,
            standby: None,
            unavailable: false,
        }
    }

    /// Start a local pairing attempt, expiring no later than the supplied budget.
    pub fn begin_pairing(&mut self, ttl: Milliseconds, now: Instant) -> Result<Pairing> {
        self.advance(now)?;
        if !matches!(self.identity, Identity::Unpaired) {
            return Err(Rejection::State);
        }
        let expires = expiry(now, ttl, now)?;
        let attempt = Pairing(Uuid::new_v4());
        self.identity = Identity::Pending(attempt, expires);
        Ok(attempt)
    }

    /// Apply a verified Server confirmation after the account owner approves pairing.
    pub fn paired(&mut self, attempt: Pairing, binding: Binding, now: Instant) -> Result<()> {
        self.advance(now)?;
        if !matches!(self.identity, Identity::Pending(expected, _) if expected == attempt) {
            return Err(Rejection::Stale);
        }
        self.identity = Identity::Bound(binding);
        Ok(())
    }

    /// Invalidate all in-memory handles. The caller must also remove the credential,
    /// close live sockets and require explicit re-enrollment with a new identity.
    pub fn revoke(&mut self, binding: Binding) -> Result<()> {
        if !matches!(self.identity, Identity::Bound(current) if current == binding) {
            return Err(Rejection::Stale);
        }
        self.identity = Identity::Revoked;
        self.server = Server::Unknown;
        self.invalidate();
        Ok(())
    }

    /// The first and only legal control dial after a bound boot targets Server.
    pub fn register(&mut self, now: Instant) -> Result<Registration> {
        self.advance(now)?;
        let Identity::Bound(binding) = self.identity else {
            return Err(Rejection::NotBound);
        };
        match self.server {
            Server::Offline { retry_at } if now < retry_at => return Err(Rejection::Backoff),
            Server::Unknown | Server::Offline { .. } => {}
            _ => return Err(Rejection::State),
        }
        let attempt = Registration {
            binding,
            boot: self.boot,
            id: Uuid::new_v4(),
        };
        self.server = Server::Connecting {
            attempt,
            until: now + RESPONSE_LIMIT,
        };
        Ok(attempt)
    }

    /// Accept an authenticated control connection from this exact attempt.
    pub fn registered(
        &mut self,
        attempt: Registration,
        id: ControlId,
        now: Instant,
    ) -> Result<Control> {
        self.registered_with_period(attempt, id, DEFAULT_PERIOD, now)
    }

    /// Use the authenticated Server interval. Three missed heartbeats end
    /// this control incarnation, without affecting the next registration.
    pub fn registered_with_period(
        &mut self,
        attempt: Registration,
        id: ControlId,
        heartbeat_ms: NonZeroU32,
        now: Instant,
    ) -> Result<Control> {
        self.advance(now)?;
        let idle = Duration::from_millis(u64::from(heartbeat_ms.get()) * 3);
        if !matches!(self.server, Server::Connecting { attempt: expected, .. } if expected == attempt)
        {
            return Err(Rejection::Stale);
        }
        let link = Control {
            registration: attempt,
            id,
        };
        self.server = Server::Online {
            link,
            since: now,
            idle,
            until: now + idle,
        };
        self.unavailable = false;
        Ok(link)
    }

    /// Report a transient connection failure. Invalidated identities use [Self::revoke].
    pub fn registration_failed(
        &mut self,
        attempt: Registration,
        retry_after: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        if !matches!(self.server, Server::Connecting { attempt: expected, .. } if expected == attempt)
        {
            return Err(Rejection::Stale);
        }
        self.lose_control(now, duration(retry_after));
        Ok(())
    }

    /// Record an authenticated heartbeat from the current connection.
    /// This never extends route validity.
    pub fn heartbeat(&mut self, control: Control, now: Instant) -> Result<()> {
        self.advance(now)?;
        self.authorize(control)?;
        if let Server::Online { until, idle, .. } = &mut self.server {
            *until = now + *idle;
        }
        Ok(())
    }

    /// Immediately invalidate all standby and request handles for the lost control link.
    pub fn disconnected(
        &mut self,
        control: Control,
        retry_after: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        self.authorize(control)?;
        self.lose_control(now, duration(retry_after));
        Ok(())
    }

    /// Ask the current Server to select a new route. Reassignment retires
    /// the previous standby immediately. No cached fallback is available.
    pub fn request_assignment(&mut self, control: Control, now: Instant) -> Result<Request> {
        self.advance(now)?;
        self.authorize(control)?;
        if self.route_retry_at.is_some_and(|at| now < at) {
            return Err(Rejection::Backoff);
        }
        self.invalidate();
        self.unavailable = false;
        Ok(self.request(control, None, now))
    }

    /// Ask to refresh the current ready route. The original deadline stays in force.
    pub fn request_refresh(&mut self, route: Route, now: Instant) -> Result<Request> {
        self.advance(now)?;
        if self.pending.is_some() || self.current(route)?.phase != Phase::Ready {
            return Err(Rejection::State);
        }
        Ok(self.request(route.control, Some(route.target), now))
    }

    /// Accept a fresh allocation. Transit time counts against the TTL.
    /// The trusted transport must also clamp the TTL to the absolute expiry.
    pub fn allocated(
        &mut self,
        request: Request,
        target: Assignment,
        ttl: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        if self.pending != Some(request)
            || request.refresh.is_some()
            || target.epoch.get() <= self.highest_epoch
        {
            return Err(Rejection::Stale);
        }
        self.pending = None;
        self.highest_epoch = target.epoch.get();
        self.unavailable = true;
        let until = expiry(request.sent, ttl, now)?;
        self.standby = Some(Standby {
            key: Route {
                control: request.control,
                target,
            },
            until,
            refresh_at: refresh_at(request.sent, until),
            phase: Phase::Allocated,
        });
        self.unavailable = false;
        Ok(())
    }

    /// Complete a correlated refresh before both deadlines without creating a new dial.
    pub fn refreshed(
        &mut self,
        request: Request,
        target: Assignment,
        ttl: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        if self.pending != Some(request) || request.refresh != Some(target) {
            return Err(Rejection::Stale);
        }
        self.pending = None;
        let route = Route {
            control: request.control,
            target,
        };
        let Ok(until) = expiry(request.sent, ttl, now) else {
            self.invalidate();
            return Err(Rejection::Expired);
        };
        let current = self.current(route)?;
        if current.phase != Phase::Ready {
            return Err(Rejection::State);
        }
        current.until = until;
        current.refresh_at = refresh_at(request.sent, until);
        Ok(())
    }

    /// Mark the unique standby dial as started. Consume its grant before I/O.
    /// A failed connection must go back to Server for a new allocation.
    pub fn begin_standby(&mut self, now: Instant) -> Result<Route> {
        self.advance(now)?;
        let active = self.standby.as_mut().ok_or(Rejection::State)?;
        if active.phase != Phase::Allocated {
            return Err(Rejection::State);
        }
        active.phase = Phase::Registering {
            relay: false,
            server: false,
            until: now + RESPONSE_LIMIT,
        };
        Ok(active.key)
    }

    /// Relay confirmed the standby and its own identity was checked.
    pub fn relay_confirmed(&mut self, route: Route, now: Instant) -> Result<()> {
        self.confirm(route, true, now)
    }

    /// Server confirmed this exact route after the Relay registered it.
    pub fn server_confirmed(&mut self, route: Route, now: Instant) -> Result<()> {
        self.confirm(route, false, now)
    }

    /// A planned drain denies new work and discards any pending refresh.
    pub fn drain(&mut self, route: Route, now: Instant) -> Result<()> {
        self.advance(now)?;
        self.current(route)?.phase = Phase::Draining;
        self.pending = None;
        Ok(())
    }

    /// A failed or lost standby must never be redialed using the old grant.
    pub fn standby_lost(&mut self, route: Route, now: Instant) -> Result<()> {
        self.advance(now)?;
        self.current(route)?;
        self.invalidate();
        Ok(())
    }

    fn request(&mut self, control: Control, refresh: Option<Assignment>, sent: Instant) -> Request {
        let request = Request {
            id: Uuid::new_v4(),
            control,
            refresh,
            sent,
        };
        self.pending = Some(request);
        request
    }

    fn confirm(&mut self, route: Route, from_relay: bool, now: Instant) -> Result<()> {
        self.advance(now)?;
        let active = self.current(route)?;
        let Phase::Registering { relay, server, .. } = &mut active.phase else {
            return Err(Rejection::State);
        };
        if from_relay {
            *relay = true
        } else {
            *server = true
        }
        if *relay && *server {
            active.phase = Phase::Ready
        }
        Ok(())
    }

    fn current(&mut self, route: Route) -> Result<&mut Standby> {
        self.standby
            .as_mut()
            .filter(|s| s.key == route)
            .ok_or(Rejection::Stale)
    }

    fn authorize(&self, control: Control) -> Result<()> {
        if matches!(self.server, Server::Online { link, .. } if link == control) {
            Ok(())
        } else {
            Err(Rejection::Stale)
        }
    }

    fn invalidate(&mut self) {
        self.standby = None;
        self.pending = None;
        self.unavailable = true;
    }

    fn lose_control(&mut self, now: Instant, minimum: Duration) {
        if matches!(self.server, Server::Online { since, .. } if now.saturating_duration_since(since) >= STABLE_CONTROL)
        {
            self.failures = 0;
        }
        let delay = retry::delay(self.failures, minimum);
        self.server = Server::Offline {
            retry_at: now + delay,
        };
        self.failures = self.failures.saturating_add(1);
        self.invalidate();
    }
}

fn duration(ttl: Milliseconds) -> Duration {
    Duration::from_millis(ttl.get().into())
}

fn expiry(sent: Instant, ttl: Milliseconds, now: Instant) -> Result<Instant> {
    sent.checked_add(duration(ttl))
        .filter(|deadline| *deadline > now)
        .ok_or(Rejection::Expired)
}

fn refresh_at(sent: Instant, until: Instant) -> Instant {
    sent + until.duration_since(sent) / 2
}
