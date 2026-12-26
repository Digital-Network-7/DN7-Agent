//! Agent requests and receipts cross the actual Core wire codec in both directions.
use dn7_agent::{
    coordinator as local,
    protocol::{Client, Error, Event},
};
use dn7_protocol::agent::v1::{self as wire, Body, Direction::*, Message};
use dn7_types::SequenceNumber;
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use uuid::Uuid;

const SEC: Duration = Duration::from_secs(1);
fn client(t: Instant, metrics: bool) -> Client {
    Client::new(
        local::Binding {
            device: Uuid::new_v4().try_into().unwrap(),
            agent: Uuid::new_v4().try_into().unwrap(),
        },
        metrics,
        t,
    )
}
fn response(request: &Message, body: Body) -> Vec<u8> {
    wire::encode(
        ControlReply,
        &Message {
            request_id: request.request_id,
            body,
        },
    )
    .unwrap()
}
fn register(
    client: &mut Client,
    t: Instant,
) -> (local::Registration, wire::Control, wire::Presence) {
    let (handle, bytes) = client.register(t).unwrap();
    let msg = wire::decode(ControlRequest, &bytes).unwrap();
    let Body::Register(request) = &msg.body else {
        panic!()
    };
    assert_eq!(request.boot_id.to_string(), handle.boot().to_string());
    assert_eq!(request.software_version, env!("CARGO_PKG_VERSION"));
    let control = wire::Control {
        binding: request.binding,
        boot_id: request.boot_id,
        control_id: Uuid::new_v4().to_string().parse().unwrap(),
    };
    let registered = wire::Registered {
        control,
        heartbeat_ms: NonZeroU32::new(5_000).unwrap(),
    };
    let server = wire::Presence::start(
        handle.binding().try_into().unwrap(),
        request,
        registered,
        Duration::ZERO,
    )
    .unwrap();
    let reply = response(&msg, Body::Registered(registered));
    assert_eq!(client.receive(handle, &reply, t), Ok(Event::Registered));
    assert_eq!(client.receive(handle, &reply, t), Err(Error::Mismatch));
    (handle, control, server)
}
fn revoke(control: wire::Control) -> Vec<u8> {
    wire::encode(
        ControlReply,
        &Message {
            request_id: None,
            body: Body::Revoked(control),
        },
    )
    .unwrap()
}

#[test]
fn peer_accepts_monotone_reports_but_delayed_and_duplicate_receipts_do_not_refresh_presence() {
    let t = Instant::now();
    let mut client = client(t, false);
    let (h, control, mut peer) = register(&mut client, t);
    let schedule = client.schedule(t).unwrap();
    assert_eq!(schedule.status.relay, local::Link::Unassigned);
    assert_eq!(schedule.heartbeat_at, Some(t + 5 * SEC));
    assert_eq!(schedule.status.next_check, Some(t + 15 * SEC));
    assert_eq!(client.heartbeat(h, None, t), Err(Error::State));
    let at = t + 5 * SEC;
    let bytes = client.heartbeat(h, None, at).unwrap();
    let msg = wire::decode(ControlRequest, &bytes).unwrap();
    let Body::Heartbeat(ping) = &msg.body else {
        panic!()
    };
    assert_eq!(ping.seq.get(), 1);
    assert!(ping.metrics.is_none());
    assert_eq!(ping.control, control);
    let receipt = peer.accept(ping, 5 * SEC).unwrap();
    assert!(peer.accept(ping, 5 * SEC).is_err());
    assert_eq!(client.heartbeat(h, None, at), Err(Error::State));
    let wrong = wire::Received {
        seq: SequenceNumber::new(2),
        ..receipt
    };
    assert_eq!(
        client.receive(h, &response(&msg, Body::Received(wrong)), at),
        Err(Error::Mismatch)
    );
    let reply = response(&msg, Body::Received(receipt));
    assert_eq!(client.receive(h, &reply, at), Ok(Event::Received));
    assert_eq!(client.receive(h, &reply, at + SEC), Err(Error::Mismatch));
    let next = client.heartbeat(h, None, t + 10 * SEC).unwrap();
    let msg = wire::decode(ControlRequest, &next).unwrap();
    let Body::Heartbeat(ping) = &msg.body else {
        panic!()
    };
    assert_eq!(ping.seq.get(), 2);
    let late = response(&msg, Body::Received(peer.accept(ping, 10 * SEC).unwrap()));
    assert_eq!(client.receive(h, &late, t + 20 * SEC), Err(Error::Mismatch));
    assert_eq!(
        client.schedule(t + 20 * SEC).unwrap().status.presence,
        local::Presence::Offline
    );
}

#[test]
fn missing_observations_preserve_heartbeats_and_revocation_on_a_reporting_control() {
    let t = Instant::now();
    let mut client = client(t, true);
    let (handle, control, mut peer) = register(&mut client, t);
    for n in 1..=5 {
        let elapsed = 5 * n * SEC;
        let at = t + elapsed;
        let bytes = client.heartbeat(handle, None, at).unwrap();
        assert!(!std::str::from_utf8(&bytes).unwrap().contains("metrics"));
        let msg = wire::decode(ControlRequest, &bytes).unwrap();
        let Body::Heartbeat(ping) = &msg.body else {
            panic!()
        };
        assert_eq!(ping.seq.get(), u64::from(n));
        assert_eq!(ping.control, control);
        assert_eq!(ping.metrics, None);
        let reply = response(&msg, Body::Received(peer.accept(ping, elapsed).unwrap()));
        assert_eq!(client.receive(handle, &reply, at), Ok(Event::Received));
    }
    let now = t + 26 * SEC;
    assert_eq!(
        client.receive(handle, &revoke(control), now),
        Ok(Event::Revoked)
    );
    assert!(client.schedule(now).unwrap().halted);
}

#[test]
fn old_connection_cannot_revoke_or_disconnect_a_newer_one() {
    let t = Instant::now();
    let mut client = client(t, true);
    let (first, old, _) = register(&mut client, t);
    client.disconnected(first, t).unwrap();
    let at = client.schedule(t).unwrap().status.retry_at.unwrap();
    let (next, new, _) = register(&mut client, at);
    assert_eq!(first.boot(), next.boot());
    assert_ne!(first.attempt(), next.attempt());
    assert_eq!(client.disconnected(first, at), Err(Error::Mismatch));
    assert_eq!(
        client.receive(first, &revoke(old), at),
        Err(Error::Mismatch)
    );
    assert_eq!(client.receive(next, &revoke(old), at), Err(Error::Mismatch));
    let at = at + 5 * SEC;
    client.heartbeat(next, None, at).unwrap();
    assert_eq!(client.receive(next, &revoke(new), at), Ok(Event::Revoked));
    let s = client.schedule(at).unwrap();
    assert!(s.halted);
    assert_eq!(s.status.enrollment, local::Enrollment::Revoked);
    assert!(s.attempt.is_none());
    assert!(client.register(at + 60 * SEC).is_err());
}

#[test]
fn only_busy_permits_retry_and_the_requested_minimum_survives() {
    let t = Instant::now();
    use wire::FailureCode::*;
    for code in [Invalid, Denied, Conflict, Busy] {
        let mut client = client(t, false);
        let (h, bytes) = client.register(t).unwrap();
        let req = wire::decode(ControlRequest, &bytes).unwrap();
        let failure = wire::Failure {
            code,
            retry_after_ms: if code == Busy {
                NonZeroU32::new(90_000)
            } else {
                None
            },
        };
        let msg = response(&req, Body::ControlError(failure));
        assert_eq!(client.receive(h, &msg, t), Ok(Event::Refused(failure)));
        let state = client.schedule(t).unwrap();
        assert_eq!(state.halted, code != Busy);
        if code == Busy {
            assert_eq!(state.status.retry_at, Some(t + 90 * SEC));
            assert!(client.register(t + 89 * SEC).is_err());
        }
        assert_eq!(client.register(t + 90 * SEC).is_ok(), code == Busy);
    }
}

#[test]
fn timeout_and_clock_regression_drop_outstanding_operations() {
    let t = Instant::now();
    let mut client = client(t, true);
    let (h, bytes) = client.register(t).unwrap();
    assert!(matches!(client.receive(h, &bytes, t), Err(Error::Codec(_))));
    assert!(client.schedule(t + 10 * SEC).unwrap().attempt.is_none());
    let at = t + 11 * SEC;
    let (next, _, _) = register(&mut client, at);
    assert!(matches!(
        client.schedule(t),
        Err(Error::Coordinator(local::Rejection::Clock))
    ));
    assert!(client.schedule(at).unwrap().attempt.is_none());
    assert!(client.heartbeat(next, None, at).is_err());
}
