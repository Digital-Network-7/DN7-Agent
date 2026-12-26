use super::*;
use rustix::process::{Signal, getpid, kill_process};
use std::process::{Command, ExitCode};

async fn offer(peer: &mut Peer, lifetime: u64) -> (wire::Start, wire::Pending) {
    let request = receive(peer, Direction::EnrollmentRequest).await;
    let pending = wire::Pending {
        pairing_id: Uuid::new_v4().to_string().parse().unwrap(),
        code: "00124791".parse().unwrap(),
        expires_at: timestamp(lifetime),
    };
    send(peer, Body::PairingPending(pending.clone()), Some(&request)).await;
    let Body::PairingStart(start) = request.body else {
        panic!()
    };
    (start, pending)
}

#[tokio::test]
async fn interrupted_pair_fails_but_stopping_run_succeeds() {
    const CHILD: &str = "DN7_TEST_PAIR_SIGNAL";
    if std::env::var_os(CHILD).is_none() {
        let result = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tests::interruption::interrupted_pair_fails_but_stopping_run_succeeds",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("checked both signals"));
        return;
    }
    // Signal only this disposable child after mTLS reaches the operator prompt.
    for signal in [Signal::INT, Signal::TERM] {
        let f = Fixture::new();
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        let (listener, endpoint) = channel(&local, Role::Enrollment).await;
        let peer = async {
            let mut socket = f.accept(&listener, Role::Enrollment).await;
            offer(&mut socket, 60).await;
            let _ = socket.next().await;
        };
        // Keep the TLS state off the test thread's signal delivery stack.
        let pair = Box::pin(enroll(&local, &endpoint, "Fixture".into(), |_, _| {
            kill_process(getpid(), signal).unwrap();
            Ok(())
        }));
        let ((), status) = timeout(Duration::from_secs(5), async {
            tokio::join!(peer, foreground::execute(false, pair))
        })
        .await
        .unwrap();
        assert!(!f.agent().join("binding.json").exists());
        assert_eq!(status, ExitCode::FAILURE);
        let run = async {
            kill_process(getpid(), signal).unwrap();
            std::future::pending().await
        };
        assert_eq!(
            timeout(Duration::from_secs(2), foreground::execute(true, run))
                .await
                .unwrap(),
            ExitCode::SUCCESS
        );
    }
    eprintln!("checked both signals");
}

#[tokio::test]
async fn success_requires_timely_approval_and_durable_local_binding() {
    for (expired, occupied) in [(true, false), (false, true), (false, false)] {
        let f = Fixture::new();
        let local = Local::open(&f.agent(), Role::Enrollment).unwrap();
        let (listener, endpoint) = channel(&local, Role::Enrollment).await;
        let file = f.agent().join("binding.json");
        let peer = async {
            let mut socket = f.accept(&listener, Role::Enrollment).await;
            let (start, pending) = offer(&mut socket, if expired { 0 } else { 60 }).await;
            if !expired {
                let bound = wire::Bound {
                    pairing_id: pending.pairing_id,
                    binding: approve(&start, &pending),
                };
                send(&mut socket, Body::PairingBound(bound), None).await;
            }
        };
        let pair = enroll(&local, &endpoint, "Fixture".into(), |_, _| {
            assert!(!expired);
            if occupied {
                fs::write(&file, b"existing").unwrap();
            }
            Ok(())
        });
        let ((), status) = tokio::join!(peer, foreground::execute(false, pair));
        if expired {
            assert_eq!(status, ExitCode::FAILURE);
            assert!(!file.exists());
        } else if occupied {
            assert_eq!(status, ExitCode::FAILURE);
            assert_eq!(fs::read(&file).unwrap(), b"existing");
        } else {
            assert_eq!(status, ExitCode::SUCCESS);
            drop(local);
            Local::open(&f.agent(), Role::Control)
                .unwrap()
                .binding()
                .unwrap();
        }
    }
}
