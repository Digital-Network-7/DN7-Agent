use super::*;
use futures_util::FutureExt;

#[test]
fn stalled_collector_does_not_keep_the_cancelled_runtime_or_process_alive() {
    use rustix::process::{Signal, getpid, kill_process};
    use tokio::signal::unix::{SignalKind, signal};

    const CHILD: &str = "DN7_TEST_STALLED_COLLECTOR";
    if std::env::var_os(CHILD).is_none() {
        const TEST: &str =
            "driver::tests::stalled_collector_does_not_keep_the_cancelled_runtime_or_process_alive";
        let started = Instant::now();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        assert!(result.status.success(), "{result:?}");
        assert!(String::from_utf8_lossy(&result.stderr).contains("termination received"));
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "runtime waited for a stalled sample"
        );
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let (started, ready) = std::sync::mpsc::channel();
    runtime.block_on(async {
        let mut stop = signal(SignalKind::terminate()).unwrap();
        let observer = Observer::start_with(move || {
            started.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(6));
            None
        });
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        drop(observer);
        // New connections and repeated heartbeat attempts share the permit.
        for _ in 0..32 {
            let mut next = Some(Observer::start());
            assert!(next.as_ref().unwrap().task.is_none());
            observe(&mut next).await;
            let state = next.as_mut().unwrap();
            assert!(state.take().is_none());
            assert!(state.task.is_none());
        }
        // The isolated test process signals only itself.
        kill_process(getpid(), Signal::TERM).unwrap();
        tokio::time::timeout(Duration::from_secs(1), stop.recv())
            .await
            .unwrap()
            .unwrap();
        eprintln!("termination received");
    });
    drop(runtime);
}

#[tokio::test]
async fn disconnected_collector_holds_the_permit_until_the_host_read_returns() {
    static SLOT: Semaphore = Semaphore::const_new(1);
    let (started, ready) = std::sync::mpsc::channel();
    let (release, gate) = std::sync::mpsc::channel();
    let first = sample_once(&SLOT, Instant::now() + READ_BUDGET, move || {
        started.send(()).unwrap();
        let _ = gate.recv_timeout(Duration::from_secs(3));
        Some(sample(Instant::now()))
    })
    .unwrap();
    ready.recv_timeout(Duration::from_secs(1)).unwrap();
    drop(first);
    for _ in 0..32 {
        assert!(sample_once(&SLOT, Instant::now() + READ_BUDGET, || None).is_none());
    }
    release.send(()).unwrap();
    let permit = tokio::time::timeout(Duration::from_secs(2), SLOT.acquire())
        .await
        .unwrap()
        .unwrap();
    drop(permit);
    let next = sample_once(&SLOT, Instant::now() + READ_BUDGET, || {
        Some(sample(Instant::now()))
    })
    .unwrap();
    assert!(next.await.unwrap().is_some());
}

#[tokio::test]
async fn the_initial_baseline_has_its_own_deadline_even_before_a_heartbeat() {
    static SLOT: Semaphore = Semaphore::const_new(1);
    let first = sample_once(&SLOT, Instant::now() + READ_BUDGET, || {
        std::thread::sleep(READ_BUDGET);
        Some(sample(Instant::now()))
    })
    .unwrap();
    assert!(first.await.unwrap().is_none());
}

#[tokio::test]
async fn a_read_finishing_after_its_deadline_cannot_become_a_new_baseline() {
    let now = Instant::now();
    let late = now + Duration::from_secs(2);
    let (finish, task) = oneshot::channel();
    assert!(finish.send(Some(sample(late))).is_ok());
    let mut observer = Some(Observer {
        observation: Observation::Reading(now),
        previous: Some(sample(now)),
        task: Some(task),
    });
    observe(&mut observer).await;
    let state = observer.as_mut().unwrap();
    assert!(state.take().is_none());
    assert!(state.previous.is_none(), "late sample survived as baseline");
}

#[tokio::test]
async fn standby_receipt_during_a_read_keeps_waiting_for_the_same_heartbeat() {
    let (finish, task) = oneshot::channel();
    let deadline = Instant::now() + READ_BUDGET;
    let mut observer = Some(Observer {
        observation: Observation::Reading(deadline),
        previous: None,
        task: Some(task),
    });
    for _ in 0..3 {
        assert!(
            observe(&mut observer).now_or_never().is_none(),
            "a routine event must not turn an in-flight sample into a missing report"
        );
        let state = observer.as_ref().unwrap();
        assert!(!finish.is_closed());
        assert!(matches!(state.observation, Observation::Reading(at) if at == deadline));
    }
    assert!(finish.send(Some(sample(Instant::now()))).is_ok());
    observe(&mut observer).await;
    assert!(observer.unwrap().previous.is_some());
}

fn sample(at: Instant) -> Sample {
    use dn7_agent::metrics::Filesystem;
    Sample::from_proc(
        at,
        b"cpu 1 2 3 4 0 0 0 0",
        b"MemTotal: 128 kB\nMemAvailable: 64 kB",
        b"Inter-| Receive | Transmit\nface |bytes a b c d e f g|bytes a b c d e f g\n\
        eth0: 12 0 0 0 0 0 0 0 13 0 0 0 0 0 0 0",
        Filesystem::from_blocks(4096, 1000, 300, 270).unwrap(),
    )
    .unwrap()
}

#[tokio::test]
async fn a_missing_sample_never_bridges_a_gap_and_two_good_reads_restore_the_report() {
    let now = Instant::now();
    let mut observer = Some(Observer {
        observation: Observation::Idle,
        previous: Some(sample(now)),
        task: None,
    });
    for n in 1..=3 {
        let state = observer.as_mut().unwrap();
        state.observation = Observation::Reading(Instant::now() + Duration::from_millis(500));
        let (finish, task) = oneshot::channel();
        state.task = Some(task);
        assert!(
            finish
                .send((n > 1).then(|| sample(now + Duration::from_secs(n * 30))))
                .is_ok()
        );
        observe(&mut observer).await;
        let state = observer.as_mut().unwrap();
        assert_eq!(state.previous.is_some(), n > 1);
        assert_eq!(
            state.take().map(|report| report.elapsed_ms.get()),
            (n == 3).then_some(30_000)
        );
    }
}

#[tokio::test]
async fn completed_read_survives_a_timer_wakeup_and_is_consumed_once() {
    let now = Instant::now();
    let (finish, task) = oneshot::channel();
    let mut observer = Some(Observer {
        observation: Observation::Reading(now + Duration::from_millis(500)),
        previous: Some(sample(now)),
        task: Some(task),
    });
    assert!(observe(&mut observer).now_or_never().is_none());
    assert!(
        finish
            .send(Some(sample(now + Duration::from_secs(30))))
            .is_ok()
    );
    observe(&mut observer).await;
    // The scheduled route check may have become due before the send.
    assert!(observe(&mut observer).now_or_never().is_some());
    let state = observer.as_mut().unwrap();
    let report = state.take().unwrap();
    assert_eq!(report.elapsed_ms.get(), 30_000);
    assert!(state.task.is_none());
    assert!(state.take().is_none());
}

#[tokio::test]
async fn deadline_discards_the_previous_baseline_and_rejects_a_late_result() {
    let now = Instant::now();
    let (finish, stalled) = oneshot::channel();
    let mut observer = Some(Observer {
        observation: Observation::Reading(now),
        previous: Some(sample(now)),
        task: Some(stalled),
    });
    observe(&mut observer).await;
    let state = observer.as_mut().unwrap();
    assert!(state.take().is_none());
    assert!(state.task.is_none());
    assert!(state.previous.is_none());
    assert!(finish.send(Some(sample(Instant::now()))).is_err());
}
