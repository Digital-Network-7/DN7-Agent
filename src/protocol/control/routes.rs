//! One standby proof per registered control generation. The transport owns
//! sockets and secrets. Success never confers data-plane permission.
use super::*;
use dn7_protocol::route::v1::{
    self as route, Body as RouteBody, ControlFrame, Direction as Leg, Lease, Message as Frame,
    Route as Identity, StateError,
};
use dn7_types::{RelayId, RequestId, UtcTimestamp};
use std::{
    net::{Ipv4Addr, SocketAddr, SocketAddrV4},
    num::NonZeroU64,
};

/// A dedicated, provisioned local standby identity. The caller must additionally
/// authenticate and pin the TLS leaf before sending the one-use permit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PinnedRelay {
    /// Logical Relay permitted by local provisioning.
    pub relay_id: RelayId,
    /// Approved instance of that Relay.
    pub instance_id: route::InstanceId,
    /// Dedicated standby client credential, distinct from device registration.
    pub peer_id: route::PeerId,
    /// Canonical loopback destination loaded locally.
    pub endpoint: SocketAddrV4,
}

/// A consumed one-attempt permit. Do not persist, log or retransmit the bytes.
pub struct StandbyOpen {
    /// Complete standby.open message for one verified WSS peer.
    pub bytes: Vec<u8>,
    /// Exclusive monotonic upper bound for the first exchange.
    pub deadline: Instant,
    /// Recheck at every asynchronous boundary before sending the ticket.
    pub expires_at: UtcTimestamp,
}

/// Instructions for the sole owner of the two outbound sockets.
pub enum RouteAction {
    /// No work until another observation, frame or deadline.
    Idle,
    /// Send once on the current Server control connection.
    Control(Vec<u8>),
    /// Connect to the local pinned peer exactly once.
    Open(StandbyOpen),
    /// Agent and Relay completed the approved standby proof.
    Ready,
    /// The Agent lease alone was refreshed.
    Refreshed,
    /// Cancel any in-flight dial and drop standby before sending an optional
    /// release on the registered Server control connection.
    Close(Option<Vec<u8>>),
}

/// A typed, strict dispatch from the opted-in Server control link.
pub enum ControlEvent {
    /// Ordinary Agent control traffic, including revocation.
    Agent(Event),
    /// A distinct route control message.
    Route(RouteAction),
}

enum Stage {
    Opening {
        id: RequestId,
        deadline: Instant,
        expires_at: UtcTimestamp,
    },
    Confirming {
        id: RequestId,
    },
    Ready,
    Refreshing {
        request: local::Request,
    },
}

struct Active {
    local: local::Route,
    lease: Lease,
    absolute: Option<UtcTimestamp>,
    stage: Stage,
}

/// A transport must drop this state and the pending or live standby socket
/// when the underlying control connection ends. No route survives a reconnect.
pub struct Routes {
    attempt: local::Registration,
    online: Online,
    pins: Vec<PinnedRelay>,
    placement: Option<placement::Reader>,
    origin: Instant,
    allocating: Option<(local::Request, Instant)>,
    active: Option<Active>,
    retired: Option<(Identity, Option<RequestId>)>,
    failures: u8,
}

impl Client {
    /// Opt in once after registration on a mutually authenticated Server link.
    /// The ordinary Agent decoder remains in use when standby is disabled.
    pub fn routes(
        &mut self,
        attempt: local::Registration,
        pins: PinnedRelay,
        now: Instant,
    ) -> Result<Routes> {
        self.route_owner(attempt, &[pins], false, now)
    }

    /// Require a fresh placement on each registration. Only locally approved
    /// peers can be selected. Unknown nodes cannot supply a dial address.
    pub fn scheduled_routes(
        &mut self,
        attempt: local::Registration,
        pins: &[PinnedRelay],
        now: Instant,
    ) -> Result<Routes> {
        self.route_owner(attempt, pins, true, now)
    }

    fn route_owner(
        &mut self,
        attempt: local::Registration,
        pins: &[PinnedRelay],
        scheduled: bool,
        now: Instant,
    ) -> Result<Routes> {
        let channel = self.current(attempt, now)?;
        let online = channel.online.ok_or(Error::State)?;
        if channel.routed
            || !(1..=99).contains(&pins.len())
            || pins.iter().enumerate().any(|(i, p)| {
                *p.endpoint.ip() != Ipv4Addr::LOCALHOST
                    || p.endpoint.port() == 0
                    || pins[..i].iter().any(|previous| {
                        previous.relay_id == p.relay_id
                            || previous.instance_id == p.instance_id
                            || previous.peer_id == p.peer_id
                            || previous.endpoint == p.endpoint
                    })
            })
        {
            return Err(Error::State);
        }
        channel.routed = true;
        Ok(Routes {
            attempt,
            online,
            pins: pins.to_vec(),
            placement: scheduled.then(|| placement::Reader::new(now, &self.history)),
            origin: now,
            allocating: None,
            active: None,
            retired: None,
            failures: 0,
        })
    }
}

fn state(error: StateError) -> Error {
    match error {
        StateError::Inactive => Error::Expired,
        StateError::Unmatched => Error::Mismatch,
        StateError::State => Error::State,
    }
}

fn encode(body: RouteBody, request_id: Option<RequestId>) -> Result<Vec<u8>> {
    Ok(route::encode(
        body.direction(),
        &Frame { body, request_id },
    )?)
}

/// Conservatively round down when the wall deadline is the tighter bound.
/// Any fractional millisecond of transit remains charged to the permit.
fn clamp(
    sent: Instant,
    now: Instant,
    wall: UtcTimestamp,
    absolute: UtcTimestamp,
    ttl: NonZeroU32,
) -> Result<NonZeroU32> {
    let remaining = absolute.unix_millis() - wall.unix_millis();
    if remaining <= 0 {
        return Err(Error::Expired);
    }
    let spent = now.checked_duration_since(sent).ok_or(Error::Expired)?;
    let max_ms = (spent.as_millis() + remaining as u128).min(u128::from(ttl.get()));
    let limit = NonZeroU32::new(max_ms as u32).ok_or(Error::Expired)?;
    if spent >= Duration::from_millis(limit.get().into()) {
        return Err(Error::Expired);
    }
    Ok(limit)
}

impl Routes {
    fn current(&self, client: &mut Client, now: Instant) -> Result<()> {
        let channel = client.current(self.attempt, now)?;
        if !channel.routed
            || channel
                .online
                .is_none_or(|o| o.identity != self.online.identity)
        {
            return Err(Error::Mismatch);
        }
        Ok(())
    }

    fn elapsed(&self, now: Instant) -> Result<Duration> {
        now.checked_duration_since(self.origin)
            .ok_or(Error::Expired)
    }

    /// Additional exclusive deadline for a live or connecting standby. Always
    /// observe the earlier of this and the registered client's next check.
    pub fn deadline(&self) -> Option<Instant> {
        self.route_deadline()
            .into_iter()
            .chain(self.placement.as_ref().map(placement::Reader::deadline))
            .min()
    }

    /// An I/O deadline excludes soft wakeups such as a routine schedule
    /// read. Mixing them can cancel a concurrent heartbeat or route release.
    pub fn write_deadline(&self) -> Option<Instant> {
        let lease = self.active.as_ref().map(|active| {
            let until = self.origin + active.lease.expires();
            match active.stage {
                Stage::Opening { deadline, .. } => until.min(deadline),
                _ => until,
            }
        });
        lease
            .into_iter()
            .chain(
                self.placement
                    .as_ref()
                    .and_then(placement::Reader::write_deadline),
            )
            .min()
    }

    /// Reprovision or supply a replacement before a retiring Relay goes away.
    pub fn placement_warning(&self) -> bool {
        self.placement
            .as_ref()
            .is_some_and(placement::Reader::alert)
    }

    /// Exact local profile selected by the verified assignment, while active.
    pub fn active_peer(&self) -> Option<PinnedRelay> {
        let relay = self.active.as_ref()?.lease.route().relay_id;
        self.pins.iter().copied().find(|p| p.relay_id == relay)
    }

    fn route_deadline(&self) -> Option<Instant> {
        let active = self.active.as_ref()?;
        let until = self.origin + active.lease.expires();
        Some(match active.stage {
            Stage::Opening { deadline, .. } => until.min(deadline),
            Stage::Ready => until.min(self.origin + active.lease.renew_at()),
            _ => until,
        })
    }

    /// Recheck after wakeup, before reading replies and before starting work.
    /// Only a fresh, correlated Server allocation can produce an Open action.
    pub fn poll(
        &mut self,
        client: &mut Client,
        now: Instant,
        wall: UtcTimestamp,
    ) -> Result<RouteAction> {
        self.current(client, now)?;
        let status = client.schedule(now)?.status;
        let elapsed = self.elapsed(now)?;
        let retired = self.placement.as_mut().is_some_and(|plan| plan.expire(now));
        if let Some(active) = &mut self.active {
            if retired
                || status.relay == local::Link::Unavailable
                || active.absolute.is_some_and(|at| wall >= at)
                || matches!(active.stage,Stage::Opening {deadline,expires_at,..} if now>=deadline || wall>=expires_at)
                || matches!(active.stage, Stage::Refreshing { request } if now >= request.deadline())
                || active.lease.check(elapsed).is_err()
            {
                return self.close(client, now, true, Duration::ZERO);
            }
            if matches!(active.stage, Stage::Ready) && status.refresh_due {
                let request = client.agent.request_refresh(active.local, now)?;
                let id = request.id().try_into()?;
                let refresh = active.lease.begin(id, elapsed).map_err(state)?;
                active.stage = Stage::Refreshing { request };
                return Ok(RouteAction::Control(encode(
                    RouteBody::Refresh(refresh),
                    Some(id),
                )?));
            }
        }
        if let Some(plan) = self.placement.as_mut()
            && let Some(bytes) = plan.poll(self.online.identity, now)?
        {
            return Ok(RouteAction::Control(bytes));
        }
        if self.active.is_some() {
            return Ok(RouteAction::Idle);
        }
        if self.allocating.is_some() {
            if status.relay == local::Link::Unavailable {
                return Err(Error::Expired);
            }
            return Ok(RouteAction::Idle);
        }
        if status.route_retry_at.is_some()
            || self
                .placement
                .as_ref()
                .is_some_and(|p| p.pending() || p.target(now).is_none())
        {
            return Ok(RouteAction::Idle);
        }
        let request = client.agent.request_assignment(self.online.control, now)?;
        self.allocating = Some((request, now));
        Ok(RouteAction::Control(encode(
            RouteBody::Allocate(self.online.identity),
            Some(request.id().try_into()?),
        )?))
    }

    /// Exact dispatch on this enrolled Server control generation. A route frame
    /// cannot satisfy a heartbeat or retirement request.
    pub fn control(
        &mut self,
        client: &mut Client,
        raw: &[u8],
        now: Instant,
        wall: UtcTimestamp,
    ) -> Result<ControlEvent> {
        self.current(client, now)?;
        if let Some(plan) = self.placement.as_mut()
            && plan.receive(&mut client.history, &self.pins, raw, now)?
        {
            let target = plan.target(now);
            if self
                .active
                .as_ref()
                .is_some_and(|a| Some(a.lease.route().relay_id) != target)
            {
                return self
                    .close(client, now, true, Duration::ZERO)
                    .map(ControlEvent::Route);
            }
            return Ok(ControlEvent::Route(if target.is_some() {
                RouteAction::Idle
            } else {
                RouteAction::Close(None)
            }));
        }
        match route::decode_control(Leg::AgentDown, raw)? {
            ControlFrame::Agent(message) => Ok(ControlEvent::Agent(client.apply(
                self.attempt,
                message,
                now,
            )?)),
            ControlFrame::Route(frame) => Ok(ControlEvent::Route(
                self.response(client, frame, now, wall)?,
            )),
        }
    }

    fn response(
        &mut self,
        client: &mut Client,
        frame: Frame,
        now: Instant,
        wall: UtcTimestamp,
    ) -> Result<RouteAction> {
        let id = frame.request_id;
        // A release and the response already on the wire may cross. Only
        // ignore an exact previous identity and correlation, never an epoch alone.
        if let Some((old, request)) = self.retired
            && (matches!(&frame.body, RouteBody::Revoked(route) if *route == old)
                || (id.is_some() && id == request && frame.body.route().is_none_or(|r| r == old)))
        {
            return Ok(RouteAction::Idle);
        }
        if let RouteBody::Revoked(key) = frame.body {
            if self.active.as_ref().is_none_or(|a| a.lease.route() != key) {
                return Err(Error::Mismatch);
            }
            if let Some(plan) = self.placement.as_mut() {
                plan.standby_lost(now);
            }
            return self.close(client, now, false, Duration::ZERO);
        }
        let id = id.ok_or(Error::Mismatch)?;
        if let Some((request, sent)) = self.allocating {
            if id != request.id().try_into()? {
                return Err(Error::Mismatch);
            }
            return match frame.body {
                RouteBody::Unavailable(wait) => {
                    client.agent.denied(
                        request,
                        Milliseconds::new(wait.retry_after_ms.get()),
                        now,
                    )?;
                    self.allocating = None;
                    if let Some(plan) = self.placement.as_mut() {
                        plan.refresh(now);
                    }
                    self.backoff(
                        client,
                        now,
                        Duration::from_millis(wait.retry_after_ms.get().into()),
                    )?;
                    Ok(RouteAction::Close(None))
                }
                RouteBody::Assigned(a) => self.assigned(client, request, sent, a, now, wall),
                _ => Err(Error::Mismatch),
            };
        }
        let elapsed = self.elapsed(now)?;
        let active = self.active.as_mut().ok_or(Error::Mismatch)?;
        let expected = match active.stage {
            Stage::Confirming { id } => id,
            Stage::Refreshing { request } => request.id().try_into()?,
            _ => return Err(Error::Mismatch),
        };
        if id != expected {
            return Err(Error::Mismatch);
        }
        if let RouteBody::Unavailable(wait) = frame.body {
            return self.close(
                client,
                now,
                false,
                Duration::from_millis(wait.retry_after_ms.get().into()),
            );
        }
        if self
            .placement
            .as_ref()
            .is_some_and(|p| p.target(now) != Some(active.lease.route().relay_id))
            || active.absolute.is_some_and(|at| wall >= at)
            || active.lease.check(elapsed).is_err()
        {
            return self.close(client, now, true, Duration::ZERO);
        }
        match (&active.stage, frame.body) {
            (Stage::Confirming { .. }, RouteBody::Ready(route))
                if route == active.lease.route() =>
            {
                client.agent.server_confirmed(active.local, now)?;
                active.stage = Stage::Ready;
                self.failures = 0;
                if let Some(plan) = self.placement.as_mut() {
                    plan.confirmed(&mut client.history, now);
                }
                Ok(RouteAction::Ready)
            }
            (Stage::Refreshing { request }, RouteBody::Refreshed(reply)) => {
                active.lease.accept(id, reply, elapsed).map_err(state)?;
                client.agent.refreshed(
                    *request,
                    active.local.target(),
                    Milliseconds::new(reply.ttl_ms.get()),
                    now,
                )?;
                active.absolute = None;
                active.stage = Stage::Ready;
                Ok(RouteAction::Refreshed)
            }
            _ => Err(Error::Mismatch),
        }
    }

    // Only a correlated grant for this registered generation reaches here.
    // The transport must send the release once and never use its ticket.
    fn decline(
        &mut self,
        client: &mut Client,
        request: local::Request,
        route: Identity,
        now: Instant,
    ) -> Result<RouteAction> {
        client.agent.denied(request, Milliseconds::new(1), now)?;
        self.allocating = None;
        self.retired = Some((route, None));
        Ok(RouteAction::Close(Some(encode(
            RouteBody::Release(route),
            None,
        )?)))
    }

    fn assigned(
        &mut self,
        client: &mut Client,
        request: local::Request,
        sent: Instant,
        a: route::Assigned,
        now: Instant,
        wall: UtcTimestamp,
    ) -> Result<RouteAction> {
        let r = a.route;
        if r.control != self.online.identity {
            return Err(Error::Mismatch);
        }
        if self.placement.as_ref().is_some_and(|p| {
            p.target(now) != Some(r.relay_id) || p.pending() || p.deadline() <= now
        }) {
            // A placement change and an in-flight allocation can cross.
            // Release without touching the ticket or dialing the wrong peer.
            if let Some(plan) = self.placement.as_mut() {
                plan.refresh(now);
            }
            return self.decline(client, request, r, now);
        }
        let pins = self
            .pins
            .iter()
            .find(|p| p.relay_id == r.relay_id)
            .ok_or(Error::Mismatch)?;
        if r.instance_id != pins.instance_id
            || r.peer_id != pins.peer_id
            || route::standby_endpoint(&a.relay_url)? != SocketAddr::V4(pins.endpoint)
        {
            // A scheduled node can be reprovisioned independently of the
            // locally pinned profile. Refuse the grant without disturbing
            // registration, measurements or owner revocation. Fixed-profile
            // mode has no placement exchange and keeps its strict rejection.
            let Some(plan) = self.placement.as_mut() else {
                return Err(Error::Mismatch);
            };
            plan.profile_changed(&mut client.history, now);
            return self.decline(client, request, r, now);
        }
        let ttl = clamp(sent, now, wall, a.expires_at, a.ttl_ms)?;
        let ticket = clamp(sent, now, wall, a.ticket_expires_at, a.ticket_ttl_ms)?;
        let lease = Lease::new(r, ttl, self.elapsed(sent)?, self.elapsed(now)?).map_err(state)?;
        let assignment = local::Assignment {
            id: uuid(r.route_id)?.try_into()?,
            epoch: NonZeroU64::new(r.route_epoch.get()).ok_or(Error::Mismatch)?,
            relay: r.relay_id,
            instance: uuid(r.instance_id)?.try_into()?,
        };
        client
            .agent
            .allocated(request, assignment, Milliseconds::new(ttl.get()), now)?;
        // The only transition that issues a dial consumes the grant before I/O.
        let local = client.agent.begin_standby(now)?;
        let id = Uuid::new_v4().try_into()?;
        let mut deadline = sent + Duration::from_millis(ticket.get().into());
        if let Some(stop) = self
            .placement
            .as_ref()
            .and_then(placement::Reader::hard_stop)
        {
            deadline = deadline.min(stop);
        }
        let expires_at = a.ticket_expires_at;
        let bytes = encode(
            RouteBody::Open(route::Open {
                route: r,
                ticket: a.ticket,
            }),
            Some(id),
        )?;
        self.allocating = None;
        self.active = Some(Active {
            local,
            lease,
            absolute: Some(a.expires_at),
            stage: Stage::Opening {
                id,
                deadline,
                expires_at,
            },
        });
        Ok(RouteAction::Open(StandbyOpen {
            bytes,
            deadline,
            expires_at,
        }))
    }

    /// Verify the sole application message allowed from the assigned standby
    /// socket. Verify its mTLS identity independently before calling this.
    pub fn accepted(
        &mut self,
        client: &mut Client,
        raw: &[u8],
        now: Instant,
        wall: UtcTimestamp,
    ) -> Result<RouteAction> {
        self.current(client, now)?;
        let frame = route::decode(Leg::StandbyDown, raw)?;
        let RouteBody::Accepted(proof) = frame.body else {
            return Err(Error::Mismatch);
        };
        let elapsed = self.elapsed(now)?;
        let active = self.active.as_mut().ok_or(Error::Mismatch)?;
        let Stage::Opening {
            id,
            deadline,
            expires_at,
        } = active.stage
        else {
            return Err(Error::State);
        };
        if frame.request_id != Some(id) || proof.route != active.lease.route() {
            return Err(Error::Mismatch);
        }
        if now >= deadline
            || wall >= expires_at
            || active.lease.check(elapsed).is_err()
            || self
                .placement
                .as_ref()
                .is_some_and(|p| p.target(now) != Some(active.lease.route().relay_id))
        {
            return self.close(client, now, true, Duration::ZERO);
        }
        client.agent.relay_confirmed(active.local, now)?;
        let id = Uuid::new_v4().try_into()?;
        active.stage = Stage::Confirming { id };
        Ok(RouteAction::Control(encode(
            RouteBody::Confirm(proof),
            Some(id),
        )?))
    }

    fn backoff(&mut self, client: &mut Client, now: Instant, minimum: Duration) -> Result<()> {
        client
            .agent
            .defer_route(self.online.control, self.failures, minimum, now)?;
        self.failures = self.failures.saturating_add(1);
        Ok(())
    }

    /// A lost standby never reuses a ticket. Stop before attempting release.
    pub fn lost(&mut self, client: &mut Client, now: Instant) -> Result<RouteAction> {
        self.current(client, now)?;
        self.close(client, now, true, Duration::ZERO)
    }

    fn close(
        &mut self,
        client: &mut Client,
        now: Instant,
        release: bool,
        minimum: Duration,
    ) -> Result<RouteAction> {
        let mut active = self.active.take().ok_or(Error::State)?;
        let key = active.lease.route();
        active.lease.stop();
        if release
            && let Some(plan) = self.placement.as_mut()
            && plan.target(now) == Some(key.relay_id)
        {
            plan.standby_lost(now);
        }
        let pending = match active.stage {
            Stage::Confirming { id } => Some(id),
            Stage::Refreshing { request } => Some(request.id().try_into()?),
            _ => None,
        };
        self.retired = Some((key, pending));
        if client.schedule(now)?.status.relay != local::Link::Unavailable {
            client.agent.standby_lost(active.local, now)?;
        }
        self.backoff(client, now, minimum)?;
        let bytes = if release {
            Some(encode(RouteBody::Release(key), None)?)
        } else {
            None
        };
        Ok(RouteAction::Close(bytes))
    }
}
