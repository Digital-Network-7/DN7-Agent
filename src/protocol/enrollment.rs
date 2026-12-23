use super::*;
use dn7_types::{Milliseconds, UtcTimestamp};

const RESPONSE: Duration = Duration::from_secs(5);
const WINDOW_MS: u32 = 300_000;

/// First exchange on one authenticated enrollment connection. Consumed once.
pub struct Enrollment {
    agent: local::Agent,
    attempt: local::Pairing,
    request: Message,
    started: Instant,
}

impl Enrollment {
    /// Create a fresh local attempt. Write the returned bytes to Server once.
    pub fn start(device_name: String, now: Instant) -> Result<(Self, Vec<u8>)> {
        let mut agent = local::Agent::start(None, now);
        let attempt = agent.begin_pairing(Milliseconds::new(WINDOW_MS), now)?;
        let request = Message {
            request_id: Some(attempt.id().try_into()?),
            body: Body::PairingStart(wire::Start { device_name }),
        };
        let bytes = wire::encode(Direction::EnrollmentRequest, &request)?;
        Ok((
            Self {
                agent,
                attempt,
                request,
                started: now,
            },
            bytes,
        ))
    }

    /// Correlate the one reply before revealing the human comparison details.
    /// The local monotonic upper bound survives a wall-clock adjustment.
    pub fn pending(self, raw: &[u8], now: Instant, utc: UtcTimestamp) -> Result<AwaitingOwner> {
        if now < self.started || now >= self.started + RESPONSE {
            return Err(Error::Expired);
        }
        let reply = wire::decode(Direction::EnrollmentReply, raw)?;
        if !reply.is_reply_to(&self.request) {
            return Err(Error::Mismatch);
        }
        let details = match reply.body {
            Body::PairingPending(value) => value,
            Body::EnrollmentError(failure) => return Err(Error::Refused(failure)),
            _ => return Err(Error::Mismatch),
        };
        let remaining = details.expires_at.unix_millis() - utc.unix_millis();
        if remaining <= 0 {
            return Err(Error::Expired);
        }
        let limit = self.started + Duration::from_millis(u64::from(WINDOW_MS));
        let deadline =
            limit.min(now + Duration::from_millis(remaining.min(i64::from(WINDOW_MS)) as u64));
        Ok(AwaitingOwner {
            agent: self.agent,
            attempt: self.attempt,
            details,
            received: now,
            deadline,
        })
    }
}

/// An enrollment is pending owner confirmation on its original live connection.
/// Discard this value on disconnect, cancellation, expiry or malformed input.
pub struct AwaitingOwner {
    agent: local::Agent,
    attempt: local::Pairing,
    details: wire::Pending,
    received: Instant,
    deadline: Instant,
}

impl AwaitingOwner {
    /// Display to the local operator only. Include the full pairing identifier.
    pub fn details(&self) -> &wire::Pending {
        &self.details
    }

    /// Exclusive monotonic deadline for receiving the binding event.
    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    /// Consume a matching event once. The returned binding is public metadata.
    /// The control channel still needs a separate installation credential.
    pub fn bound(mut self, raw: &[u8], now: Instant, utc: UtcTimestamp) -> Result<local::Binding> {
        if now < self.received || now >= self.deadline || utc >= self.details.expires_at {
            return Err(Error::Expired);
        }
        let reply = wire::decode(Direction::EnrollmentReply, raw)?;
        let Body::PairingBound(value) = reply.body else {
            return Err(Error::Mismatch);
        };
        if value.pairing_id != self.details.pairing_id {
            return Err(Error::Mismatch);
        }
        let binding = value.binding.try_into()?;
        self.agent.paired(self.attempt, binding, now)?;
        Ok(binding)
    }
}
