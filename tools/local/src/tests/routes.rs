//! The real foreground client talks to two independently authenticated peers.
use super::*;
use crate::config::Standby;
use dn7_protocol::route::v1 as route;
use dn7_types::{RequestId, SequenceNumber};
use std::{net::Ipv4Addr, time::Instant};
use tokio::{io::AsyncReadExt, net::TcpListener};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::handshake::server::{Request, Response},
};

mod expiry;
mod instance;

const LIMIT: Duration = Duration::from_secs(10);

async fn standby_listener(f: &Fixture) -> TcpListener {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let path = f.agent().join("routes.json");
    let mut doc: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    doc["standby"] = serde_json::Value::String(listener.local_addr().unwrap().to_string());
    fs::write(path, serde_json::to_vec(&doc).unwrap()).unwrap();
    listener
}

pub(super) async fn registered(f: &Fixture, listener: &TcpListener) -> (Peer, wire::Control) {
    let mut socket = f.accept(listener, Role::Control).await;
    let req = receive(&mut socket, Direction::ControlRequest).await;
    let Body::Register(reg) = &req.body else {
        panic!()
    };
    let control = wire::Control {
        binding: reg.binding,
        boot_id: reg.boot_id,
        control_id: Uuid::new_v4().to_string().parse().unwrap(),
    };
    let reply = wire::Registered {
        control,
        heartbeat_ms: NonZeroU32::new(1_000).unwrap(),
    };
    send(&mut socket, Body::Registered(reply), Some(&req)).await;
    (socket, control)
}

async fn read_route(peer: &mut Peer, leg: route::Direction) -> route::Message {
    let Frame::Text(raw) = peer.next().await.unwrap().unwrap() else {
        panic!()
    };
    route::decode(leg, raw.as_bytes()).unwrap()
}
async fn send_route(peer: &mut Peer, body: route::Body, request_id: Option<RequestId>) {
    let bytes = route::encode(body.direction(), &route::Message { body, request_id }).unwrap();
    peer.send(Frame::text(String::from_utf8(bytes).unwrap()))
        .await
        .unwrap()
}
async fn allocate(server: &mut Peer, control: wire::Control, cfg: &Standby) -> route::Route {
    let req = read_route(server, route::Direction::AgentUp).await;
    assert_eq!(req.body, route::Body::Allocate(control));
    let pins = cfg.pins;
    let route = route::Route {
        control,
        route_id: Uuid::new_v4().to_string().parse().unwrap(),
        route_epoch: SequenceNumber::new(1),
        relay_id: pins.relay_id,
        instance_id: pins.instance_id,
        relay_control_id: Uuid::new_v4().to_string().parse().unwrap(),
        peer_id: pins.peer_id,
    };
    let allocation = route::Assigned {
        route,
        relay_url: format!("wss://{}{}", pins.endpoint, route::STANDBY_PATH),
        ttl_ms: NonZeroU32::new(3_000).unwrap(),
        expires_at: timestamp(3),
        ticket: format!("dn7r1_{}", "A".repeat(43)).parse().unwrap(),
        ticket_ttl_ms: NonZeroU32::new(2_500).unwrap(),
        ticket_expires_at: timestamp(2),
    };
    send_route(server, route::Body::Assigned(allocation), req.request_id).await;
    route
}

async fn confirm(
    f: &Fixture,
    server: &mut Peer,
    listener: &TcpListener,
    identity: route::Route,
) -> Peer {
    let stream = listener.accept().await.unwrap().0;
    let tls = f.standby_tls().accept(stream).await.unwrap();
    let cert = tls.get_ref().1.peer_certificates().unwrap();
    assert_eq!(cert.len(), 1);
    assert_eq!(
        cert[0].as_ref(),
        fs::read(
            f.root()
                .join("relay-routes")
                .join(format!("{}.der", identity.peer_id))
        )
        .unwrap()
    );
    let mut socket = accept_hdr_async(tls, |request: &Request, response: Response| {
        assert_eq!(request.uri().to_string(), route::STANDBY_PATH);
        assert_eq!(
            request.headers()["host"],
            listener.local_addr().unwrap().to_string()
        );
        for key in [
            "authorization",
            "cookie",
            "origin",
            "sec-websocket-extensions",
            "sec-websocket-protocol",
        ] {
            assert!(!request.headers().contains_key(key));
        }
        Ok(response)
    })
    .await
    .unwrap();
    let req = read_route(&mut socket, route::Direction::StandbyUp).await;
    let route::Body::Open(open) = req.body else {
        panic!()
    };
    assert_eq!(open.route, identity);
    assert_eq!(open.ticket.expose(), format!("dn7r1_{}", "A".repeat(43)));
    let receipt = format!("dn7c1_{}", "A".repeat(43));
    let proof = route::Proof {
        route: identity,
        challenge: receipt.parse().unwrap(),
    };
    send_route(&mut socket, route::Body::Accepted(proof), req.request_id).await;
    let confirm = read_route(server, route::Direction::AgentUp).await;
    let route::Body::Confirm(proof) = confirm.body else {
        panic!()
    };
    assert_eq!(proof.route, identity);
    assert_eq!(proof.challenge.expose(), receipt);
    send_route(server, route::Body::Ready(identity), confirm.request_id).await;
    socket
}

#[tokio::test]
async fn server_is_first_even_with_a_persisted_binding_and_valid_standby_material() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let cfg = local.standby().unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        // The first TLS handshake deliberately stalls. Even a complete
        // local trust bundle must not cause another network connection.
        let check = async {
            let _server = control.accept().await.unwrap();
            assert!(
                timeout(Duration::from_millis(200), standby.accept())
                    .await
                    .is_err()
            );
        };
        tokio::select! {
            _=check=>{},
            _=monitor(&local,&endpoint,false,Some(&cfg),|_|panic!())=>panic!(),
        }
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn opt_out_leaves_the_existing_agent_connection_unchanged() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &control).await;
            assert!(
                timeout(Duration::from_millis(100), peer.next())
                    .await
                    .is_err()
            );
            assert!(
                timeout(Duration::from_millis(100), standby.accept())
                    .await
                    .is_err()
            );
            send(&mut peer, Body::Revoked(key), None).await;
            let _ = peer.next().await;
        };
        let ((), outcome) = tokio::join!(
            server,
            monitor(&local, &endpoint, false, None, |n| assert_eq!(
                n,
                Notice::Registered
            ))
        );
        assert_eq!(outcome, Err(Error::Revoked));
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn registered_control_preempts_a_stalled_standby_handshake() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let cfg = local.standby().unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &control).await;
            allocate(&mut peer, key, &cfg).await;
            let (mut stalled, _) = standby.accept().await.unwrap();
            let now = Instant::now();
            send(&mut peer, Body::Revoked(key), None).await;
            let _ = peer.next().await;
            let mut buffer = [0u8; 4096];
            while let Ok(1..) = stalled.read(&mut buffer).await {}
            assert!(now.elapsed() < Duration::from_secs(2));
        };
        let ((), outcome) = tokio::join!(
            server,
            monitor(&local, &endpoint, false, Some(&cfg), |n| assert_eq!(
                n,
                Notice::Registered
            ))
        );
        assert_eq!(outcome, Err(Error::Revoked));
        assert!(f.agent().join("retired").exists());
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn trusted_ca_with_wrong_pinned_leaf_receives_no_websocket_request() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        let other = Fixture::new_with_routes(true);
        let listener = standby_listener(&f).await;
        fs::copy(
            other.agent().join("standby.der"),
            f.agent().join("standby.der"),
        )
        .unwrap();
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        let cfg = local.standby().unwrap();
        let relay = async {
            let stream = listener.accept().await.unwrap().0;
            let mut tls = f.standby_tls().accept(stream).await.unwrap();
            let mut buf = [0; 1];
            assert!(!matches!(tls.read(&mut buf).await, Ok(1..)));
        };
        let ((), result) = tokio::join!(relay, cfg.endpoint.as_ref().unwrap().connect());
        assert!(matches!(result, Err(Error::Tls)));
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn two_signed_links_ping_only_renew_independently_and_drop_on_owner_revoke() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let cfg = local.standby().unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &control).await;
            let route = allocate(&mut peer, key, &cfg).await;
            let mut relay = confirm(&f, &mut peer, &standby, route).await;
            relay.send(Frame::Ping(vec![7].into())).await.unwrap();
            assert_eq!(
                relay.next().await.unwrap().unwrap(),
                Frame::Pong(vec![7].into())
            );
            let heartbeat = receive(&mut peer, Direction::ControlRequest).await;
            let Body::Heartbeat(value) = &heartbeat.body else {
                panic!()
            };
            assert_eq!(value.control, key);
            // Keep the heartbeat pending while renewing the independent lease.
            let req = read_route(&mut peer, route::Direction::AgentUp).await;
            let route::Body::Refresh(refresh) = req.body else {
                panic!()
            };
            assert_eq!(refresh.route, route);
            assert_eq!(refresh.sequence.get(), 1);
            let renewed = route::Renewed {
                route,
                sequence: refresh.sequence,
                ttl_ms: route::LEASE_MS,
            };
            send_route(&mut peer, route::Body::Refreshed(renewed), req.request_id).await;
            send(
                &mut peer,
                Body::Received(wire::Received {
                    control: key,
                    seq: value.seq,
                }),
                Some(&heartbeat),
            )
            .await;
            send(&mut peer, Body::Revoked(key), None).await;
            let _ = peer.next().await;
            assert!(!matches!(
                relay.next().await,
                Some(Ok(Frame::Text(_) | Frame::Binary(_)))
            ));
        };
        let mut notes = Vec::new();
        let ((), outcome) = tokio::join!(
            server,
            monitor(&local, &endpoint, false, Some(&cfg), |n| notes.push(n))
        );
        assert_eq!(outcome, Err(Error::Revoked));
        assert_eq!(
            notes,
            [
                Notice::Registered,
                Notice::StandbyReady,
                Notice::StandbyRefreshed,
                Notice::Received
            ]
        );
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn unexpected_application_traffic_releases_only_that_route() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let cfg = local.standby().unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &control).await;
            let route = allocate(&mut peer, key, &cfg).await;
            let mut relay = confirm(&f, &mut peer, &standby, route).await;
            relay.send(Frame::Ping(vec![1].into())).await.unwrap();
            assert!(matches!(
                relay.next().await.unwrap().unwrap(),
                Frame::Pong(_)
            ));
            relay.send(Frame::Binary(vec![1].into())).await.unwrap();
            let release = read_route(&mut peer, route::Direction::AgentUp).await;
            assert_eq!(release.body, route::Body::Release(route));
            assert!(release.request_id.is_none());
            send(&mut peer, Body::Revoked(key), None).await;
            let _ = peer.next().await;
        };
        let mut notes = Vec::new();
        let ((), outcome) = tokio::join!(
            server,
            monitor(&local, &endpoint, false, Some(&cfg), |n| notes.push(n))
        );
        assert_eq!(outcome, Err(Error::Revoked));
        assert!(notes.contains(&Notice::StandbyUnavailable));
    })
    .await
    .unwrap()
}

#[test]
fn standby_material_is_private_and_cannot_reuse_enrollment_or_control() {
    let plain = Fixture::new();
    assert!(
        Local::open(&plain.agent(), Role::Enrollment)
            .unwrap()
            .standby()
            .is_err()
    );
    for (from, to) in [
        ("agent-ca.der", "standby-ca.der"),
        ("control.der", "peer.der"),
        ("enrollment.der", "standby.der"),
        ("peer.der", "standby.der"),
        ("control.key", "peer.key"),
        ("enrollment.key", "peer.key"),
    ] {
        let f = Fixture::new_with_routes(true);
        fs::copy(f.agent().join(from), f.agent().join(to)).unwrap();
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        assert!(matches!(local.standby(), Err(Error::Configuration)));
    }
    let f = Fixture::new_with_routes(true);
    for unexpected in ["peer.key", "standby.key", "instance.key", "control-ca.key"] {
        assert!(!f.root().join("server-routes").join(unexpected).exists());
    }
    assert!(!f.root().join("relay-routes/control.key").exists());
    assert_eq!(
        fs::read(f.root().join("server-routes/control.der")).unwrap(),
        fs::read(f.root().join("relay-routes/control.der")).unwrap()
    );
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    let path = f.agent().join("peer.key");
    fs::set_permissions(path, fs::Permissions::from_mode(0o640)).unwrap();
    assert!(local.standby().is_err());
}

#[test]
fn legitimate_second_installation_credentials_cannot_replace_either_identity() {
    for role in ["peer", "control"] {
        let f = Fixture::new_with_routes(true);
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        for suffix in ["der", "key"] {
            let name = format!("{role}.{suffix}");
            fs::copy(f.root().join("agent2").join(&name), f.agent().join(&name)).unwrap();
        }
        if role == "peer" {
            assert!(matches!(local.standby(), Err(Error::Configuration)));
        } else {
            assert!(matches!(
                local.identity(Role::Control),
                Err(Error::Configuration)
            ));
        }
    }
}

#[test]
fn no_positional_alias_or_remote_target_in_local_metadata() {
    let f = Fixture::new_with_routes(true);
    let path = f.agent().join("routes.json");
    let config: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    let array = serde_json::json!([
        config["relay_id"],
        config["instance_id"],
        config["peer_id"],
        config["standby"]
    ]);
    fs::write(&path, serde_json::to_vec(&array).unwrap()).unwrap();
    assert!(matches!(local.standby(), Err(Error::Configuration)));
    for invalid in [
        "localhost:17446",
        "192.0.2.1:17446",
        "127.0.0.1:0",
        "127.0.0.1:01744",
        "127.0.0.2:17446",
    ] {
        let mut changed = config.clone();
        changed["standby"] = serde_json::Value::String(invalid.to_string());
        fs::write(&path, serde_json::to_vec(&changed).unwrap()).unwrap();
        assert!(matches!(local.standby(), Err(Error::Configuration)));
    }
    local.store(binding().try_into().unwrap()).unwrap();
    let stored = f.agent().join("binding.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&stored).unwrap()).unwrap();
    data["binding"] =
        serde_json::json!([data["binding"]["device_id"], data["binding"]["agent_id"]]);
    fs::write(stored, serde_json::to_vec(&data).unwrap()).unwrap();
    assert!(matches!(local.binding(), Err(Error::Configuration)));
}

#[tokio::test]
async fn scheduled_profiles_are_local_distinct_and_non_recursive() {
    use std::os::unix::fs::{DirBuilderExt, symlink};
    let f = Fixture::new_with_routes(true);
    let other = Fixture::new_with_routes(true);
    approved(&f).await;
    let local = Local::open(&f.agent(), Role::Control).unwrap();
    let main = f.agent().join("routes.json");
    let mut cfg: serde_json::Value = serde_json::from_slice(&fs::read(&main).unwrap()).unwrap();
    let mut second: serde_json::Value =
        serde_json::from_slice(&fs::read(other.agent().join("routes.json")).unwrap()).unwrap();
    let id = second["relay_id"].as_str().unwrap().to_owned();
    let slot = f.agent().join(&id);
    cfg["alternates"] = serde_json::json!([id]);
    fs::write(&main, cfg.to_string()).unwrap();
    assert!(local.standby().is_err());
    cfg["placement"] = serde_json::json!(true);
    fs::write(&main, cfg.to_string()).unwrap();
    assert!(local.standby().is_err());
    symlink(other.agent(), &slot).unwrap();
    assert!(local.standby().is_err());
    fs::remove_file(&slot).unwrap();
    fs::DirBuilder::new().mode(0o700).create(&slot).unwrap();
    for name in [
        "routes.json",
        "peer.der",
        "peer.key",
        "standby-ca.der",
        "standby.der",
    ] {
        fs::copy(other.agent().join(name), slot.join(name)).unwrap();
    }
    // Endpoint collision despite independent certificates.
    assert!(local.standby().is_err());
    second["standby"] = serde_json::json!("127.0.0.1:17447");
    fs::write(slot.join("routes.json"), second.to_string()).unwrap();
    let loaded = local.standby().unwrap();
    let peers = loaded.profiles();
    assert_eq!(peers.len(), 2);
    assert_eq!(peers[1].relay_id.to_string(), id);
    assert!(loaded.lookup(peers[1]).is_some());
    let mut changed = peers[1];
    changed.peer_id = peers[0].peer_id;
    assert!(loaded.lookup(changed).is_none());
    for (field, value) in [
        ("alternates", serde_json::json!([cfg["relay_id"]])),
        ("placement", serde_json::json!(true)),
        ("relay_id", cfg["relay_id"].clone()),
        ("instance_id", cfg["instance_id"].clone()),
        ("standby", serde_json::json!("192.0.2.1:17447")),
        ("peer_id", cfg["peer_id"].clone()),
    ] {
        let mut invalid = second.clone();
        invalid[field] = value;
        fs::write(slot.join("routes.json"), invalid.to_string()).unwrap();
        assert!(local.standby().is_err(), "{field}");
    }
    fs::write(slot.join("routes.json"), second.to_string()).unwrap();
    fs::copy(f.agent().join("standby.der"), slot.join("standby.der")).unwrap();
    assert!(local.standby().is_err());
    cfg["alternates"] = serde_json::json!(["../agent"]);
    fs::write(&main, cfg.to_string()).unwrap();
    assert!(local.standby().is_err());
}

#[tokio::test]
async fn missed_receipt_with_standby_reconnects_on_a_fresh_generation_and_honors_revocation() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let standby = standby_listener(&f).await;
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let cfg = local.standby().unwrap();
        let (control, endpoint) = channel(&local, Role::Control).await;
        let mut notices = Vec::new();
        let server = async {
            let (mut old, key) = registered(&f, &control).await;
            assert_eq!(
                read_route(&mut old, route::Direction::AgentUp).await.body,
                route::Body::Allocate(key)
            );
            let heartbeat = receive(&mut old, Direction::ControlRequest).await;
            assert!(matches!(heartbeat.body, Body::Heartbeat(h) if h.control == key));
            // Neither acknowledge nor disconnect. Only the heartbeat bound
            // expires before the unanswered allocation.
            let (mut peer, next) = registered(&f, &control).await;
            assert_eq!(key.binding, next.binding);
            assert_eq!(key.boot_id, next.boot_id);
            assert_ne!(key.control_id, next.control_id);
            assert_eq!(
                read_route(&mut peer, route::Direction::AgentUp).await.body,
                route::Body::Allocate(next)
            );
            send(&mut peer, Body::Revoked(next), None).await;
            let _ = peer.next().await;
        };
        let outcome = tokio::select! {
            _=async {server.await;std::future::pending::<()>().await}=>unreachable!(),
            result=monitor(&local,&endpoint,false,Some(&cfg),|n| notices.push(n))=>result,
            _=standby.accept()=>panic!("unapproved standby dial"),
        };
        assert_eq!(outcome, Err(Error::Revoked));
        assert_eq!(
            notices,
            [Notice::Registered, Notice::Retrying, Notice::Registered]
        );
        assert!(f.agent().join("retired").exists());
    })
    .await
    .unwrap()
}
