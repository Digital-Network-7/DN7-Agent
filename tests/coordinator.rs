//! Use one synthetic monotonic time line. No real network or sleeps.
use dn7_agent::coordinator::*;
use dn7_types::Milliseconds;
use std::{
    num::NonZeroU64,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SECOND: Duration = Duration::from_secs(1);

fn binding() -> Binding {
    Binding {
        agent: Uuid::new_v4().try_into().unwrap(),
        device: Uuid::new_v4().try_into().unwrap(),
    }
}
fn assignment(epoch: u64) -> Assignment {
    Assignment {
        id: Uuid::new_v4().try_into().unwrap(),
        relay: Uuid::new_v4().try_into().unwrap(),
        instance: Uuid::new_v4().try_into().unwrap(),
        epoch: NonZeroU64::new(epoch).unwrap(),
    }
}
fn ttl(secs: u32) -> Milliseconds {
    Milliseconds::new(secs * 1000)
}
fn register(agent: &mut Agent, now: Instant) -> Control {
    let attempt = agent.register(now).unwrap();
    agent
        .registered(attempt, Uuid::new_v4().try_into().unwrap(), now)
        .unwrap()
}
fn online(now: Instant) -> (Agent, Control) {
    let mut agent = Agent::start(Some(binding()), now);
    let control = register(&mut agent, now);
    (agent, control)
}
fn connecting(agent: &mut Agent, control: Control, epoch: u64, now: Instant) -> Route {
    let req = agent.request_assignment(control, now).unwrap();
    agent
        .allocated(req, assignment(epoch), ttl(60), now)
        .unwrap();
    agent.begin_standby(now).unwrap()
}
fn ready(agent: &mut Agent, control: Control, epoch: u64, now: Instant) -> Route {
    let route = connecting(agent, control, epoch, now);
    agent.relay_confirmed(route, now).unwrap();
    agent.server_confirmed(route, now).unwrap();
    route
}

#[test]
fn enroll_only_with_current_confirmation_and_stop_permanently_on_revoke() {
    let t = Instant::now();
    let mut agent = Agent::start(None, t);
    let device = binding();
    assert_eq!(agent.register(t), Err(Rejection::NotBound));
    assert_eq!(agent.begin_pairing(ttl(0), t), Err(Rejection::Expired));
    let old = agent.begin_pairing(ttl(1), t).unwrap();
    assert_eq!(agent.status(t).unwrap().enrollment, Enrollment::Pending);
    assert_eq!(agent.register(t), Err(Rejection::NotBound));
    let t = t + SECOND;
    assert_eq!(agent.paired(old, device, t), Err(Rejection::Stale));
    let current = agent.begin_pairing(ttl(60), t).unwrap();
    assert_ne!(old.id(), current.id());
    assert_eq!(agent.paired(old, device, t), Err(Rejection::Stale));
    agent.paired(current, device, t).unwrap();
    let control = register(&mut agent, t);
    let route = ready(&mut agent, control, 1, t);
    assert_eq!(agent.revoke(binding()), Err(Rejection::Stale));
    assert_eq!(agent.status(t).unwrap().ready, Some(route));
    agent.revoke(device).unwrap();
    assert_eq!(agent.status(t).unwrap().enrollment, Enrollment::Revoked);
    assert_eq!(agent.status(t).unwrap().presence, Presence::Offline);
    assert_eq!(agent.status(t).unwrap().ready, None);
    assert_eq!(agent.register(t), Err(Rejection::NotBound));
    assert_eq!(agent.heartbeat(control, t), Err(Rejection::Stale));
    assert_eq!(agent.server_confirmed(route, t), Err(Rejection::Stale));
    assert_eq!(agent.begin_standby(t), Err(Rejection::State));
}

#[test]
fn every_boot_must_obtain_a_fresh_server_assignment() {
    let t = Instant::now();
    let (mut old, a) = online(t);
    let route = ready(&mut old, a, 9, t);
    let mut new = Agent::start(Some(a.registration().binding()), t);
    assert_eq!(new.begin_standby(t), Err(Rejection::State));
    assert_eq!(new.request_assignment(a, t), Err(Rejection::Stale));
    let reg = new.register(t).unwrap();
    assert_ne!(reg.boot(), a.registration().boot());
    assert_eq!(
        new.registered(a.registration(), a.id(), t),
        Err(Rejection::Stale)
    );
    assert_eq!(new.relay_confirmed(route, t), Err(Rejection::Stale));
    new.registration_failed(reg, ttl(120), t).unwrap();
    for elapsed in [0, 1, 30, 119] {
        let time = t + elapsed * SECOND;
        assert_eq!(new.register(time), Err(Rejection::Backoff));
        assert_eq!(new.begin_standby(time), Err(Rejection::State));
        assert_eq!(new.status(time).unwrap().retry_at, Some(t + 120 * SECOND));
    }
    let t = t + 120 * SECOND;
    let b = register(&mut new, t);
    assert_eq!(b.registration().boot(), reg.boot());
    assert_ne!(b.registration().attempt(), reg.attempt());
    assert_eq!(new.status(t).unwrap().presence, Presence::Online);
    assert_eq!(new.status(t).unwrap().relay, Link::Unassigned);
    assert_eq!(new.begin_standby(t), Err(Rejection::State));
}

#[test]
fn route_requires_two_confirmations_in_either_order_and_one_dial() {
    for relay_first in [true, false] {
        let t = Instant::now();
        let (mut agent, control) = online(t);
        let route = connecting(&mut agent, control, 1, t);
        assert_eq!(agent.begin_standby(t), Err(Rejection::State));
        for _ in 0..2 {
            if relay_first {
                agent.relay_confirmed(route, t).unwrap();
            } else {
                agent.server_confirmed(route, t).unwrap();
            }
            let status = agent.status(t).unwrap();
            assert_eq!(status.relay, Link::Connecting);
            assert_eq!(status.ready, None);
        }
        if relay_first {
            agent.server_confirmed(route, t).unwrap();
        } else {
            agent.relay_confirmed(route, t).unwrap();
        }
        assert_eq!(agent.status(t).unwrap().ready, Some(route));
        agent.standby_lost(route, t).unwrap();
        let status = agent.status(t).unwrap();
        assert_eq!(status.relay, Link::Unavailable);
        assert_eq!(status.presence, Presence::Online);
        assert_eq!(agent.begin_standby(t), Err(Rejection::State));
        assert_eq!(agent.server_confirmed(route, t), Err(Rejection::Stale));
    }
}

#[test]
fn timeout_and_regressing_time_fence_pending_callbacks() {
    let t = Instant::now();
    let mut agent = Agent::start(Some(binding()), t);
    let attempt = agent.register(t).unwrap();
    let t = t + 10 * SECOND;
    assert_eq!(
        agent.registered(attempt, Uuid::new_v4().try_into().unwrap(), t),
        Err(Rejection::Stale)
    );
    let t = agent.status(t).unwrap().retry_at.unwrap();
    let c = register(&mut agent, t);
    let key = connecting(&mut agent, c, 1, t);
    agent.relay_confirmed(key, t).unwrap();
    let next = agent.status(t).unwrap().next_check.unwrap();
    assert_eq!(next, t + 10 * SECOND);
    assert_eq!(agent.server_confirmed(key, next), Err(Rejection::Stale));
    let route = ready(&mut agent, c, 2, next);
    assert_eq!(agent.heartbeat(c, t), Err(Rejection::Clock));
    assert_eq!(agent.status(next).unwrap().ready, None);
    assert_eq!(agent.request_refresh(route, next), Err(Rejection::Stale));
}

#[test]
fn old_requests_and_generations_cannot_restore_access() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let old = ready(&mut agent, c, 7, t);
    let pending_refresh = agent.request_refresh(old, t).unwrap();
    agent.drain(old, t).unwrap();
    assert_eq!(agent.status(t).unwrap().relay, Link::Draining);
    assert_eq!(agent.status(t).unwrap().ready, None);
    assert_eq!(
        agent.refreshed(pending_refresh, old.target(), ttl(120), t),
        Err(Rejection::Stale)
    );
    let a = agent.request_assignment(c, t).unwrap();
    let b = agent.request_assignment(c, t).unwrap();
    assert_eq!(
        agent.allocated(a, assignment(10), ttl(60), t),
        Err(Rejection::Stale)
    );
    for target in [old.target(), assignment(7), assignment(1)] {
        assert_eq!(
            agent.allocated(b, target, ttl(60), t),
            Err(Rejection::Stale)
        );
    }
    let target = assignment(8);
    agent.allocated(b, target, ttl(60), t).unwrap();
    let new = agent.begin_standby(t).unwrap();
    assert_eq!(agent.relay_confirmed(old, t), Err(Rejection::Stale));
    assert_eq!(agent.server_confirmed(old, t), Err(Rejection::Stale));
    assert_eq!(agent.standby_lost(old, t), Err(Rejection::Stale));
    agent.relay_confirmed(new, t).unwrap();
    agent.server_confirmed(new, t).unwrap();
    assert_eq!(agent.status(t).unwrap().ready, Some(new));
}

#[test]
fn reconnection_invalidates_inflight_requests_even_if_server_reuses_control_id() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let original = ready(&mut agent, c, 8, t);
    let req = agent.request_refresh(original, t).unwrap();
    agent.disconnected(c, ttl(1), t).unwrap();
    let t = t + SECOND;
    let attempt = agent.register(t).unwrap();
    let new = agent.registered(attempt, c.id(), t).unwrap();
    assert_ne!(c, new);
    assert_eq!(
        agent.refreshed(req, original.target(), ttl(60), t),
        Err(Rejection::Stale)
    );
    assert_eq!(agent.disconnected(c, ttl(0), t), Err(Rejection::Stale));
    assert_eq!(agent.begin_standby(t), Err(Rejection::State));
    let pending = agent.request_assignment(new, t).unwrap();
    assert_eq!(
        agent.allocated(pending, original.target(), ttl(60), t),
        Err(Rejection::Stale)
    );
    agent.denied(pending, ttl(20), t).unwrap();
    assert_eq!(agent.request_assignment(new, t), Err(Rejection::Backoff));
    assert_eq!(agent.status(t).unwrap().relay, Link::Unavailable);
    assert_eq!(agent.status(t).unwrap().presence, Presence::Online);
}

#[test]
fn deadlines_include_transit_idle_and_equality() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let req = agent.request_assignment(c, t).unwrap();
    assert_eq!(
        agent.allocated(req, assignment(1), ttl(2), t + 2 * SECOND),
        Err(Rejection::Expired)
    );
    let t = t + 2 * SECOND;
    let req = agent.request_assignment(c, t).unwrap();
    agent.allocated(req, assignment(2), ttl(2), t).unwrap();
    assert_eq!(agent.begin_standby(t + 2 * SECOND), Err(Rejection::State));
    let t = t + 2 * SECOND;
    let route = ready(&mut agent, c, 3, t);
    let refresh_time = t + 30 * SECOND;
    assert_eq!(agent.status(t).unwrap().next_check, Some(refresh_time));
    assert!(agent.status(refresh_time).unwrap().refresh_due);
    agent.heartbeat(c, refresh_time).unwrap();
    let request = agent.request_refresh(route, t + 59 * SECOND).unwrap();
    assert_eq!(
        agent.refreshed(request, route.target(), ttl(60), t + 60 * SECOND),
        Err(Rejection::Stale)
    );
    let status = agent.status(t + 60 * SECOND).unwrap();
    assert_eq!(status.presence, Presence::Online);
    assert_eq!(status.ready, None);
    assert_eq!(
        agent.heartbeat(c, refresh_time + 90 * SECOND),
        Err(Rejection::Stale)
    );
}

#[test]
fn refresh_must_be_correlated_once_and_does_not_renew_server_liveness() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let route = ready(&mut agent, c, 1, t);
    let request = agent.request_refresh(route, t + 30 * SECOND).unwrap();
    let other = Assignment {
        instance: Uuid::new_v4().try_into().unwrap(),
        ..route.target()
    };
    assert_eq!(
        agent.refreshed(request, other, ttl(120), t + 31 * SECOND),
        Err(Rejection::Stale)
    );
    agent
        .refreshed(request, route.target(), ttl(120), t + 31 * SECOND)
        .unwrap();
    assert_eq!(
        agent.refreshed(request, route.target(), ttl(120), t + 32 * SECOND),
        Err(Rejection::Stale)
    );
    assert_eq!(agent.begin_standby(t + 60 * SECOND), Err(Rejection::State));
    assert_eq!(agent.status(t + 89 * SECOND).unwrap().ready, Some(route));
    assert_eq!(agent.status(t + 90 * SECOND).unwrap().ready, None);
    assert_eq!(
        agent.status(t + 90 * SECOND).unwrap().presence,
        Presence::Offline
    );
}

#[test]
fn lost_refresh_cannot_trigger_a_busy_loop_or_extend_the_old_deadline() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let route = ready(&mut agent, c, 1, t);
    let request = agent.request_refresh(route, t + 30 * SECOND).unwrap();
    let status = agent.status(t + 40 * SECOND).unwrap();
    assert!(!status.refresh_due);
    assert_eq!(status.next_check, Some(t + 60 * SECOND));
    assert_eq!(
        agent.refreshed(request, route.target(), ttl(60), t + 41 * SECOND),
        Err(Rejection::Stale)
    );
    assert_eq!(agent.status(t + 60 * SECOND).unwrap().ready, None);
}

#[test]
fn invalid_ids_are_rejected_before_becoming_domain_values() {
    for invalid in [Uuid::nil(), Uuid::max(), Uuid::from_bytes([4; 16])] {
        assert!(AgentId::try_from(invalid).is_err());
        assert!(ControlId::try_from(invalid).is_err());
        assert!(AssignmentId::try_from(invalid).is_err());
        assert!(RelayInstanceId::try_from(invalid).is_err());
    }
}

#[test]
fn an_unavailable_relay_never_bypasses_the_server_retry_minimum() {
    let t = Instant::now();
    let (mut agent, c) = online(t);
    let req = agent.request_assignment(c, t).unwrap();
    agent.denied(req, ttl(30), t).unwrap();
    assert_eq!(
        agent.status(t).unwrap().route_retry_at,
        Some(t + 30 * SECOND)
    );
    agent.disconnected(c, ttl(0), t).unwrap();
    let c = register(&mut agent, t + SECOND);
    assert_eq!(
        agent.request_assignment(c, t + 29 * SECOND),
        Err(Rejection::Backoff)
    );
    assert_eq!(
        agent.status(t + 29 * SECOND).unwrap().next_check,
        Some(t + 30 * SECOND)
    );
    assert!(agent.request_assignment(c, t + 30 * SECOND).is_ok());
}
