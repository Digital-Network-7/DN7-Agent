use super::*;

#[test]
fn instance_peer_and_endpoint_changes_only_suspend_the_scheduled_standby() {
    for changed in 0..3 {
        let (mut lab, req, binding) = start(&[pins()]);
        apply(&mut lab, req, binding, AFTERNOON * 1000, 1);
        allocate(&mut lab, 2);
        let mut offer = lab.allocation();
        match changed {
            0 => offer.route.instance_id = id().into(),
            1 => offer.route.peer_id = id().into(),
            _ => offer.relay_url = format!("wss://127.0.0.1:17448{}", wire::STANDBY_PATH),
        }
        let key = offer.route;
        let raw = frame(Body::Assigned(offer), lab.allocation);
        let ControlEvent::Route(RouteAction::Close(Some(bytes))) = lab.deliver(&raw, 3) else {
            panic!()
        };
        assert_eq!(
            wire::decode(AgentUp, &bytes).unwrap().body,
            Body::Release(key)
        );
        assert!(lab.session.active_peer().is_none());
        assert!(lab.session.placement_warning());
        assert_eq!(
            lab.client.schedule(lab.start + ms(3)).unwrap().attempt,
            Some(lab.attempt)
        );
        assert!(matches!(lab.poll(4), RouteAction::Idle));
        assert!(matches!(
            lab.deliver(&frame(Body::Revoked(key), None), 5),
            ControlEvent::Route(RouteAction::Idle)
        ));
        let wake = lab
            .session
            .deadline()
            .unwrap()
            .duration_since(lab.start)
            .as_millis() as u64;
        assert!((5_003..=8_003).contains(&wake));
        assert!(matches!(lab.poll(wake - 1), RouteAction::Idle));
        let q = query(&mut lab, wake);
        apply(&mut lab, q, binding, AFTERNOON * 1000 + wake, wake + 1);
        // A placement names the logical Relay only. It cannot establish
        // that the per-instance mismatch is resolved.
        assert!(lab.session.placement_warning());
        allocate(&mut lab, wake + 2);
        reject(&mut lab, &raw, wake + 3);
        lab.route.route_id = id().into();
        lab.route.route_epoch = SequenceNumber::new(lab.route.route_epoch.get() + 1);
        let ControlEvent::Route(RouteAction::Open(permit)) =
            lab.deliver(&lab.assign_bytes(), wake + 4)
        else {
            panic!()
        };
        assert_eq!(lab.session.active_peer(), Some(pins()));
        assert!(lab.session.placement_warning());
        let request = wire::decode(StandbyUp, &permit.bytes).unwrap();
        let valid = include_bytes!(concat!(
            "../../../",
            env!("DN7_VERIFIED_CORE"),
            "/contracts/route/v1/fixtures/valid/standby-down.accepted.json"
        ));
        let Body::Accepted(proof) = wire::decode(StandbyDown, valid).unwrap().body else {
            panic!()
        };
        let bytes = frame(
            Body::Accepted(wire::Proof {
                route: lab.route,
                ..proof
            }),
            request.request_id,
        );
        let RouteAction::Control(confirmation) = lab
            .session
            .accepted(
                &mut lab.client,
                &bytes,
                lab.start + ms(wake + 5),
                wall((wake + 5) as i64),
            )
            .unwrap()
        else {
            panic!()
        };
        let confirm = wire::decode(AgentUp, &confirmation).unwrap();
        assert!(matches!(
            lab.deliver(&frame(Body::Ready(lab.route), confirm.request_id), wake + 6),
            ControlEvent::Route(RouteAction::Ready)
        ));
        assert!(!lab.session.placement_warning());
    }
}

#[test]
fn a_new_instance_never_relaxes_correlation_or_device_ownership() {
    let (mut lab, req, binding) = start(&[pins()]);
    apply(&mut lab, req, binding, AFTERNOON * 1000, 1);
    allocate(&mut lab, 2);
    let mut offer = lab.allocation();
    offer.route.instance_id = id().into();
    reject(&mut lab, &frame(Body::Assigned(offer), Some(id())), 3);
    let mut offer = lab.allocation();
    offer.route.instance_id = id().into();
    offer.route.control.control_id = id().to_string().parse().unwrap();
    let raw = frame(Body::Assigned(offer), lab.allocation);
    reject(&mut lab, &raw, 4);
    assert!(!lab.session.placement_warning());
    assert!(lab.session.active_peer().is_none());
    lab.open();
}
