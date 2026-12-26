use super::*;
use futures_util::FutureExt;

#[test]
fn standby_receipt_during_a_read_keeps_waiting_for_the_same_heartbeat() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_time()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        // Occupy the only blocking thread so the read cannot finish before
        // a standby receipt wins the select and cancels the waiting branch.
        let (release, gate) = std::sync::mpsc::channel();
        let blocker = tokio::task::spawn_blocking(move || gate.recv());
        let mut observer = Some(Observer {
            observation: Observation::Idle,
            previous: None,
            task: None,
        });
        assert!(observe(&mut observer).now_or_never().is_none());
        let state = observer.as_ref().unwrap();
        let reading = state.task.as_ref().unwrap().id();
        let Observation::Reading(deadline) = state.observation else {
            panic!()
        };
        for _ in 0..3 {
            assert!(
                observe(&mut observer).now_or_never().is_none(),
                "a routine event must not turn an in-flight sample into a missing report"
            );
            let state = observer.as_ref().unwrap();
            assert_eq!(state.task.as_ref().unwrap().id(), reading);
            assert!(matches!(state.observation, Observation::Reading(at) if at == deadline));
        }
        observer.as_ref().unwrap().task.as_ref().unwrap().abort();
        release.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        observe(&mut observer).await;
    })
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
        state.task = Some(tokio::spawn(async move {
            (n > 1).then(|| sample(now + Duration::from_secs(n * 30)))
        }));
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
    let mut observer = Some(Observer {
        observation: Observation::Reading(now + Duration::from_millis(500)),
        previous: Some(sample(now)),
        task: Some(tokio::spawn(async move {
            Some(sample(now + Duration::from_secs(30)))
        })),
    });
    assert!(observe(&mut observer).now_or_never().is_none());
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
async fn deadline_never_queues_a_second_read_or_reports_a_late_result() {
    let now = Instant::now();
    let stalled = tokio::spawn(std::future::pending());
    let id = stalled.id();
    let mut observer = Some(Observer {
        observation: Observation::Reading(now),
        previous: Some(sample(now)),
        task: Some(stalled),
    });
    for _ in 0..2 {
        observe(&mut observer).await;
        let state = observer.as_mut().unwrap();
        assert!(state.take().is_none());
        assert_eq!(state.task.as_ref().unwrap().id(), id);
    }
    let state = observer.as_mut().unwrap();
    state.task.take().unwrap().abort();
    let late = now + Duration::from_secs(2);
    let completed = tokio::spawn(async move { Some(sample(late)) });
    while !completed.is_finished() {
        tokio::task::yield_now().await;
    }
    state.task = Some(completed);
    state.observation = Observation::Reading(now);
    observe(&mut observer).await;
    let state = observer.as_mut().unwrap();
    assert!(state.take().is_none());
    let next = sample(late + Duration::from_secs(30));
    let report = next.since(state.previous.as_ref().unwrap()).unwrap();
    assert_eq!(report.elapsed_ms.get(), 30_000);
}
