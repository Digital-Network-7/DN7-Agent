//! No outside network, real ephemeral certificates and real TLS plus WebSocket traffic.
use super::{
    config::Local,
    driver::{enroll, monitor},
    transport::{Endpoint, Role},
    *,
};
use dn7_protocol::agent::v1::{self as wire, Body, Direction, Message};
use dn7_types::UtcTimestamp;
use futures_util::{SinkExt, StreamExt};
use std::{
    fs,
    num::NonZeroU32,
    os::unix::fs::{PermissionsExt, symlink},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::time::timeout;
use tokio_tungstenite::tungstenite::Message as Frame;
use uuid::Uuid;

#[path = "foreground.rs"]
mod foreground;
mod interruption;
mod lab;
mod routes;
use lab::*;

fn binding() -> wire::Binding {
    wire::Binding {
        device_id: Uuid::new_v4().try_into().unwrap(),
        agent_id: Uuid::new_v4().to_string().parse().unwrap(),
    }
}
fn timestamp(seconds: u64) -> UtcTimestamp {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).unwrap() + Duration::from_secs(seconds);
    UtcTimestamp::from_unix_millis(d.as_millis() as i64).unwrap()
}
fn approve(start: &wire::Start, details: &wire::Pending) -> wire::Binding {
    let login = wire::BrowserContext {
        account: Uuid::new_v4().try_into().unwrap(),
        login: Uuid::new_v4().try_into().unwrap(),
    };
    let lookup = wire::Preview {
        code: details.code.clone(),
        replace: None,
    };
    let preview = wire::Previewed {
        pairing_id: details.pairing_id,
        preview_id: Uuid::new_v4().to_string().parse().unwrap(),
        device_name: start.device_name.clone(),
        expires_at: timestamp(20),
        replace: None,
    };
    let mut confirm = wire::Confirm {
        pairing_id: preview.pairing_id,
        preview_id: preview.preview_id,
        confirm: false,
    };
    let mut approval =
        wire::Approval::issue(login, start, details, &lookup, preview, timestamp(0)).unwrap();
    assert!(
        approval
            .consume(login, &confirm, None, timestamp(0))
            .is_err()
    );
    confirm.confirm = true;
    approval
        .consume(login, &confirm, None, timestamp(0))
        .unwrap();
    assert!(
        approval
            .consume(login, &confirm, None, timestamp(0))
            .is_err()
    );
    binding()
}

async fn approved(f: &Fixture) -> wire::Binding {
    assert!(matches!(
        Local::open(&f.agent(), Role::Control),
        Err(Error::State)
    ));
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    let (listener, endpoint) = channel(&local, Role::Enrollment).await;
    let peer = async {
        let mut socket = f.accept(&listener, Role::Enrollment).await;
        let msg = receive(&mut socket, Direction::EnrollmentRequest).await;
        let Body::PairingStart(start) = &msg.body else {
            panic!()
        };
        let pending = wire::Pending {
            pairing_id: Uuid::new_v4().to_string().parse().unwrap(),
            code: "00124791".parse().unwrap(),
            expires_at: timestamp(60),
        };
        send(
            &mut socket,
            Body::PairingPending(pending.clone()),
            Some(&msg),
        )
        .await;
        let binding = approve(start, &pending);
        send(
            &mut socket,
            Body::PairingBound(wire::Bound {
                pairing_id: pending.pairing_id,
                binding,
            }),
            None,
        )
        .await;
        let _ = socket.next().await;
        (binding, pending.pairing_id)
    };
    let mut compared = None;
    let client = enroll(
        &local,
        &endpoint,
        "Linux 设备".to_owned(),
        |name, details| {
            assert_eq!(name, "Linux 设备");
            assert_eq!(details.code.expose(), "00124791");
            compared = Some(details.pairing_id);
            Ok(())
        },
    );
    let ((binding, id), result) = tokio::join!(peer, client);
    result.unwrap();
    assert_eq!(compared, Some(id));
    assert_eq!(local.binding().unwrap(), binding.try_into().unwrap());
    let stored = fs::read_to_string(f.agent().join("binding.json")).unwrap();
    assert!(!stored.contains("00124791"));
    assert!(!stored.contains(&id.to_string()));
    binding
}

#[tokio::test]
async fn owner_approval_authentication_reporting_and_live_revocation() {
    timeout(Duration::from_secs(12), async {
        let f = Fixture::new();
        let binding = approved(&f).await;
        assert!(matches!(
            Local::open(&f.agent(), Role::Enrollment),
            Err(Error::State)
        ));
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let (listener, endpoint) = channel(&local, Role::Control).await;
        let metrics = cfg!(target_os = "linux");
        let peer = async {
            let mut first = f.accept(&listener, Role::Control).await;
            let msg = receive(&mut first, Direction::ControlRequest).await;
            let Body::Register(initial) = &msg.body else {
                panic!()
            };
            send(
                &mut first,
                Body::ControlError(wire::Failure {
                    code: wire::FailureCode::Busy,
                    retry_after_ms: NonZeroU32::new(50),
                }),
                Some(&msg),
            )
            .await;
            let mut socket = f.accept(&listener, Role::Control).await;
            let request = receive(&mut socket, Direction::ControlRequest).await;
            let Body::Register(register) = &request.body else {
                panic!()
            };
            assert_ne!(msg.request_id, request.request_id);
            assert_eq!(register.boot_id, initial.boot_id);
            assert_eq!(register.binding, binding);
            assert_eq!(register.supports_metrics, metrics);
            let control = wire::Control {
                binding,
                boot_id: register.boot_id,
                control_id: Uuid::new_v4().to_string().parse().unwrap(),
            };
            let response = wire::Registered {
                control,
                heartbeat_ms: NonZeroU32::new(1000).unwrap(),
            };
            let mut presence =
                wire::Presence::start(binding, register, response, Duration::ZERO).unwrap();
            send(&mut socket, Body::Registered(response), Some(&request)).await;
            let report = receive(&mut socket, Direction::ControlRequest).await;
            let Body::Heartbeat(value) = &report.body else {
                panic!()
            };
            assert_eq!(value.metrics.is_some(), metrics);
            let ack = presence.accept(value, Duration::from_secs(1)).unwrap();
            send(&mut socket, Body::Received(ack), Some(&report)).await;
            presence.stop();
            send(&mut socket, Body::Revoked(control), None).await;
            let _ = socket.next().await;
        };
        let mut notices = Vec::new();
        let client = monitor(&local, &endpoint, metrics, None, |notice| {
            notices.push(notice)
        });
        let ((), result) = tokio::join!(peer, client);
        assert_eq!(result, Err(Error::Revoked));
        assert_eq!(
            notices,
            [Notice::Retrying, Notice::Registered, Notice::Received]
        );
        drop(local);
        assert!(matches!(
            Local::open(&f.agent(), Role::Control),
            Err(Error::Revoked)
        ));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_pending_heartbeat_only_retires_on_matching_control_revocation() {
    let f = Fixture::new();
    let binding = approved(&f).await;
    for expected in [Error::Refused, Error::Protocol, Error::Revoked] {
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        assert_eq!(local.binding().unwrap(), binding.try_into().unwrap());
        let (listener, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            if expected == Error::Refused {
                // A disconnect must leave the binding available for retry.
                let (first, _) = routes::registered(&f, &listener).await;
                drop(first);
            }
            let (mut socket, mut control) = routes::registered(&f, &listener).await;
            let request = receive(&mut socket, Direction::ControlRequest).await;
            assert!(matches!(request.body, Body::Heartbeat(_)));
            if expected == Error::Refused {
                let denied = wire::Failure {
                    code: wire::FailureCode::Denied,
                    retry_after_ms: None,
                };
                send(&mut socket, Body::ControlError(denied), Some(&request)).await;
            } else {
                if expected == Error::Protocol {
                    control.control_id = Uuid::new_v4().to_string().parse().unwrap();
                }
                send(&mut socket, Body::Revoked(control), None).await;
            }
            let _ = socket.next().await;
        };
        let client = monitor(&local, &endpoint, false, None, |_| {});
        let ((), result) = timeout(Duration::from_secs(10), async {
            tokio::join!(server, client)
        })
        .await
        .unwrap();
        assert_eq!(result, Err(expected));
        drop(local);
        assert_eq!(
            f.agent().join("retired").exists(),
            expected == Error::Revoked
        );
    }
    assert!(matches!(
        Local::open(&f.agent(), Role::Control),
        Err(Error::Revoked)
    ));
}

#[test]
fn separate_roles_atomic_metadata_and_private_directories() {
    let f = Fixture::new();
    assert!(issuer::provision(f.root(), false, issuer::Profile::Agent).is_err());
    assert!(Local::open(&f.server(), Role::Enrollment).is_err());
    assert!(!f.server().join("control.key").exists());
    assert!(!f.server().join("enrollment.key").exists());
    assert!(!f.agent().join("server.key").exists());
    assert_ne!(f.peer_cert(Role::Control), f.peer_cert(Role::Enrollment));
    assert_ne!(
        f.peer_cert(Role::Control),
        fs::read(f.root().join("agent2/control.der")).unwrap()
    );
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    assert!(matches!(
        Local::open(&f.agent(), Role::Enrollment),
        Err(Error::InUse)
    ));
    let first = binding().try_into().unwrap();
    local.store(first).unwrap();
    assert_eq!(
        local.store(binding().try_into().unwrap()),
        Err(Error::Storage)
    );
    assert_eq!(local.binding(), Ok(first));
    drop(local);
    let link = f.root().join("alias");
    symlink(f.agent(), &link).unwrap();
    assert!(matches!(
        Local::open(&link, Role::Control),
        Err(Error::Configuration)
    ));
    fs::set_permissions(f.agent(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(matches!(
        Local::open(&f.agent(), Role::Control),
        Err(Error::Configuration)
    ));
}

#[test]
fn refuse_wrong_private_key_and_linked_or_public_files() {
    let f = Fixture::new();
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    let secret = f.agent().join("enrollment.key");
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(matches!(
        local.identity(Role::Enrollment),
        Err(Error::Configuration)
    ));
    fs::set_permissions(&secret, fs::Permissions::from_mode(0o600)).unwrap();
    let moved = f.agent().join("detached");
    fs::rename(&secret, &moved).unwrap();
    symlink(&moved, &secret).unwrap();
    assert!(matches!(
        local.identity(Role::Enrollment),
        Err(Error::Configuration)
    ));
    fs::remove_file(&secret).unwrap();
    fs::copy(f.agent().join("control.key"), &secret).unwrap();
    assert!(matches!(
        local.identity(Role::Enrollment),
        Err(Error::Configuration)
    ));
}

#[tokio::test]
async fn unrelated_server_authority_cannot_open_enrollment() {
    let f = Fixture::new();
    let foreign = Fixture::new();
    let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
    let (listener, endpoint) = channel(&local, Role::Enrollment).await;
    let peer = async {
        let tcp = listener.accept().await.unwrap().0;
        assert!(foreign.tls().accept(tcp).await.is_err());
    };
    let ((), result) = tokio::join!(peer, endpoint.connect());
    assert!(matches!(result, Err(Error::Tls)));
}

#[tokio::test]
async fn malformed_or_oversized_enrollment_never_reaches_operator_or_disk() {
    for frame in [
        Frame::binary(vec![1, 2, 3]),
        Frame::text("a".repeat(wire::MAX_BYTES + 1)),
        Frame::text("{}"),
    ] {
        let f = Fixture::new();
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        let (listener, endpoint) = channel(&local, Role::Enrollment).await;
        let peer = async {
            let mut socket = f.accept(&listener, Role::Enrollment).await;
            let _ = receive(&mut socket, Direction::EnrollmentRequest).await;
            socket.send(frame).await.unwrap();
        };
        let client = enroll(&local, &endpoint, "device".into(), |_, _| {
            panic!("invalid preview")
        });
        let ((), result) = tokio::join!(peer, client);
        assert_eq!(result, Err(Error::Protocol));
        assert!(!f.agent().join("binding.json").exists());
    }
}

#[test]
fn expired_or_unbounded_lab_material_is_refused_before_a_connection() {
    let f = Fixture::new();
    let path = f.agent().join("local.json");
    let mut state: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    for (invalid, expected) in [(0, Error::Credentials), (u64::MAX, Error::Configuration)] {
        state["expires_unix_s"] = serde_json::json!(invalid);
        fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
        assert_eq!(
            Local::open(&f.agent(), Role::Enrollment).err(),
            Some(expected)
        );
    }
}
