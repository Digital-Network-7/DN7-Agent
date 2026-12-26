//! Deterministic device tests use original upstream route fixtures.
use dn7_agent::{
    coordinator::{Binding, Link, Presence, Registration},
    protocol::{Client, ControlEvent, Event, PinnedRelay, RouteAction, Routes, StandbyOpen},
};
use dn7_protocol::{
    agent::v1 as agent,
    route::v1::{self as wire, Body, Direction::*, Message, Route},
};
use dn7_types::{RequestId, SequenceNumber, UtcTimestamp};
use std::{
    num::NonZeroU32,
    time::{Duration, Instant},
};
use uuid::Uuid;

#[path = "routes/placement.rs"]
mod placement;

fn id() -> RequestId {
    Uuid::new_v4().try_into().unwrap()
}
fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}
fn wall(n: i64) -> UtcTimestamp {
    let initial: UtcTimestamp = "2027-01-01T12:00:00.000Z".parse().unwrap();
    UtcTimestamp::from_unix_millis(initial.unix_millis() + n).unwrap()
}
fn assigned() -> wire::Assigned {
    let example = include_bytes!(concat!(
        "../",
        env!("DN7_VERIFIED_CORE"),
        "/contracts/route/v1/fixtures/valid/agent-down.assigned.json"
    ));
    let Body::Assigned(a) = wire::decode(AgentDown, example).unwrap().body else {
        panic!()
    };
    a
}
fn pins() -> PinnedRelay {
    let key = assigned().route;
    PinnedRelay {
        relay_id: key.relay_id,
        instance_id: key.instance_id,
        peer_id: key.peer_id,
        endpoint: "127.0.0.1:17446".parse().unwrap(),
    }
}
fn frame(body: Body, request_id: Option<RequestId>) -> Vec<u8> {
    wire::encode(body.direction(), &Message { request_id, body }).unwrap()
}
fn reply(control: agent::Body, request_id: Option<RequestId>) -> Vec<u8> {
    agent::encode(
        agent::Direction::ControlReply,
        &agent::Message {
            body: control,
            request_id,
        },
    )
    .unwrap()
}
fn new_client(now: Instant) -> Client {
    Client::new(
        Binding {
            agent: Uuid::new_v4().try_into().unwrap(),
            device: Uuid::new_v4().try_into().unwrap(),
        },
        false,
        now,
    )
}
fn register(client: &mut Client, now: Instant) -> (Registration, agent::Control) {
    let (attempt, bytes) = client.register(now).unwrap();
    assert!(client.routes(attempt, pins(), now).is_err());
    let r = agent::decode(agent::Direction::ControlRequest, &bytes).unwrap();
    let agent::Body::Register(reg) = r.body else {
        panic!()
    };
    let control = agent::Control {
        binding: reg.binding,
        boot_id: reg.boot_id,
        control_id: id().to_string().parse().unwrap(),
    };
    let accepted = agent::Registered {
        control,
        heartbeat_ms: NonZeroU32::new(30_000).unwrap(),
    };
    assert_eq!(
        client.receive(
            attempt,
            &reply(agent::Body::Registered(accepted), r.request_id),
            now
        ),
        Ok(Event::Registered)
    );
    (attempt, control)
}

struct Lab {
    client: Client,
    session: Routes,
    attempt: Registration,
    route: Route,
    start: Instant,
    allocation: Option<RequestId>,
}
impl Lab {
    fn new() -> Self {
        let start = Instant::now();
        let mut client = new_client(start);
        let (attempt, control) = register(&mut client, start);
        let mut session = client.routes(attempt, pins(), start).unwrap();
        assert!(client.routes(attempt, pins(), start).is_err());
        let RouteAction::Control(bytes) = session.poll(&mut client, start, wall(0)).unwrap() else {
            panic!()
        };
        let msg = wire::decode(AgentUp, &bytes).unwrap();
        assert_eq!(msg.body, Body::Allocate(control));
        let route = Route {
            control,
            ..assigned().route
        };
        Self {
            client,
            session,
            attempt,
            route,
            start,
            allocation: msg.request_id,
        }
    }
    fn allocation(&self) -> wire::Assigned {
        wire::Assigned {
            route: self.route,
            ..assigned()
        }
    }
    fn assign_bytes(&self) -> Vec<u8> {
        frame(Body::Assigned(self.allocation()), self.allocation)
    }
    fn deliver(&mut self, bytes: &[u8], at: u64) -> ControlEvent {
        self.session
            .control(
                &mut self.client,
                bytes,
                self.start + ms(at),
                wall(at as i64),
            )
            .unwrap()
    }
    fn poll(&mut self, at: u64) -> RouteAction {
        self.session
            .poll(&mut self.client, self.start + ms(at), wall(at as i64))
            .unwrap()
    }
    fn open(&mut self) -> StandbyOpen {
        let ControlEvent::Route(RouteAction::Open(permit)) = self.deliver(&self.assign_bytes(), 10)
        else {
            panic!()
        };
        permit
    }
    fn confirm(&mut self) -> Message {
        let permit = self.open();
        let open = wire::decode(StandbyUp, &permit.bytes).unwrap();
        let Body::Open(payload) = open.body else {
            panic!()
        };
        assert_eq!(payload.route, self.route);
        let example = include_bytes!(concat!(
            "../",
            env!("DN7_VERIFIED_CORE"),
            "/contracts/route/v1/fixtures/valid/standby-down.accepted.json"
        ));
        let Body::Accepted(proof) = wire::decode(StandbyDown, example).unwrap().body else {
            panic!()
        };
        let bytes = frame(
            Body::Accepted(wire::Proof {
                route: self.route,
                ..proof
            }),
            open.request_id,
        );
        let RouteAction::Control(confirm) = self
            .session
            .accepted(&mut self.client, &bytes, self.start + ms(20), wall(20))
            .unwrap()
        else {
            panic!()
        };
        assert!(
            self.session
                .accepted(&mut self.client, &bytes, self.start + ms(20), wall(20))
                .is_err()
        );
        assert_eq!(
            self.client
                .schedule(self.start + ms(20))
                .unwrap()
                .status
                .relay,
            Link::Connecting
        );
        wire::decode(AgentUp, &confirm).unwrap()
    }
    fn ready(&mut self) {
        let confirm = self.confirm();
        assert!(matches!(confirm.body, Body::Confirm(_)));
        let bytes = frame(Body::Ready(self.route), confirm.request_id);
        assert!(matches!(
            self.deliver(&bytes, 30),
            ControlEvent::Route(RouteAction::Ready)
        ));
        assert_eq!(
            self.client
                .schedule(self.start + ms(30))
                .unwrap()
                .status
                .relay,
            Link::Ready
        );
    }
    fn refresh(&mut self) -> Message {
        let RouteAction::Control(bytes) = self.poll(30_000) else {
            panic!()
        };
        let msg = wire::decode(AgentUp, &bytes).unwrap();
        assert_eq!(
            msg.body,
            Body::Refresh(wire::Renew {
                route: self.route,
                sequence: SequenceNumber::new(1)
            })
        );
        msg
    }
    fn refreshed(&self, request: &Message) -> Vec<u8> {
        frame(
            Body::Refreshed(wire::Renewed {
                route: self.route,
                sequence: SequenceNumber::new(1),
                ttl_ms: wire::LEASE_MS,
            }),
            request.request_id,
        )
    }
}

#[test]
fn explicit_activation_requires_a_live_control_link_and_local_pins() {
    let now = Instant::now();
    let mut c = new_client(now);
    let (attempt, _) = register(&mut c, now);
    assert!(
        c.receive(attempt, &frame(Body::Assigned(assigned()), Some(id())), now)
            .is_err()
    );
    for endpoint in ["127.0.0.1:0", "127.0.0.2:17446", "192.0.2.1:17446"] {
        assert!(
            c.routes(
                attempt,
                PinnedRelay {
                    endpoint: endpoint.parse().unwrap(),
                    ..pins()
                },
                now
            )
            .is_err()
        );
    }
    c.disconnected(attempt, now).unwrap();
    assert!(c.routes(attempt, pins(), now).is_err());
    assert!(c.schedule(now).unwrap().status.ready.is_none());
}

#[test]
fn reject_another_boot_control_peer_or_even_another_local_port_without_a_dial() {
    let mut lab = Lab::new();
    for n in 0..9 {
        let mut a = lab.allocation();
        let mut request = lab.allocation;
        match n {
            0 => a.route.control.binding.agent_id = id().to_string().parse().unwrap(),
            1 => a.route.control.binding.device_id = Uuid::new_v4().try_into().unwrap(),
            2 => a.route.control.boot_id = id().to_string().parse().unwrap(),
            3 => a.route.control.control_id = id().to_string().parse().unwrap(),
            4 => a.route.relay_id = Uuid::new_v4().try_into().unwrap(),
            5 => a.route.instance_id = id().into(),
            6 => a.route.peer_id = id().into(),
            7 => a.relay_url = "wss://127.0.0.1:17447/agent/v1/standby".into(),
            _ => request = Some(id()),
        }
        let raw = frame(Body::Assigned(a), request);
        assert!(
            lab.session
                .control(&mut lab.client, &raw, lab.start, wall(0))
                .is_err()
        );
        assert!(lab.session.deadline().is_none());
    }
}

#[test]
fn assignment_consumed_before_dial_and_expiry_enforced_by_both_clocks() {
    for (at, utc) in [(10_000, 100), (100, 10_000), (100, 60_000)] {
        let mut lab = Lab::new();
        let raw = lab.assign_bytes();
        assert!(
            lab.session
                .control(&mut lab.client, &raw, lab.start + ms(at), wall(utc))
                .is_err()
        );
    }
    let mut lab = Lab::new();
    let raw = lab.assign_bytes();
    let permit = lab.open();
    assert_eq!(permit.deadline, lab.start + ms(10_000));
    assert!(
        lab.session
            .control(&mut lab.client, &raw, lab.start + ms(11), wall(11))
            .is_err()
    );
    assert!(matches!(lab.poll(100), RouteAction::Idle));
    assert!(matches!(lab.poll(10_000), RouteAction::Close(Some(_))));
    assert!(matches!(lab.poll(10_001), RouteAction::Idle));
}

#[test]
fn earlier_wall_deadline_clamps_before_or_during_open() {
    let mut lab = Lab::new();
    let raw = lab.assign_bytes();
    let ControlEvent::Route(RouteAction::Open(permit)) = lab
        .session
        .control(&mut lab.client, &raw, lab.start + ms(70), wall(9950))
        .unwrap()
    else {
        panic!()
    };
    assert_eq!(permit.deadline, lab.start + ms(120));
    assert!(matches!(
        lab.session
            .poll(&mut lab.client, lab.start + ms(72), wall(10_000))
            .unwrap(),
        RouteAction::Close(Some(_))
    ));
}

#[test]
fn relay_proof_cannot_be_replayed_or_move_to_a_different_generation() {
    let mut lab = Lab::new();
    let permit = lab.open();
    let open = wire::decode(StandbyUp, &permit.bytes).unwrap();
    let example = include_bytes!(concat!(
        "../",
        env!("DN7_VERIFIED_CORE"),
        "/contracts/route/v1/fixtures/valid/standby-down.accepted.json"
    ));
    for n in 0..3 {
        let Body::Accepted(mut proof) = wire::decode(StandbyDown, example).unwrap().body else {
            panic!()
        };
        proof.route = lab.route;
        let mut request = open.request_id;
        match n {
            0 => proof.route.relay_control_id = id().into(),
            1 => proof.route.route_epoch = SequenceNumber::new(55),
            _ => request = Some(id()),
        }
        let raw = frame(Body::Accepted(proof), request);
        assert!(
            lab.session
                .accepted(&mut lab.client, &raw, lab.start + ms(20), wall(20))
                .is_err()
        );
    }
    assert_eq!(
        lab.client
            .schedule(lab.start + ms(20))
            .unwrap()
            .status
            .relay,
        Link::Connecting
    );
}

#[test]
fn registration_heartbeat_and_lease_refresh_can_cross_without_extending_each_other() {
    let mut lab = Lab::new();
    lab.ready();
    let at = lab.start + ms(30_000);
    let raw = lab.client.heartbeat(lab.attempt, None, at).unwrap();
    let ping = agent::decode(agent::Direction::ControlRequest, &raw).unwrap();
    let request = lab.refresh();
    let raw = lab.refreshed(&request);
    assert!(matches!(
        lab.deliver(&raw, 30_001),
        ControlEvent::Route(RouteAction::Refreshed)
    ));
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(60_000)));
    assert!(
        lab.client
            .schedule(at + ms(1))
            .unwrap()
            .heartbeat_at
            .is_none()
    );
    assert!(
        lab.session
            .control(&mut lab.client, &raw, at + ms(1), wall(30_001))
            .is_err()
    );
    let ack = reply(
        agent::Body::Received(agent::Received {
            control: lab.route.control,
            seq: SequenceNumber::new(1),
        }),
        ping.request_id,
    );
    assert!(matches!(
        lab.deliver(&ack, 30_002),
        ControlEvent::Agent(Event::Received)
    ));
    assert_eq!(
        lab.client.schedule(at + ms(2)).unwrap().heartbeat_at,
        Some(lab.start + ms(60_000))
    );
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(60_000)));
}

#[test]
fn transport_loss_retires_outstanding_renewal_and_never_dials_from_cache() {
    let mut lab = Lab::new();
    lab.ready();
    let req = lab.refresh();
    let at = lab.start + ms(30_001);
    let RouteAction::Close(Some(bytes)) = lab.session.lost(&mut lab.client, at).unwrap() else {
        panic!()
    };
    assert_eq!(
        wire::decode(AgentUp, &bytes).unwrap().body,
        Body::Release(lab.route)
    );
    assert!(matches!(
        lab.deliver(&lab.refreshed(&req), 30_002),
        ControlEvent::Route(RouteAction::Idle)
    ));
    assert!(matches!(lab.poll(30_003), RouteAction::Idle));
    let RouteAction::Control(bytes) = lab.poll(30_501) else {
        panic!()
    };
    let next = wire::decode(AgentUp, &bytes).unwrap();
    assert_eq!(next.body, Body::Allocate(lab.route.control));
    let replay = frame(Body::Assigned(lab.allocation()), next.request_id);
    assert!(
        lab.session
            .control(&mut lab.client, &replay, lab.start + ms(30_502), wall(200))
            .is_err()
    );
}

#[test]
fn delayed_response_to_a_lost_confirmation_cannot_cancel_its_replacement() {
    let mut lab = Lab::new();
    let req = lab.confirm();
    let prior = lab.route;
    assert!(matches!(
        lab.session
            .lost(&mut lab.client, lab.start + ms(25))
            .unwrap(),
        RouteAction::Close(Some(_))
    ));
    let RouteAction::Control(bytes) = lab.poll(550) else {
        panic!()
    };
    let request = wire::decode(AgentUp, &bytes).unwrap();
    lab.route.route_epoch = SequenceNumber::new(prior.route_epoch.get() + 1);
    lab.route.route_id = id().into();
    let frame2 = frame(Body::Assigned(lab.allocation()), request.request_id);
    assert!(matches!(
        lab.deliver(&frame2, 600),
        ControlEvent::Route(RouteAction::Open(_))
    ));
    for late in [
        frame(Body::Ready(prior), req.request_id),
        frame(Body::Revoked(prior), None),
    ] {
        assert!(matches!(
            lab.deliver(&late, 610),
            ControlEvent::Route(RouteAction::Idle)
        ));
    }
    assert_eq!(
        lab.client
            .schedule(lab.start + ms(610))
            .unwrap()
            .status
            .relay,
        Link::Connecting
    );
}

#[test]
fn route_revoke_and_owner_revoke_have_different_effects() {
    let mut lab = Lab::new();
    lab.ready();
    let raw = frame(Body::Revoked(lab.route), None);
    assert!(matches!(
        lab.deliver(&raw, 50),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    let status = lab.client.schedule(lab.start + ms(50)).unwrap().status;
    assert_eq!(status.presence, Presence::Online);
    assert!(status.ready.is_none());
    let raw = reply(agent::Body::Revoked(lab.route.control), None);
    assert!(matches!(
        lab.deliver(&raw, 60),
        ControlEvent::Agent(Event::Revoked)
    ));
    assert!(
        lab.session
            .poll(&mut lab.client, lab.start + ms(61), wall(61))
            .is_err()
    );
    assert!(lab.client.schedule(lab.start + ms(61)).unwrap().halted);
}

#[test]
fn server_retry_floor_survives_reconnect_and_stale_control_cannot_allocate() {
    let mut lab = Lab::new();
    let raw = frame(
        Body::Unavailable(wire::Wait {
            retry_after_ms: NonZeroU32::new(5_000).unwrap(),
        }),
        lab.allocation,
    );
    assert!(matches!(
        lab.deliver(&raw, 1),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    lab.client
        .disconnected(lab.attempt, lab.start + ms(2))
        .unwrap();
    let (attempt, _) = register(&mut lab.client, lab.start + ms(700));
    let mut next = lab
        .client
        .routes(attempt, pins(), lab.start + ms(700))
        .unwrap();
    assert!(
        lab.session
            .poll(&mut lab.client, lab.start + ms(800), wall(800))
            .is_err()
    );
    assert!(matches!(
        next.poll(&mut lab.client, lab.start + ms(5000), wall(5000))
            .unwrap(),
        RouteAction::Idle
    ));
    assert!(matches!(
        next.poll(&mut lab.client, lab.start + ms(5001), wall(5001))
            .unwrap(),
        RouteAction::Control(_)
    ));
}

#[test]
fn a_silent_refresh_cannot_keep_standby_alive() {
    let mut lab = Lab::new();
    lab.ready();
    let req = lab.refresh();
    assert!(matches!(lab.poll(39_999), RouteAction::Idle));
    assert!(matches!(lab.poll(40_000), RouteAction::Close(Some(_))));
    assert!(matches!(
        lab.deliver(&lab.refreshed(&req), 40_001),
        ControlEvent::Route(RouteAction::Idle)
    ));
    assert!(
        lab.client
            .schedule(lab.start + ms(40_002))
            .unwrap()
            .status
            .ready
            .is_none()
    );
}

#[test]
fn renewal_wakes_the_driver_without_expiring_an_inflight_write() {
    let mut lab = Lab::new();
    lab.ready();
    let at = lab.start + ms(29_999);
    assert_eq!(
        lab.client.schedule(at).unwrap().status.next_check,
        Some(lab.start + ms(30_000))
    );
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(30_000)));
    assert_eq!(
        lab.client.write_deadline(at).unwrap(),
        lab.start + ms(60_000)
    );
    assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(60_000)));
    lab.refresh();
    // The response timeout is a hard limit. The refresh never extends liveness.
    assert_eq!(
        lab.client.write_deadline(at + ms(1)).unwrap(),
        lab.start + ms(40_000)
    );
    assert!(lab.client.write_deadline(lab.start + ms(90_000)).is_err());
}
