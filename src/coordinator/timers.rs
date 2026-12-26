use super::*;

impl Agent {
    /// An explicit denial terminates the request and its route. No other
    /// assignment can be selected without a new request to Server.
    pub fn denied(
        &mut self,
        request: Request,
        retry_after: Milliseconds,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        if self.pending != Some(request) {
            return Err(Rejection::Stale);
        }
        self.invalidate();
        self.route_retry_at = Some(now + retry::delay(0, duration(retry_after)));
        Ok(())
    }

    /// Delay a fresh assignment after a failed or revoked standby. Do not
    /// shorten a Server-provided retry floor on a later disconnect.
    pub(crate) fn defer_route(
        &mut self,
        control: Control,
        failures: u8,
        minimum: Duration,
        now: Instant,
    ) -> Result<()> {
        self.advance(now)?;
        self.authorize(control)?;
        if self.standby.is_some() || self.pending.is_some() {
            return Err(Rejection::State);
        }
        let at = now + retry::delay(failures, minimum);
        self.route_retry_at = Some(self.route_retry_at.map_or(at, |old| old.max(at)));
        Ok(())
    }

    // Exclude soft wakeups (refresh, retry) but keep every exclusive
    // response, registration and lease deadline on this generation.
    pub(crate) fn write_deadline(&self) -> Option<Instant> {
        let mut bound = match self.server {
            Server::Connecting { until, .. } | Server::Online { until, .. } => until,
            _ => return None,
        };
        if let Some(request) = self.pending {
            bound = bound.min(request.deadline());
        }
        if let Some(standby) = &self.standby {
            bound = bound.min(standby.until);
            if let Phase::Registering { until, .. } = standby.phase {
                bound = bound.min(until);
            }
        }
        Some(bound)
    }

    /// Process timeouts before observing status. An old status snapshot never
    /// authorizes new work. Check again after wakeup and before dispatch.
    pub fn status(&mut self, now: Instant) -> Result<Status> {
        self.advance(now)?;
        let mut next = self.write_deadline();
        let mut timer = |at| next = Some(next.map_or(at, |deadline: Instant| deadline.min(at)));

        let enrollment = match self.identity {
            Identity::Unpaired => Enrollment::Unpaired,
            Identity::Pending(_, deadline) => {
                timer(deadline);
                Enrollment::Pending
            }
            Identity::Bound(_) => Enrollment::Bound,
            Identity::Revoked => Enrollment::Revoked,
        };
        let mut retry = None;
        let presence = match self.server {
            Server::Unknown if enrollment == Enrollment::Revoked => Presence::Offline,
            Server::Unknown => Presence::Unknown,
            Server::Offline { retry_at } => {
                if retry_at > now {
                    timer(retry_at);
                    retry = Some(retry_at);
                }
                Presence::Offline
            }
            Server::Connecting { .. } => Presence::Unknown,
            Server::Online { .. } => Presence::Online,
        };
        if let Some(at) = self.route_retry_at {
            timer(at);
        }
        let mut ready = None;
        let mut refresh_due = false;
        let relay = if let Some(s) = &self.standby {
            if matches!(s.phase, Phase::Ready) {
                ready = Some(s.key);
                if self.pending.is_none() {
                    if s.refresh_at > now {
                        timer(s.refresh_at);
                    } else {
                        refresh_due = true;
                    }
                }
            }
            s.link()
        } else if self.unavailable {
            Link::Unavailable
        } else {
            Link::Unassigned
        };
        Ok(Status {
            enrollment,
            presence,
            relay,
            ready,
            refresh_due,
            retry_at: retry,
            route_retry_at: self.route_retry_at,
            next_check: next,
        })
    }

    pub(super) fn advance(&mut self, now: Instant) -> Result<()> {
        if now < self.last {
            if matches!(self.identity, Identity::Pending(..)) {
                self.identity = Identity::Unpaired;
            }
            if matches!(
                self.server,
                Server::Connecting { .. } | Server::Online { .. }
            ) {
                self.lose_control(self.last, Duration::ZERO);
            }
            return Err(Rejection::Clock);
        }
        self.last = now;
        if self.route_retry_at.is_some_and(|at| now >= at) {
            self.route_retry_at = None;
        }
        if matches!(self.identity, Identity::Pending(_, until) if now >= until) {
            self.identity = Identity::Unpaired;
        }
        if matches!(self.server, Server::Connecting { until, .. } | Server::Online { until, .. } if now >= until)
        {
            self.lose_control(now, Duration::ZERO);
        }
        if let Some(s) = &self.standby
            && (now >= s.until
                || matches!(s.phase, Phase::Registering { until, .. } if now >= until))
        {
            self.invalidate();
        }
        if let Some(request) = self.pending
            && now >= request.sent + RESPONSE_LIMIT
        {
            // A lost refresh reply cannot extend the original lease. Avoid
            // automatic tight retries and let the caller seek a new route.
            self.pending = None;
            if let Some(s) = &mut self.standby {
                s.refresh_at = s.until;
            } else {
                self.unavailable = true;
            }
        }
        Ok(())
    }
}
