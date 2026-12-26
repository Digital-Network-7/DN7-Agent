use super::*;
mod placement;
mod routes;
use dn7_types::{Milliseconds, SequenceNumber};
pub use routes::{ControlEvent, PinnedRelay, RouteAction, Routes, StandbyOpen};

/// Accepted transitions. A refused or revoked link must be closed immediately.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Event {
    /// Server authenticated this boot and assigned a fresh control identity.
    Registered,
    /// Server accepted exactly one outstanding heartbeat.
    Received,
    /// Retire the device identity and stop retrying.
    Revoked,
    /// Only a busy response permits an automatic retry.
    Refused(wire::Failure),
}

/// A single observation. Sample again before acting on a timer.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub struct Schedule {
    /// Deadline and status from the device coordinator.
    pub status: local::Status,
    /// Local handle for the one valid transport. Close all others.
    pub attempt: Option<local::Registration>,
    /// When to report next. Absent while a reply is outstanding.
    pub heartbeat_at: Option<Instant>,
    /// Requires explicit intervention before reconnecting.
    pub halted: bool,
}

#[derive(Clone, Copy)]
struct Online {
    control: local::Control,
    identity: wire::Control,
    period: Duration,
    next: Instant,
    seq: u64,
}

struct Channel {
    attempt: local::Registration,
    pending: Option<Message>,
    online: Option<Online>,
    routed: bool,
}

/// One device process. A transient reconnect retains the boot identifier but
/// invalidates the control handle, pending request and heartbeat sequence.
pub struct Client {
    agent: local::Agent,
    channel: Option<Channel>,
    supports_metrics: bool,
    history: placement::History,
    halted: bool,
}

impl Client {
    /// Load a binding whose separate installation credential is available.
    pub fn new(binding: local::Binding, supports_metrics: bool, now: Instant) -> Self {
        Self {
            agent: local::Agent::start(Some(binding), now),
            channel: None,
            supports_metrics,
            history: placement::History::default(),
            halted: false,
        }
    }

    /// Enforce timeouts before inspecting the next operation.
    pub fn schedule(&mut self, now: Instant) -> Result<Schedule> {
        let status = self
            .agent
            .status(now)
            .inspect_err(|_| self.channel = None)?;
        if status.presence == local::Presence::Offline {
            self.channel = None;
        }
        let heartbeat_at = self
            .channel
            .as_ref()
            .filter(|ch| ch.pending.is_none())
            .and_then(|ch| ch.online.map(|on| on.next));
        Ok(Schedule {
            status,
            attempt: self.channel.as_ref().map(|ch| ch.attempt),
            heartbeat_at,
            halted: self.halted,
        })
    }

    /// Exclusive hard bound for a control write, independent of routine wakeups.
    /// Also enforce the active route's write bound if standby is enabled.
    pub fn write_deadline(&mut self, now: Instant) -> Result<Instant> {
        let state = self.schedule(now)?;
        state.attempt.ok_or(Error::Expired)?;
        self.agent.write_deadline().ok_or(Error::Expired)
    }

    /// Begin one connection to Server. Associate the returned handle with the
    /// transport itself, including any outstanding handshake, until it closes.
    pub fn register(&mut self, now: Instant) -> Result<(local::Registration, Vec<u8>)> {
        if self.schedule(now)?.halted {
            return Err(Error::State);
        }
        let attempt = self.agent.register(now)?;
        let message = Message {
            request_id: Some(attempt.attempt().try_into()?),
            body: Body::Register(wire::Register {
                binding: attempt.binding().try_into()?,
                boot_id: attempt.boot().to_string().parse()?,
                software_version: env!("CARGO_PKG_VERSION").to_owned(),
                supports_metrics: self.supports_metrics,
            }),
        };
        let bytes = wire::encode(Direction::ControlRequest, &message)?;
        self.channel = Some(Channel {
            attempt,
            pending: Some(message),
            online: None,
            routed: false,
        });
        Ok((attempt, bytes))
    }

    fn current(&mut self, attempt: local::Registration, now: Instant) -> Result<&mut Channel> {
        self.schedule(now)?;
        self.channel
            .as_mut()
            .filter(|ch| ch.attempt == attempt)
            .ok_or(Error::Mismatch)
    }

    /// Send at most one report at a time. Unsupported, reset or missing
    /// observations do not interrupt reachability. A sequence is never reused.
    pub fn heartbeat(
        &mut self,
        attempt: local::Registration,
        report: Option<Report>,
        now: Instant,
    ) -> Result<Vec<u8>> {
        let enabled = self.supports_metrics;
        let channel = self.current(attempt, now)?;
        let online = channel.online.as_mut().ok_or(Error::State)?;
        if now < online.next || channel.pending.is_some() {
            return Err(Error::State);
        }
        let metrics = if enabled {
            report.map(TryInto::try_into).transpose()?
        } else {
            None
        };
        let seq = online.seq.checked_add(1).ok_or(Error::State)?;
        let message = Message {
            request_id: Some(Uuid::new_v4().try_into()?),
            body: Body::Heartbeat(wire::Heartbeat {
                control: online.identity,
                seq: SequenceNumber::new(seq),
                metrics,
            }),
        };
        let bytes = wire::encode(Direction::ControlRequest, &message)?;
        online.next = now + online.period;
        online.seq = seq;
        channel.pending = Some(message);
        Ok(bytes)
    }

    /// Apply a message from this exact authenticated channel. A transport must
    /// close and call [Self::disconnected] on protocol violation. A late event
    /// on an older handle cannot close or update its replacement.
    pub fn receive(
        &mut self,
        attempt: local::Registration,
        raw: &[u8],
        now: Instant,
    ) -> Result<Event> {
        let message = wire::decode(Direction::ControlReply, raw)?;
        self.apply(attempt, message, now)
    }

    fn apply(
        &mut self,
        attempt: local::Registration,
        message: Message,
        now: Instant,
    ) -> Result<Event> {
        let channel = self.current(attempt, now)?;
        let online = channel.online;
        if let Body::Revoked(identity) = message.body {
            if online.is_none_or(|on| on.identity != identity) {
                return Err(Error::Mismatch);
            }
            self.agent.revoke(attempt.binding())?;
            self.channel = None;
            self.halted = true;
            return Ok(Event::Revoked);
        }
        if channel
            .pending
            .as_ref()
            .is_none_or(|req| !message.is_reply_to(req))
        {
            return Err(Error::Mismatch);
        }
        match (message.body, online) {
            (Body::Registered(reply), None) => {
                let period = Duration::from_millis(u64::from(reply.heartbeat_ms.get()));
                let control = self.agent.registered_with_period(
                    attempt,
                    uuid(reply.control.control_id)?.try_into()?,
                    reply.heartbeat_ms,
                    now,
                )?;
                self.channel = Some(Channel {
                    attempt,
                    pending: None,
                    routed: false,
                    online: Some(Online {
                        control,
                        identity: reply.control,
                        period,
                        next: now + period,
                        seq: 0,
                    }),
                });
                Ok(Event::Registered)
            }
            (Body::Received(_), Some(on)) => {
                channel.pending = None;
                self.agent.heartbeat(on.control, now)?;
                Ok(Event::Received)
            }
            (Body::ControlError(failure), _) => {
                let delay = failure.retry_after_ms.map_or(0, NonZeroU32::get);
                self.stop(attempt, online, Milliseconds::new(delay), now)?;
                self.halted = failure.code != wire::FailureCode::Busy;
                Ok(Event::Refused(failure))
            }
            _ => Err(Error::Mismatch),
        }
    }

    /// Cancel a live or connecting transport. Never retransmit an outstanding frame.
    pub fn disconnected(&mut self, attempt: local::Registration, now: Instant) -> Result<()> {
        let online = self.current(attempt, now)?.online;
        self.stop(attempt, online, Milliseconds::new(0), now)
    }

    fn stop(
        &mut self,
        attempt: local::Registration,
        online: Option<Online>,
        wait: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        if let Some(on) = online {
            self.agent.disconnected(on.control, wait, now)?;
        } else {
            self.agent.registration_failed(attempt, wait, now)?;
        }
        self.channel = None;
        Ok(())
    }
}
