use super::*;
use ed25519_dalek::{Signer, SigningKey};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[cfg(unix)]
mod storage;

// Synthetic test-only signatures. The fixture is never marked executable.
fn signer() -> SigningKey {
    SigningKey::from_bytes(&[17; 32])
}

fn trust() -> Trust {
    Trust::new(Channel::Stable, signer().verifying_key().to_bytes()).unwrap()
}

fn reference() -> Reference {
    let wall = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    Reference::new(
        UtcTimestamp::from_unix_millis(wall.as_millis() as i64).unwrap(),
        Instant::now(),
    )
}

fn fixture() -> Vec<u8> {
    let mut data = vec![0; 256];
    data[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    data[16] = 2;
    data[18] = if cfg!(target_arch = "aarch64") {
        183
    } else {
        62
    };
    data[20] = 1;
    data[24] = 240;
    data[32] = 64;
    data[52] = 64;
    data[54] = 56;
    data[56] = 2;
    data[64] = 1;
    data[68] = 5;
    data[97] = 1;
    data[105] = 1;
    data
}

fn instant(ms: i64) -> UtcTimestamp {
    UtcTimestamp::from_unix_millis(ms).unwrap()
}

fn manifest(build: u64, image: &[u8]) -> Value {
    let now = reference().utc.unix_millis();
    json!({
        "format": 1, "product": "dn7-agent", "channel": "stable",
        "target": format!("{}-unknown-linux-musl",std::env::consts::ARCH),
        "version": "0.1.0", "build": build,
        "agent_protocol": 1, "route_protocol": 1, "placement_protocol": 1,
        "storage_format": 1, "issued_at": instant(now-60_000), "expires_at": instant(now+60_000),
        "bytes": image.len(), "sha256": Sha256::digest(image).iter().map(|b|format!("{b:02x}")).collect::<String>(),
    })
}

fn signed(raw: &[u8], image: &[u8]) -> Vec<u8> {
    let mut metadata = b"DN7-Agent manifest V1\0".to_vec();
    metadata.extend_from_slice(raw);
    let mut payload = b"DN7-Agent image V1\0".to_vec();
    payload.extend_from_slice(&Sha256::digest(raw));
    payload.extend_from_slice(&(image.len() as u64).to_be_bytes());
    payload.extend_from_slice(&Sha256::digest(image));
    let mut blob = (raw.len() as u32).to_be_bytes().to_vec();
    blob.extend_from_slice(raw);
    blob.extend_from_slice(&signer().sign(&metadata).to_bytes());
    blob.extend_from_slice(&signer().sign(&payload).to_bytes());
    blob.extend_from_slice(image);
    blob
}

fn bundle(build: u64) -> Vec<u8> {
    let image = fixture();
    signed(manifest(build, &image).to_string().as_bytes(), &image)
}

#[test]
fn distinct_signatures_bind_the_exact_manifest_and_binary_to_the_pinned_channel() {
    let blob = bundle(7);
    let trust = trust();
    let clock = reference();
    let release = trust.verify(&blob, clock).unwrap();
    assert_eq!(release.version(), [0, 1, 0]);
    assert_eq!(release.build(), 7);
    let other = SigningKey::from_bytes(&[31; 32]);
    for key in [
        Trust::new(Channel::Stable, other.verifying_key().to_bytes()).unwrap(),
        Trust::new(Channel::Test, signer().verifying_key().to_bytes()).unwrap(),
    ] {
        assert!(key.verify(&blob, clock).is_err());
    }
    assert!(Trust::new(Channel::Stable, [0; 32]).is_err());
    let sig = blob.len() - 256 - 128;
    for offset in [0, 4, sig, sig + 64, blob.len() - 1] {
        let mut bad = blob.clone();
        bad[offset] ^= 1;
        assert!(trust.verify(&bad, clock).is_err());
    }
    let other = bundle(8);
    let mut mixed = blob.clone();
    mixed[sig + 64..sig + 128].copy_from_slice(&other[sig + 64..sig + 128]);
    assert!(trust.verify(&mixed, clock).is_err());
    for len in [0, 3, 4, sig, sig + 127, blob.len() - 1] {
        assert!(trust.verify(&blob[..len], clock).is_err());
    }
    let mut excess = blob;
    excess.push(0);
    assert!(trust.verify(&excess, clock).is_err());
}

#[test]
fn signed_but_incompatible_metadata_is_refused() {
    let image = fixture();
    let raw = manifest(1, &image);
    for (field, value) in [
        ("format", json!(2)),
        ("product", json!("dn7-agent-local")),
        ("channel", json!("test")),
        ("target", json!("x86_64-unknown-linux-gnu")),
        ("agent_protocol", json!(2)),
        ("route_protocol", json!(0)),
        ("placement_protocol", json!(2)),
        ("storage_format", json!(2)),
        ("version", json!("01.0.0")),
        ("version", json!("0.65536.0")),
        ("version", json!("0.1.0-rc.1")),
        ("version", json!("0.1")),
        ("version", json!("0.1.0.0")),
        ("build", json!(0)),
        ("bytes", json!(257)),
        ("bytes", json!(u64::MAX)),
        ("sha256", json!("00".repeat(32))),
        ("command", json!("unexpected")),
    ] {
        let mut bad = raw.clone();
        bad[field] = value;
        assert!(
            trust()
                .verify(&signed(bad.to_string().as_bytes(), &image), reference())
                .is_err(),
            "{field}"
        );
    }
    let duplicate = format!("{{\"build\":2,{}", &raw.to_string()[1..]);
    for bytes in [duplicate.as_bytes(), &[0; 4097]] {
        assert!(trust().verify(&signed(bytes, &image), reference()).is_err());
    }
}

#[test]
fn matching_signatures_cannot_authorize_a_wrong_machine_or_dynamic_elf() {
    for (pos, value) in [
        (0, 0),
        (4, 1),
        (5, 2),
        (16, 1),
        (18, 3),
        (24, 0),
        (32, 253),
        (68, 4),
        (120, 3),
    ] {
        let mut bad = fixture();
        bad[pos] = value;
        assert!(
            trust()
                .verify(
                    &signed(manifest(1, &bad).to_string().as_bytes(), &bad),
                    reference()
                )
                .is_err(),
            "{pos}"
        );
    }
    let mut pie = fixture();
    pie[16] = 3;
    pie[120] = 2;
    pie[128] = 176;
    pie[152] = 32;
    pie[160] = 32;
    pie[176] = 7;
    let check = |image: &[u8]| {
        trust().verify(
            &signed(manifest(1, image).to_string().as_bytes(), image),
            reference(),
        )
    };
    assert!(check(&pie).is_ok());
    pie[176] = 1;
    assert!(check(&pie).is_err());
    pie[176] = 7;
    pie[192] = 8;
    assert!(check(&pie).is_err());
}

#[test]
fn version_and_build_cannot_go_back_and_a_new_build_can_keep_the_version() {
    let release = |version: &str, build| {
        let image = fixture();
        let mut raw = manifest(build, &image);
        raw["version"] = json!(version);
        trust()
            .verify(&signed(raw.to_string().as_bytes(), &image), reference())
            .unwrap()
    };
    let base = release("0.10.0", 7);
    assert!(release("0.10.0", 8).upgrade_from(base, 7).is_ok());
    for next in [
        base,
        release("0.9.0", 8),
        release("1.0.0", 7),
        release("2.0.0", 6),
    ] {
        assert!(next.upgrade_from(base, 7).is_err());
    }
    assert!(release("0.11.0", 8).upgrade_from(base, 9).is_err());
}

#[test]
fn test_channel_is_explicit_and_new_admissions_need_current_dates() {
    let image = fixture();
    let mut raw = manifest(12, &image);
    let clock = reference();
    let now = clock.utc.unix_millis();
    raw["channel"] = json!("test");
    let test = Trust::new(Channel::Test, signer().verifying_key().to_bytes()).unwrap();
    let package = |metadata: &Value| signed(metadata.to_string().as_bytes(), &image);
    let beta = test.verify(&package(&raw), clock).unwrap();
    let stable = trust().verify(&bundle(9), clock).unwrap();
    assert_eq!(beta.upgrade_from(stable, 9), Err(Error::Compatibility));
    for (issued, expires) in [
        (now + 60_000, now + 120_000),
        (now - 120_000, now - 60_000),
        (now - 1, now - 1),
        (now - 1, now - 100),
        (now - 1, now + 31 * 86_400_000),
    ] {
        raw["issued_at"] = json!(instant(issued));
        raw["expires_at"] = json!(instant(expires));
        assert_eq!(test.verify(&package(&raw), clock), Err(Error::Time));
    }
}

#[test]
fn both_clocks_must_fit_the_release_window_and_an_old_reference_never_grants_admission() {
    let value = trust().verify(&bundle(5), reference()).unwrap();
    let t = Instant::now();
    let issued = value.issued.unix_millis();
    let end = value.expires.unix_millis();
    let check = |base, elapsed: u64, wall| {
        Reference::new(instant(base), t).check(
            value,
            instant(wall),
            t + Duration::from_millis(elapsed),
        )
    };
    assert!(check(issued, 0, issued).is_ok());
    assert!(check(issued - 1, 0, issued).is_err());
    assert!(check(issued, 0, issued - 1).is_err());
    assert!(check(end - 1, 0, end - 1).is_ok());
    assert!(check(end - 1, 1, end - 1).is_err());
    assert!(check(end - 1, 0, end).is_err());
    assert!(check(issued, 0, issued + 20_000).is_err());
    assert!(check(issued - 600_000, 600_000, issued).is_err());
    assert!(
        Reference::new(instant(issued), t)
            .check(value, instant(issued), t - Duration::from_millis(1))
            .is_err()
    );
}

#[test]
fn the_whole_trial_fits_both_release_clocks_and_the_monotonic_reference_limit() {
    let release = trust().verify(&bundle(6), reference()).unwrap();
    let start = Instant::now();
    let check = |age: u64, trusted: i64, wall: i64| {
        Reference::new(instant(trusted - age as i64), start).check_for(
            release,
            instant(wall),
            start + Duration::from_millis(age),
            Duration::from_secs(30),
        )
    };
    let end = release.expires.unix_millis();
    let valid = end - 30_001;
    assert_eq!(check(270_000, valid, valid), Ok(valid));
    assert_eq!(check(270_001, valid, valid), Err(Error::Time));
    assert_eq!(check(269_000, valid + 1, valid), Err(Error::Time));
    assert_eq!(check(269_000, valid, valid + 1), Err(Error::Time));
}
