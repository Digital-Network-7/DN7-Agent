use super::*;
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use std::{
    os::unix::fs::DirBuilderExt,
    path::{Path, PathBuf},
};

fn alternate(f: &Fixture) -> PathBuf {
    let other = Fixture::new_with_routes(true);
    let names = [
        "routes.json",
        "peer.der",
        "peer.key",
        "standby-ca.der",
        "standby.der",
    ];
    let read = |dir: &Path| {
        serde_json::from_slice::<serde_json::Value>(&fs::read(dir.join(names[0])).unwrap()).unwrap()
    };
    let mut primary = read(&f.agent());
    let mut alt = read(&other.agent());
    let id = alt["relay_id"].as_str().unwrap().to_string();
    let slot = f.agent().join(&id);
    fs::DirBuilder::new().mode(0o700).create(&slot).unwrap();
    for name in names {
        fs::copy(other.agent().join(name), slot.join(name)).unwrap();
    }
    primary["placement"] = true.into();
    primary["alternates"] = serde_json::json!([id]);
    alt["standby"] = "127.0.0.1:17519".into();
    fs::write(f.agent().join(names[0]), primary.to_string()).unwrap();
    fs::write(slot.join(names[0]), alt.to_string()).unwrap();
    slot
}

fn issue(dir: &Path, expired: &str) {
    let profile: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("routes.json")).unwrap()).unwrap();
    let id = profile["peer_id"].as_str().unwrap();
    let now = SystemTime::now();
    let params = |role: &str, label: &str| {
        let mut p = CertificateParams::new(if role == "standby" {
            vec!["127.0.0.1".to_string()]
        } else {
            Vec::new()
        })
        .unwrap();
        p.not_before = (now - Duration::from_secs(3600)).into();
        p.not_after = if role == expired {
            now - Duration::from_secs(300)
        } else {
            now + Duration::from_secs(1800)
        }
        .into();
        p.distinguished_name.push(DnType::CommonName, label);
        p
    };
    let mut ca = params("root", "temporary standby CA");
    ca.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    ca.key_usages.push(KeyUsagePurpose::KeyCertSign);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    fs::write(dir.join("standby-ca.der"), issuer.der()).unwrap();
    for (role, label, purpose) in [
        (
            "peer",
            format!("{id}.peer"),
            ExtendedKeyUsagePurpose::ClientAuth,
        ),
        (
            "standby",
            "standby".to_owned(),
            ExtendedKeyUsagePurpose::ServerAuth,
        ),
    ] {
        let mut p = params(role, &label);
        p.key_usages.push(KeyUsagePurpose::DigitalSignature);
        p.extended_key_usages.push(purpose);
        let key = KeyPair::generate().unwrap();
        let cert = p.signed_by(&key, &issuer).unwrap();
        fs::write(dir.join(format!("{role}.der")), cert.der()).unwrap();
        if role == "peer" {
            fs::write(dir.join("peer.key"), key.serialize_der()).unwrap();
        }
    }
}

#[tokio::test]
async fn one_expired_standby_role_neither_blocks_other_profiles_nor_enters_dial_selection() {
    let f = Fixture::new_with_routes(true);
    approved(&f).await;
    let slot = alternate(&f);
    let local = Local::open(&f.agent(), Role::Control).unwrap();
    let original = local.standby().unwrap().profiles();
    assert_eq!(original.len(), 2);
    for retired in ["root", "peer", "standby"] {
        issue(&slot, retired);
        let plan = local.standby().unwrap();
        assert_eq!(plan.profiles(), original[..1]);
        assert!(plan.lookup(original[1]).is_none());
        assert!(plan.lookup(original[0]).is_some());
        issue(&slot, "");
        issue(&f.agent(), retired);
        let plan = local.standby().unwrap();
        assert_eq!(plan.profiles(), original[1..]);
        assert!(plan.lookup(original[0]).is_none());
        assert!(plan.lookup(original[1]).is_some());
        issue(&f.agent(), "");
    }
    assert_eq!(local.standby().unwrap().profiles(), original);
}

#[tokio::test]
async fn no_live_scheduled_profiles_still_registers_receives_heartbeats_and_honors_revocation() {
    timeout(LIMIT, async {
        let f = Fixture::new_with_routes(true);
        approved(&f).await;
        let slot = alternate(&f);
        issue(&f.agent(), "root");
        issue(&slot, "peer");
        let local = Local::open(&f.agent(), Role::Control).unwrap();
        let plan = local.standby().unwrap();
        assert!(plan.profiles().is_empty());
        let (listener, endpoint) = channel(&local, Role::Control).await;
        let server = async {
            let (mut peer, key) = registered(&f, &listener).await;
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
            monitor(&local, &endpoint, false, Some(&plan), |n| events.push(n))
        );
        assert_eq!(result, Err(Error::Revoked));
        assert!(events.contains(&Notice::Registered));
        assert!(events.contains(&Notice::Received));
        assert_eq!(
            events
                .iter()
                .filter(|&&n| n == Notice::StandbyCredentialsUnavailable)
                .count(),
            1
        );
        assert!(events.contains(&Notice::StandbyUnavailable));
        assert!(!events.contains(&Notice::StandbyReady));
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn an_inactive_window_cannot_hide_a_wrong_key_reused_role_or_non_loopback_address() {
    let f = Fixture::new_with_routes(true);
    approved(&f).await;
    let slot = alternate(&f);
    let local = Local::open(&f.agent(), Role::Control).unwrap();
    issue(&slot, "root");
    let key = slot.join("peer.key");
    let saved = fs::read(&key).unwrap();
    fs::copy(f.agent().join("peer.key"), &key).unwrap();
    assert!(matches!(local.standby(), Err(Error::Configuration)));
    fs::write(&key, saved).unwrap();
    fs::copy(f.agent().join("standby.der"), slot.join("standby.der")).unwrap();
    assert!(matches!(local.standby(), Err(Error::Configuration)));
    issue(&slot, "standby");
    let path = slot.join("routes.json");
    let mut data: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    data["standby"] = "192.0.2.1:17447".into();
    fs::write(path, data.to_string()).unwrap();
    assert!(matches!(local.standby(), Err(Error::Configuration)));
}

#[tokio::test]
async fn explicit_single_route_and_server_credentials_still_fail_closed() {
    let f = Fixture::new_with_routes(true);
    approved(&f).await;
    let local = Local::open(&f.agent(), Role::Control).unwrap();
    issue(&f.agent(), "peer");
    assert!(matches!(local.standby(), Err(Error::Credentials)));
    let control = f.agent().join("control.der");
    fs::copy(f.agent().join("peer.der"), control).unwrap();
    assert!(matches!(
        local.identity(Role::Control),
        Err(Error::Configuration)
    ));
}
