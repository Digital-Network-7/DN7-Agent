//! Server time selects a target. The authenticated local pin set and the
//! existing one-use route authorization still decide whether a dial is legal.
use super::{Duration, Error, Instant, PinnedRelay, Result, Uuid, wire};
use dn7_policy::binding::{Action, Binding, Node};
use dn7_protocol::placement::v1::{self as protocol, Body, Direction, Message};
use dn7_types::RelayId;

const TIMEOUT: Duration = Duration::from_secs(10);

/// Retained across transient control loss. It is never used to authorize
/// allocation after a new registration.
#[derive(Default)]
pub(super) struct History {
    latest: Option<Binding>,
    observed_ms: u64,
    // A missing response never means the placement problem was resolved.
    alert: bool,
    profile_pending: bool,
}

#[derive(Clone, Copy)]
struct Choice {
    node: RelayId,
    stop: Option<Instant>,
    confirming: bool,
}

pub(super) struct Reader {
    query: Option<(Message, Instant)>,
    reread_after_loss: bool,
    next: Instant,
    choice: Option<Choice>,
    alert: bool,
    profile_pending: bool,
    failures: u8,
}

impl Reader {
    pub fn new(now: Instant, history: &History) -> Self {
        Self {
            query: None,
            reread_after_loss: false,
            next: now,
            choice: None,
            alert: history.alert,
            profile_pending: history.profile_pending,
            failures: 0,
        }
    }

    pub fn alert(&self) -> bool {
        self.alert || self.profile_pending
    }
    pub fn target(&self, now: Instant) -> Option<RelayId> {
        self.choice
            .filter(|c| c.stop.is_none_or(|stop| now < stop))
            .map(|c| c.node)
    }

    pub fn hard_stop(&self) -> Option<Instant> {
        self.choice.and_then(|v| v.stop)
    }
    pub fn write_deadline(&self) -> Option<Instant> {
        self.query
            .as_ref()
            .map(|(_, sent)| *sent + TIMEOUT)
            .into_iter()
            .chain(self.hard_stop())
            .min()
    }
    pub fn deadline(&self) -> Instant {
        let read = self.query.map_or(self.next, |(_, sent)| sent + TIMEOUT);
        self.hard_stop().map_or(read, |stop| stop.min(read))
    }
    pub fn pending(&self) -> bool {
        self.query.is_some()
    }
    pub fn refresh(&mut self, now: Instant) {
        self.next = now;
    }
    // A routine read already in flight may predate the standby loss. Keep
    // its correlation and timeout, coalescing losses into one follow-up.
    pub fn standby_lost(&mut self, now: Instant) {
        if self.pending() {
            self.reread_after_loss = true;
        } else {
            self.refresh(now);
        }
    }
    // Placement V1 identifies a logical node. Only a subsequent matching
    // grant followed by the two-party standby proof can clear this warning.
    pub fn profile_changed(&mut self, history: &mut History, now: Instant) {
        self.profile_pending = true;
        history.profile_pending = true;
        self.choice = None;
        self.retry(now);
    }
    fn retry(&mut self, now: Instant) {
        let delay = crate::coordinator::retry::delay(
            self.failures.saturating_add(4),
            Duration::from_secs(5),
        );
        self.failures = self.failures.saturating_add(1);
        self.next = now + delay;
    }
    pub fn confirmed(&mut self, history: &mut History, now: Instant) {
        self.profile_pending = false;
        history.profile_pending = false;
        self.failures = 0;
        if self.choice.is_some_and(|c| c.confirming) {
            self.refresh(now);
        }
    }

    /// An exclusive upper bound can expire while a query is in flight. The
    /// route owner closes that standby before asking for another operation.
    pub fn expire(&mut self, now: Instant) -> bool {
        if self.hard_stop().is_some_and(|stop| now >= stop) {
            self.choice = None;
            self.next = now;
            return true;
        }
        false
    }

    pub fn poll(&mut self, control: wire::Control, now: Instant) -> Result<Option<Vec<u8>>> {
        if let Some((_, sent)) = self.query {
            if now < sent || now >= sent + TIMEOUT {
                return Err(Error::Expired);
            }
            return Ok(None);
        }
        if now < self.next {
            return Ok(None);
        }
        let request = Message {
            request_id: Uuid::new_v4().try_into()?,
            body: Body::Read(control),
        };
        let bytes = protocol::encode(Direction::AgentUp, &request)?;
        self.query = Some((request, now));
        Ok(Some(bytes))
    }

    /// Return true when this is a placement response. Untouched control
    /// messages must still pass the Agent/route decoders.
    pub fn receive(
        &mut self,
        history: &mut History,
        pins: &[PinnedRelay],
        raw: &[u8],
        now: Instant,
    ) -> Result<bool> {
        let Some(reply) = protocol::on_control(Direction::AgentDown, raw)? else {
            return Ok(false);
        };
        let (request, sent) = self.query.ok_or(Error::Mismatch)?;
        if !reply.answers(&request) {
            return Err(Error::Mismatch);
        }
        if now < sent || now >= sent + TIMEOUT {
            return Err(Error::Expired);
        }
        let Body::State(state) = reply.body else {
            return Err(Error::Mismatch);
        };
        if state.observed_ms < history.observed_ms {
            return Err(Error::Mismatch);
        }
        let mut next = None;
        let mut choice = None;
        let mut alert = self.alert && state.binding.is_none();
        if let Some(binding) = state.binding {
            let device = state.control.binding.device_id;
            binding
                .check(device, history.latest)
                .map_err(|_| Error::Mismatch)?;
            let observed = state.observed_ms / 1000;
            let action = binding
                .action(device, observed)
                .map_err(|_| Error::Mismatch)?;
            let target = match action {
                Action::Stay(_) => Some(binding.current),
                Action::Confirm(_) => binding.successor,
                Action::Alert(_) => {
                    alert = true;
                    Some(binding.current)
                }
                Action::Block => {
                    alert = true;
                    None
                }
            };
            // Time at the Server is observed between send and receive.
            // Use the earlier bound for retirement and the later bound for
            // midnight / 48-hour checks. Never trust the device wall clock.
            let offset =
                |at: u64| Duration::from_millis((at * 1000).saturating_sub(state.observed_ms));
            let expires = |node: Node| -> Result<Option<Instant>> {
                node.expires_at
                    .map(|at| sent.checked_add(offset(at)).ok_or(Error::Expired))
                    .transpose()
            };
            if let Some(node) = target.filter(|n| pins.iter().any(|p| p.relay_id == n.relay)) {
                let stop = expires(node)?;
                if stop.is_none_or(|at| now < at) {
                    choice = Some(Choice {
                        node: node.relay,
                        stop,
                        confirming: matches!(action, Action::Confirm(_)),
                    });
                    next = binding
                        .wake_at(observed)
                        .map_err(|_| Error::Mismatch)?
                        .and_then(|at| now.checked_add(offset(at)));
                } else {
                    // Expiry crossed while the snapshot was in transit.
                    alert = true;
                }
            } else {
                alert = true;
            }
            history.latest = Some(binding);
        }
        history.observed_ms = state.observed_ms;
        history.alert = alert;
        self.query = None;
        self.choice = choice;
        self.alert = alert;
        if std::mem::take(&mut self.reread_after_loss) && choice.is_some() {
            next = Some(now);
        }
        if let Some(at) = next {
            self.next = at;
            if !self.profile_pending {
                self.failures = 0;
            }
        } else {
            // A missing or unusable target already requires a delayed read.
            self.retry(now);
        }
        Ok(true)
    }
}
