//! Use real Core envelopes on a synthetic monotonic and wall-clock timeline.
use dn7_agent::protocol::{AwaitingOwner, Enrollment, Error};
use dn7_protocol::agent::v1::{self as wire, Body, Direction::*, Message};
use dn7_types::UtcTimestamp;
use std::time::{Duration, Instant};
use uuid::Uuid;

const SEC: Duration = Duration::from_secs(1);
fn wall(offset: i64) -> UtcTimestamp {
    UtcTimestamp::from_unix_millis(1_800_000_000_000 + offset).unwrap()
}
fn example() -> wire::Pending {
    let raw = include_bytes!(concat!(
        "../",
        env!("DN7_VERIFIED_CORE"),
        "/contracts/agent/v1/fixtures/valid/enrollment-reply.pending.json"
    ));
    let Body::PairingPending(details) = wire::decode(EnrollmentReply, raw).unwrap().body else {
        panic!()
    };
    details
}
fn start(t: Instant) -> (Enrollment, Message) {
    let (enrollment, bytes) = Enrollment::start("测试主机".into(), t).unwrap();
    (enrollment, wire::decode(EnrollmentRequest, &bytes).unwrap())
}
fn pending(t: Instant, expires: i64) -> AwaitingOwner {
    let (attempt, request) = start(t);
    let mut details = example();
    details.expires_at = wall(expires);
    let reply = Message {
        request_id: request.request_id,
        body: Body::PairingPending(details),
    };
    let bytes = wire::encode(EnrollmentReply, &reply).unwrap();
    attempt.pending(&bytes, t, wall(0)).unwrap()
}
fn binding() -> wire::Bound {
    let raw = include_bytes!(concat!(
        "../",
        env!("DN7_VERIFIED_CORE"),
        "/contracts/agent/v1/fixtures/valid/enrollment-reply.bound.json"
    ));
    let Body::PairingBound(bound) = wire::decode(EnrollmentReply, raw).unwrap().body else {
        panic!()
    };
    bound
}
fn bound(value: wire::Bound) -> Vec<u8> {
    wire::encode(
        EnrollmentReply,
        &Message {
            request_id: None,
            body: Body::PairingBound(value),
        },
    )
    .unwrap()
}

#[test]
fn server_confirmation_is_bound_to_the_exact_displayed_pairing() {
    let t = Instant::now();
    let waiting = pending(t, 120_000);
    assert_eq!(waiting.details().code.expose(), "03549176");
    assert!(!format!("{:?}", waiting.details()).contains("03549176"));
    let actual = waiting
        .bound(&bound(binding()), t + SEC, wall(1000))
        .unwrap();
    assert_eq!(wire::Binding::try_from(actual).unwrap(), binding().binding);
    let mut other = binding();
    other.pairing_id = Uuid::new_v4().to_string().parse().unwrap();
    assert_eq!(
        pending(t, 120_000).bound(&bound(other), t, wall(0)),
        Err(Error::Mismatch)
    );
}

#[test]
fn either_clock_expires_the_attempt_and_wall_rollback_cannot_extend_it() {
    let t = Instant::now();
    let bytes = bound(binding());
    let waiting = pending(t, 5_000);
    assert_eq!(waiting.deadline(), t + 5 * SEC);
    assert_eq!(
        waiting.bound(&bytes, t + 5 * SEC, wall(-5_000)),
        Err(Error::Expired)
    );
    assert_eq!(
        pending(t, 5_000).bound(&bytes, t + SEC, wall(5_000)),
        Err(Error::Expired)
    );
    let capped = pending(t, 3_600_000);
    assert_eq!(capped.deadline(), t + 300 * SEC);
    assert_eq!(
        capped.bound(&bytes, t + 300 * SEC, wall(0)),
        Err(Error::Expired)
    );
}

#[test]
fn malformed_names_late_responses_and_unrelated_requests_never_reach_confirmation() {
    let t = Instant::now();
    for name in ["", "a\nb", "bad\u{202e}name"] {
        assert!(Enrollment::start(name.into(), t).is_err());
    }
    let (attempt, request) = start(t);
    let (other, _) = start(t);
    let msg = Message {
        request_id: request.request_id,
        body: Body::PairingPending(example()),
    };
    let bytes = wire::encode(EnrollmentReply, &msg).unwrap();
    assert!(matches!(
        other.pending(&bytes, t, wall(0)),
        Err(Error::Mismatch)
    ));
    assert!(matches!(
        attempt.pending(&bytes, t + 5 * SEC, wall(0)),
        Err(Error::Expired)
    ));
    let (attempt, request) = start(t);
    let msg = Message {
        request_id: request.request_id,
        body: Body::PairingPending(example()),
    };
    let bytes = wire::encode(EnrollmentReply, &msg).unwrap();
    assert!(matches!(
        attempt.pending(&bytes, t, example().expires_at),
        Err(Error::Expired)
    ));
}
