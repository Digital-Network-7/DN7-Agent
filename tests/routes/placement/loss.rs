//! A routine read can straddle the loss of a previously confirmed standby.
use super::*;

fn crossed() -> (Lab, plan::Message, Placement) {
    let (mut lab, req, binding) = start(&[pins()]);
    apply(&mut lab, req, binding, MIDNIGHT * 1000 - 375, 1);
    allocate(&mut lab, 2);
    lab.ready();
    let pending = query(&mut lab, 376);
    assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(10_376)));
    (lab, pending, binding)
}

#[test]
fn standby_loss_during_midnight_query_requires_one_fresh_read_before_reallocation() {
    for revoked in [false, true] {
        let (mut lab, pending, mut binding) = crossed();
        let notice = frame(Body::Revoked(lab.route), None);
        let at = lab.start + ms(377);
        if revoked {
            assert!(matches!(
                lab.deliver(&notice, 377),
                ControlEvent::Route(RouteAction::Close(None))
            ));
        } else {
            assert!(matches!(
                lab.session.lost(&mut lab.client, at).unwrap(),
                RouteAction::Close(Some(_))
            ));
        }
        let retry = lab
            .client
            .schedule(at)
            .unwrap()
            .status
            .route_retry_at
            .unwrap();
        assert!(matches!(
            lab.deliver(&notice, 378),
            ControlEvent::Route(RouteAction::Idle)
        ));
        assert!(matches!(lab.poll(378), RouteAction::Idle));
        assert_eq!(lab.session.write_deadline(), Some(lab.start + ms(10_376)));

        // The response is valid, but Server observed the route before its loss.
        // Keep the higher version as a floor even though a new read is needed.
        let previous = binding;
        binding.revision += 1;
        apply(&mut lab, pending, binding, MIDNIGHT * 1000, 379);
        let fresh = query(&mut lab, 380);
        assert_ne!(fresh.request_id, pending.request_id);
        assert!(matches!(lab.poll(381), RouteAction::Idle));
        reject(
            &mut lab,
            &state(fresh, Some(previous), MIDNIGHT * 1000 + 5),
            382,
        );
        apply(&mut lab, fresh, binding, MIDNIGHT * 1000 + 6, 383);
        assert!(matches!(lab.poll(384), RouteAction::Idle));
        assert_eq!(
            lab.client
                .schedule(lab.start + ms(384))
                .unwrap()
                .status
                .route_retry_at,
            Some(retry)
        );
        allocate(&mut lab, 1000);
    }
}

#[test]
fn expired_backoff_cannot_race_the_read_that_predates_loss() {
    let (mut lab, pending, binding) = crossed();
    lab.session
        .lost(&mut lab.client, lab.start + ms(377))
        .unwrap();
    // The first backoff is at most 500 ms. The old read is still pending.
    assert!(matches!(lab.poll(1000), RouteAction::Idle));
    apply(&mut lab, pending, binding, MIDNIGHT * 1000, 1001);
    let fresh = query(&mut lab, 1002);
    assert!(matches!(lab.poll(1003), RouteAction::Idle));
    assert!(matches!(
        lab.deliver(&state(fresh, None, MIDNIGHT * 1000 + 628), 1004),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(matches!(lab.poll(1005), RouteAction::Idle));
    assert!(lab.session.active_peer().is_none());
}

#[test]
fn a_usable_target_requires_a_fresh_read_even_without_a_future_check() {
    let (mut lab, pending, binding) = crossed();
    lab.session
        .lost(&mut lab.client, lab.start + ms(377))
        .unwrap();
    // At the end of the V1 clock range, no later midnight is representable.
    let observed = dn7_policy::MAX_TIME * 1000;
    apply(&mut lab, pending, binding, observed, 1001);
    let fresh = query(&mut lab, 1002);
    apply(&mut lab, fresh, binding, observed, 1003);
    allocate(&mut lab, 1004);
}

#[test]
fn loss_cannot_extend_the_original_read_or_bypass_a_null_plan_backoff() {
    let (mut lab, pending, binding) = crossed();
    lab.session
        .lost(&mut lab.client, lab.start + ms(377))
        .unwrap();
    reject(
        &mut lab,
        &state(pending, Some(binding), MIDNIGHT * 1000),
        10_376,
    );
    assert!(matches!(
        lab.session
            .poll(&mut lab.client, lab.start + ms(10_376), wall(10_376)),
        Err(Error::Expired)
    ));

    let (mut lab, pending, binding) = crossed();
    lab.session
        .lost(&mut lab.client, lab.start + ms(377))
        .unwrap();
    assert!(matches!(
        lab.deliver(&state(pending, None, MIDNIGHT * 1000), 378),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    assert!(matches!(lab.poll(5377), RouteAction::Idle));
    let fresh = query(&mut lab, 8378);
    apply(&mut lab, fresh, binding, MIDNIGHT * 1000 + 8002, 8379);
    allocate(&mut lab, 8380);
}

#[test]
fn explicit_server_wait_during_a_read_does_not_trigger_a_loss_retry() {
    let (mut lab, req, binding) = start(&[pins()]);
    apply(&mut lab, req, binding, MIDNIGHT * 1000 - 24, 1);
    allocate(&mut lab, 2);
    let confirm = lab.confirm();
    let pending = query(&mut lab, 25);
    let denied = frame(
        Body::Unavailable(wire::Wait {
            retry_after_ms: NonZeroU32::new(5_000).unwrap(),
        }),
        confirm.request_id,
    );
    assert!(matches!(
        lab.deliver(&denied, 26),
        ControlEvent::Route(RouteAction::Close(None))
    ));
    apply(&mut lab, pending, binding, MIDNIGHT * 1000, 27);
    assert!(matches!(lab.poll(5025), RouteAction::Idle));
    allocate(&mut lab, 5026);
}
