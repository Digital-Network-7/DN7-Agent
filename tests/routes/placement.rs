//! Schedule tests use independent Server UTC and Agent monotonic clocks.
use super::*;
#[path = "placement/instance.rs"]
mod instance;
#[path = "placement/loss.rs"]
mod loss;
use dn7_agent::protocol::Error;
use dn7_policy::binding::{Binding as Placement, HANDOVER_LEAD, Node};
use dn7_protocol::placement::v1 as plan;

const MIDNIGHT: u64 = 20_000 * 86_400 + 57_600;
const AFTERNOON: u64 = MIDNIGHT + 15 * 3600;

fn other() -> PinnedRelay {
    PinnedRelay {
        relay_id: Uuid::new_v4().try_into().unwrap(),
        instance_id: id().to_string().parse().unwrap(),
        peer_id: id().to_string().parse().unwrap(),
        endpoint: "127.0.0.1:17447".parse().unwrap(),
    }
}

fn start(allowed: &[PinnedRelay]) -> (Lab, plan::Message, Placement) {
    let start = Instant::now();
    let mut client = new_client(start);
    let (attempt, control) = register(&mut client, start);
    let session = client.scheduled_routes(attempt, allowed, start).unwrap();
    let route = Route {
        control,
        ..assigned().route
    };
    let mut lab = Lab {
        start,
        client,
        session,
        attempt,
        route,
        allocation: None,
    };
    let req = query(&mut lab, 0);
    let binding = Placement {
        device: control.binding.device_id,
        revision: 4,
        current: Node {
            relay: pins().relay_id,
            expires_at: None,
        },
        successor: None,
    };
    (lab, req, binding)
}

fn query(lab: &mut Lab, at: u64) -> plan::Message {
    let RouteAction::Control(bytes) = lab.poll(at) else {
        panic!("expected query")
    };
    let req = plan::decode(plan::Direction::AgentUp, &bytes).unwrap();
    assert_eq!(req.body, plan::Body::Read(lab.route.control));
    req
}

fn state(request: plan::Message, binding: Option<Placement>, observed_ms: u64) -> Vec<u8> {
    let plan::Body::Read(control) = request.body else {
        panic!()
    };
    plan::encode(
        plan::Direction::AgentDown,
        &plan::Message {
            request_id: request.request_id,
            body: plan::Body::State(plan::State {
                control,
                binding,
                observed_ms,
            }),
        },
    )
    .unwrap()
}

fn apply(lab: &mut Lab, req: plan::Message, placement: Placement, observed_ms: u64, at: u64) {
    assert!(matches!(
        lab.deliver(&state(req, Some(placement), observed_ms), at),
        ControlEvent::Route(RouteAction::Idle)
    ));
}

fn allocate(lab: &mut Lab, at: u64) {
    let RouteAction::Control(bytes) = lab.poll(at) else {
        panic!("expected allocation")
    };
    let req = wire::decode(AgentUp, &bytes).unwrap();
    assert_eq!(req.body, Body::Allocate(lab.route.control));
    lab.allocation = req.request_id;
}

fn reject(lab: &mut Lab, raw: &[u8], at: u64) {
    assert!(
        lab.session
            .control(&mut lab.client, raw, lab.start + ms(at), wall(at as i64))
            .is_err()
    );
}

#[test]
fn no_dial_before_a_fresh_exact_state_and_local_approval() {
    let (mut lab, req, binding) = start(&[pins()]);
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(10_000)));
    assert!(matches!(lab.poll(1), RouteAction::Idle));
    let mut bad = req;
    bad.request_id = id();
    reject(&mut lab, &state(bad, Some(binding), MIDNIGHT * 1000), 2);
    let mut second = lab.route.control;
    second.control_id = id().to_string().parse().unwrap();
    bad = plan::Message {
        body: plan::Body::Read(second),
        ..req
    };
    reject(&mut lab, &state(bad, Some(binding), MIDNIGHT * 1000), 3);
    apply(&mut lab, req, binding, MIDNIGHT * 1000, 4);
    reject(&mut lab, &state(req, Some(binding), MIDNIGHT * 1000), 5);
    assert!(lab.session.active_peer().is_none());
    allocate(&mut lab, 6);
    lab.open();
    assert_eq!(lab.session.active_peer(), Some(pins()));
}

#[test]
fn null_and_unapproved_nodes_never_dial_or_erase_history() {
    let (mut lab, req, mut binding) = start(&[pins()]);
    binding.current.relay = other().relay_id;
    let refused = state(req, Some(binding), AFTERNOON * 1000);
    assert!(matches!(
        lab.deliver(&refused, 1),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(lab.session.placement_warning());
    assert!(matches!(lab.poll(100), RouteAction::Idle));
    let second = query(&mut lab, 9_000);
    assert!(matches!(
        lab.deliver(&state(second, None, AFTERNOON * 1000 + 9000), 9001),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(lab.session.placement_warning());
    assert!(matches!(lab.poll(9100), RouteAction::Idle));
    let third = query(&mut lab, 26_000);
    binding.current.relay = pins().relay_id;
    reject(
        &mut lab,
        &state(third, Some(binding), AFTERNOON * 1000 + 26000),
        26001,
    );
    binding.revision += 1;
    apply(&mut lab, third, binding, AFTERNOON * 1000 + 26000, 26002);
    assert!(!lab.session.placement_warning());
    allocate(&mut lab, 26003);
}

#[test]
fn beijing_midnight_duplicates_and_backward_time_do_not_shift_the_boundary() {
    let (mut lab, req, mut binding) = start(&[pins()]);
    apply(&mut lab, req, binding, MIDNIGHT * 1000 - 375, 10);
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(385)));
    let second = query(&mut lab, 385);
    assert_ne!(second.request_id, req.request_id);
    reject(
        &mut lab,
        &state(second, Some(binding), MIDNIGHT * 1000 - 376),
        386,
    );
    binding.revision -= 1;
    reject(
        &mut lab,
        &state(second, Some(binding), MIDNIGHT * 1000),
        387,
    );
    binding.revision += 1;
    apply(&mut lab, second, binding, MIDNIGHT * 1000, 388);
    assert_eq!(
        lab.session.deadline(),
        Some(lab.start + ms(388 + 86_400_000))
    );
    allocate(&mut lab, 389);
}

#[test]
fn exact_non_midnight_cutover_closes_the_old_standby_and_authorizes_only_the_new_peer() {
    let next = other();
    let (mut lab, req, mut binding) = start(&[pins(), next]);
    binding.current.expires_at = Some(AFTERNOON + HANDOVER_LEAD);
    binding.successor = Some(Node {
        relay: next.relay_id,
        expires_at: None,
    });
    apply(&mut lab, req, binding, AFTERNOON * 1000 - 2000, 1);
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(2001)));
    allocate(&mut lab, 2);
    let confirm = lab.confirm();
    assert!(matches!(
        lab.deliver(&frame(Body::Ready(lab.route), confirm.request_id), 25),
        ControlEvent::Route(RouteAction::Ready)
    ));
    assert!(matches!(lab.poll(2000), RouteAction::Idle));
    let second = query(&mut lab, 2001);
    let ControlEvent::Route(RouteAction::Close(Some(release))) =
        lab.deliver(&state(second, Some(binding), AFTERNOON * 1000), 2002)
    else {
        panic!()
    };
    assert_eq!(
        wire::decode(AgentUp, &release).unwrap().body,
        Body::Release(lab.route)
    );
    assert!(lab.session.active_peer().is_none());
    allocate(&mut lab, 2600);
    let mut new = lab.allocation();
    new.route.relay_id = next.relay_id;
    new.route.instance_id = next.instance_id;
    new.route.peer_id = next.peer_id;
    new.route.route_epoch = SequenceNumber::new(lab.route.route_epoch.get() + 1);
    new.route.route_id = id().to_string().parse().unwrap();
    new.relay_url = format!("wss://{}{}", next.endpoint, wire::STANDBY_PATH);
    let bytes = frame(Body::Assigned(new), lab.allocation);
    assert!(matches!(
        lab.deliver(&bytes, 2601),
        ControlEvent::Route(RouteAction::Open(_))
    ));
    assert_eq!(lab.session.active_peer(), Some(next));
}

#[test]
fn missing_replacement_warns_and_hard_expiry_precedes_observation_latency() {
    let (mut lab, req, mut binding) = start(&[pins()]);
    binding.current.expires_at = Some(AFTERNOON);
    apply(&mut lab, req, binding, AFTERNOON * 1000 - 2400, 5);
    assert!(lab.session.placement_warning());
    allocate(&mut lab, 6);
    let open = lab.open();
    assert_eq!(open.deadline, lab.start + ms(2400));
    assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(2400)));
    assert!(matches!(lab.poll(2399), RouteAction::Idle));
    assert!(matches!(lab.poll(2400), RouteAction::Close(Some(_))));
    assert!(lab.session.active_peer().is_none());
    let second = query(&mut lab, 2401);
    assert!(matches!(
        lab.deliver(&state(second, Some(binding), AFTERNOON * 1000), 2410),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(matches!(lab.poll(2412), RouteAction::Idle));
    assert_eq!(
        lab.client
            .schedule(lab.start + ms(2413))
            .unwrap()
            .status
            .presence,
        Presence::Online
    );
}

#[test]
fn reconnect_requires_a_new_query_even_after_the_timer_was_missed() {
    let next = other();
    let (mut lab, req, mut binding) = start(&[pins(), next]);
    binding.current.expires_at = Some(AFTERNOON + HANDOVER_LEAD);
    binding.successor = Some(Node {
        relay: next.relay_id,
        expires_at: None,
    });
    apply(&mut lab, req, binding, AFTERNOON * 1000 - 1000, 1);
    lab.client
        .disconnected(lab.attempt, lab.start + ms(2))
        .unwrap();
    let now = lab.start + ms(2000);
    let (attempt, control) = register(&mut lab.client, now);
    lab.route.control = control;
    lab.session = lab
        .client
        .scheduled_routes(attempt, &[pins(), next], now)
        .unwrap();
    let fresh = query(&mut lab, 2000);
    reject(
        &mut lab,
        &state(req, Some(binding), AFTERNOON * 1000 + 500),
        2001,
    );
    let old = Placement {
        revision: 3,
        ..binding
    };
    reject(
        &mut lab,
        &state(fresh, Some(old), AFTERNOON * 1000 + 500),
        2002,
    );
    apply(&mut lab, fresh, binding, AFTERNOON * 1000 + 500, 2003);
    allocate(&mut lab, 2004);
    let wrong = lab.assign_bytes();
    assert!(matches!(
        lab.deliver(&wrong, 2005),
        ControlEvent::Route(RouteAction::Close(Some(_)))
    ));
    assert!(lab.session.active_peer().is_none());
    query(&mut lab, 2006);
}

#[test]
fn query_deadline_is_exclusive_even_if_the_reply_is_valid() {
    let (mut lab, req, binding) = start(&[pins()]);
    let raw = state(req, Some(binding), AFTERNOON * 1000);
    reject(&mut lab, &raw, 10000);
    assert!(matches!(
        lab.session
            .poll(&mut lab.client, lab.start + ms(10000), wall(10000)),
        Err(Error::Expired)
    ));
}

#[test]
fn duplicate_or_ambiguous_profiles_are_rejected_before_any_control_read() {
    let now = Instant::now();
    let mut client = new_client(now);
    let (attempt, _) = register(&mut client, now);
    assert!(client.scheduled_routes(attempt, &[], now).is_err());
    for peer in [
        pins(),
        PinnedRelay {
            endpoint: pins().endpoint,
            ..other()
        },
        PinnedRelay {
            peer_id: pins().peer_id,
            ..other()
        },
        PinnedRelay {
            instance_id: pins().instance_id,
            ..other()
        },
        PinnedRelay {
            relay_id: pins().relay_id,
            ..other()
        },
        PinnedRelay {
            endpoint: "192.0.2.1:17447".parse().unwrap(),
            ..other()
        },
    ] {
        assert!(
            client
                .scheduled_routes(attempt, &[pins(), peer], now)
                .is_err()
        );
    }
    assert!(
        client
            .scheduled_routes(attempt, &[pins(), other()], now)
            .is_ok()
    );
}

#[test]
fn midnight_only_wakes_the_driver_but_an_outstanding_read_has_a_hard_timeout() {
    let (mut lab, req, binding) = start(&[pins()]);
    assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(10_000)));
    apply(&mut lab, req, binding, MIDNIGHT * 1000 - 1, 5);
    assert_eq!(lab.session.deadline(), Some(lab.start + ms(6)));
    assert_eq!(lab.session.write_deadline(), None);
    let _ = query(&mut lab, 6);
    assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(10_006)));
}

#[test]
fn missed_retirement_never_allows_dial_and_only_a_fresh_plan_clears_the_warning() {
    let next = other();
    let (mut lab, req, mut binding) = start(&[pins(), next]);
    binding.current.expires_at = Some(AFTERNOON);
    let expired = state(req, Some(binding), AFTERNOON * 1000);
    assert!(matches!(
        lab.deliver(&expired, 2),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(lab.session.placement_warning());
    assert!(matches!(lab.poll(3), RouteAction::Idle));
    lab.client
        .disconnected(lab.attempt, lab.start + ms(4))
        .unwrap();
    let now = lab.start + ms(2000);
    let (attempt, control) = register(&mut lab.client, now);
    lab.route.control = control;
    lab.session = lab
        .client
        .scheduled_routes(attempt, &[pins(), next], now)
        .unwrap();
    let transient = query(&mut lab, 2000);
    assert!(matches!(
        lab.deliver(&state(transient, None, AFTERNOON * 1000 + 2000), 2001),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(lab.session.placement_warning());
    assert!(lab.session.active_peer().is_none());
    let fresh = query(&mut lab, 11000);
    binding.successor = Some(Node {
        relay: next.relay_id,
        expires_at: None,
    });
    reject(
        &mut lab,
        &state(fresh, Some(binding), AFTERNOON * 1000 + 11000),
        11001,
    );
    assert!(lab.session.placement_warning());
    binding.revision += 1;
    apply(&mut lab, fresh, binding, AFTERNOON * 1000 + 11000, 11002);
    assert!(!lab.session.placement_warning());
    assert!(lab.session.active_peer().is_none());
    allocate(&mut lab, 11003);
}

#[test]
fn no_assignment_is_quiet_but_an_expiry_crossed_in_transit_is_not() {
    let (mut lab, req, mut binding) = start(&[pins()]);
    assert!(matches!(
        lab.deliver(&state(req, None, AFTERNOON * 1000), 1),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(!lab.session.placement_warning());
    let next = query(&mut lab, 9000);
    binding.current.expires_at = Some(AFTERNOON + 10);
    assert!(matches!(
        lab.deliver(&state(next, Some(binding), AFTERNOON * 1000 + 9999), 9002),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(lab.session.placement_warning());
    assert!(lab.session.active_peer().is_none());
}
