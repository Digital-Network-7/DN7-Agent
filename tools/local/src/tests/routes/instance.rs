//! A correctly encoded route can use a newly provisioned Relay instance
//! while this Agent is still authorized for the old one only.
use super::*;
use dn7_policy::binding::{Binding, Node};
use dn7_protocol::placement::v1 as plan;

#[tokio::test]
async fn instance_rotation_preserves_control_receipts_and_never_dials_stale_material() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let mut cfg = local.standby().unwrap();
        cfg.placement = true;
        let mut rotated = local.standby().unwrap();
        rotated.pins.instance_id = Uuid::new_v4().to_string().parse().unwrap();
        let (listener, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &listener).await;
            let Frame::Text(raw) = peer.next().await.unwrap().unwrap() else {
                panic!()
            };
            let read = plan::decode(plan::Direction::AgentUp, raw.as_bytes()).unwrap();
            assert_eq!(read.body, plan::Body::Read(key));
            let state = plan::State {
                control: key,
                observed_ms: 1_800_000_000_000,
                binding: Some(Binding {
                    device: key.binding.device_id,
                    revision: 1,
                    current: Node {
                        relay: cfg.pins.relay_id,
                        expires_at: None,
                    },
                    successor: None,
                }),
            };
            let reply = plan::Message {
                request_id: read.request_id,
                body: plan::Body::State(state),
            };
            let payload = plan::encode(plan::Direction::AgentDown, &reply).unwrap();
            peer.send(Frame::text(String::from_utf8(payload).unwrap()))
                .await
                .unwrap();
            let identity = allocate(&mut peer, key, &rotated).await;
            let release = read_route(&mut peer, route::Direction::AgentUp).await;
            assert_eq!(release.body, route::Body::Release(identity));
            let beat = receive(&mut peer, Direction::ControlRequest).await;
            let Body::Heartbeat(value) = &beat.body else {
                panic!()
            };
            assert_eq!(value.control, key);
            send(
                &mut peer,
                Body::Received(wire::Received {
                    control: key,
                    seq: value.seq,
                }),
                Some(&beat),
            )
            .await;
            send(&mut peer, Body::Revoked(key), None).await;
        };
        let mut events = Vec::new();
        let ((), result) = tokio::join!(
            server,
            monitor(&local, &endpoint, true, Some(&cfg), |n| events.push(n))
        );
        assert_eq!(result, Err(Error::Revoked));
        assert_eq!(
            events,
            [
                Notice::Registered,
                Notice::PlacementWarning,
                Notice::StandbyUnavailable,
                Notice::Received
            ]
        );
        assert!(
            timeout(Duration::from_millis(100), standby.accept())
                .await
                .is_err()
        );
    })
    .await
    .unwrap();
}
