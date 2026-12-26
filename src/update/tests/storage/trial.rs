use super::*;
use uuid::Uuid;

mod edges;

fn ready(boot: Uuid, build: u64, peer_online: bool) -> Health {
    Health::Ready {
        boot,
        build,
        peer_online,
    }
}

fn confirm(owner: &mut Slots, trial: Trial) {
    let boot = Uuid::new_v4();
    let report = ready(boot, trial.release().build(), false);
    assert_eq!(
        owner.observe_at(trial, report, trial.started()),
        Ok(Progress::Probing)
    );
    assert_eq!(
        owner.observe_at(trial, report, trial.started() + Duration::from_secs(5)),
        Ok(Progress::Confirmed)
    );
}

#[test]
fn expired_signed_baseline_remains_recoverable_but_cannot_be_newly_admitted() {
    let root = Temp::new();
    let image = fixture();
    let mut raw = manifest(5, &image);
    let past = reference().utc.unix_millis() - 7 * 86_400_000;
    raw["issued_at"] = json!(instant(past - 1_000));
    raw["expires_at"] = json!(instant(past + 1_000));
    let old = signed(raw.to_string().as_bytes(), &image);
    assert_eq!(trust().verify(&old, reference()), Err(Error::Time));
    let release = trust().authenticate(&old).unwrap();
    let t = Instant::now();
    Reference::new(instant(past), t)
        .check(release, instant(past), t)
        .unwrap();
    // Historical on-disk fixture from the original storage format. No live
    // clock change or delayed sleep is necessary to exercise expiration.
    let digest = serde_json::to_string(&release.digest).unwrap();
    let raw = format!(
        r#"{{"format":1,"current":{{"secondary":false,"digest":{digest}}},"previous":null,"trial":null,"highest":5,"trusted":{past}}}"#
    );
    let mut record = Sha256::digest(raw.as_bytes()).to_vec();
    record.extend_from_slice(raw.as_bytes());
    for (name, data) in [("release-state", record), ("release-a", old)] {
        let path = root.0.join(name);
        fs::write(&path, data).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let mut owner = Slots::open(&root.0, trust()).unwrap();
    assert_eq!(owner.selected().unwrap().release(), release);
    owner.confirm_idle().unwrap();
    let next = owner.stage(&bundle(6), reference()).unwrap();
    owner.activate(next, reference()).unwrap();
    drop(owner);
    let mut owner = Slots::open(&root.0, trust()).unwrap();
    assert_eq!(owner.current().unwrap(), release);
    assert_eq!(owner.last_failure(), Ok(Some((6, Failure::Interrupted))));
    owner.confirm_idle().unwrap();
    let mut newer = manifest(7, &image);
    newer["version"] = json!("0.2.0");
    let next = owner
        .stage(&signed(newer.to_string().as_bytes(), &image), reference())
        .unwrap();
    let trial = owner.activate(next, reference()).unwrap();
    confirm(&mut owner, trial);
    owner.confirm_idle().unwrap();
    assert_eq!(owner.rollback().unwrap(), release);
    assert_eq!(owner.stage(&bundle(8), reference()), Err(Error::Downgrade));
}

#[test]
fn concurrent_session_and_switch_are_mutually_exclusive() {
    let root = Temp::new();
    let mut owner = root.slots();
    owner.confirm_idle().unwrap();
    let gate = owner.admission();
    let started = std::sync::Barrier::new(2);
    let next = owner.stage(&bundle(6), reference()).unwrap();
    std::thread::scope(|scope| {
        let job = scope.spawn(|| {
            started.wait();
            gate.enter()
        });
        started.wait();
        let trial = owner.activate(next, reference());
        let session = job.join().unwrap();
        assert_ne!(trial.is_ok(), session.is_ok());
        drop(session);
        let trial = trial.unwrap_or_else(|_| owner.activate(next, reference()).unwrap());
        assert!(gate.enter().is_err());
        assert_eq!(
            owner.observe(trial, Health::Failed),
            Ok(Progress::RolledBack(Failure::Local))
        );
    });
}

#[test]
fn broken_baseline_never_keeps_a_rejected_trial_selected() {
    let root = Temp::new();
    let mut owner = root.slots();
    owner.confirm_idle().unwrap();
    let raw = bundle(6);
    let next = owner.stage(&raw, reference()).unwrap();
    let mut old_clock = reference();
    old_clock.at -= Duration::from_secs(360);
    assert_eq!(owner.activate(next, old_clock), Err(Error::Time));
    let trial = owner.activate(next, reference()).unwrap();
    fs::write(root.0.join("release-a"), b"damaged").unwrap();
    assert!(owner.observe(trial, Health::Failed).is_err());
    assert!(owner.selected().is_err());
    assert!(owner.confirm_idle().is_err());
}

#[test]
fn an_unknown_or_busy_session_set_blocks_switches_without_blocking_staging() {
    let root = Temp::new();
    let mut owner = root.slots();
    let gate = owner.admission();
    assert!(gate.enter().is_err());
    let next = owner.stage(&bundle(6), reference()).unwrap();
    assert_eq!(owner.activate(next, reference()), Err(Error::Busy));
    owner.confirm_idle().unwrap();
    let session = gate.enter().unwrap();
    let transfer = gate.enter().unwrap();
    let newer = owner.stage(&bundle(7), reference()).unwrap();
    assert_eq!(owner.activate(newer, reference()), Err(Error::Busy));
    drop(transfer);
    assert_eq!(owner.activate(newer, reference()), Err(Error::Busy));
    assert!(owner.confirm_idle().is_err());
    drop(session);
    assert_eq!(owner.activate(next, reference()), Err(Error::Stale));
    let trial = owner.activate(newer, reference()).unwrap();
    assert!(gate.enter().is_err());
    assert!(owner.confirm_idle().is_err());
    assert_eq!(owner.stage(&bundle(8), reference()), Err(Error::Busy));
    assert_eq!(owner.selected().unwrap().image(), fixture());
    assert_eq!(owner.selected().unwrap().release().build(), 7);
    assert_eq!(owner.current().unwrap().build(), 5);
    confirm(&mut owner, trial);
    assert_eq!(owner.current().unwrap().build(), 7);
    assert!(gate.enter().is_err());
    owner.confirm_idle().unwrap();
    let job = gate.enter().unwrap();
    drop(owner);
    assert!(gate.enter().is_err());
    drop(job);
    assert!(gate.enter().is_err());
}

#[test]
fn crash_timeout_wrong_process_and_regressed_clocks_revert_only_their_trial() {
    let root = Temp::new();
    let mut owner = root.slots();
    let mut old = None;
    for (index, reason) in [
        Failure::Local,
        Failure::Timeout,
        Failure::Local,
        Failure::Clock,
        Failure::Local,
        Failure::Local,
    ]
    .into_iter()
    .enumerate()
    {
        owner.confirm_idle().unwrap();
        let package = bundle(6 + index as u64);
        let next = owner.stage(&package, reference()).unwrap();
        let trial = owner.activate(next, reference()).unwrap();
        let start = trial.started();
        if let Some(stale) = old {
            assert_eq!(
                owner.observe_at(stale, Health::Failed, start),
                Err(Error::Stale)
            );
        }
        let (health, at) = match index {
            0 => (Health::Failed, start),
            1 => (Health::Starting, trial.deadline()),
            2 => (ready(Uuid::new_v4(), 5, true), start),
            3 => (Health::Starting, start - Duration::from_secs(1)),
            _ => {
                assert_eq!(
                    owner.observe_at(trial, ready(Uuid::new_v4(), next.build(), true), start),
                    Ok(Progress::Probing)
                );
                if index == 5 {
                    assert_eq!(
                        owner.observe_at(trial, Health::Starting, start + Duration::from_secs(2)),
                        Ok(Progress::Probing)
                    );
                }
                (
                    ready(Uuid::new_v4(), next.build(), true),
                    start + Duration::from_secs(5),
                )
            }
        };
        assert_eq!(
            owner.observe_at(trial, health, at),
            Ok(Progress::RolledBack(reason))
        );
        assert_eq!(owner.current().unwrap().build(), 5);
        assert_eq!(owner.selected().unwrap().release().build(), 5);
        assert_eq!(owner.stage(&package, reference()), Err(Error::Downgrade));
        let _ = old.insert(trial);
    }
}

#[test]
fn power_loss_at_each_switch_boundary_never_authorizes_an_unconfirmed_image() {
    for cut in 1..=7 {
        let root = Temp::new();
        let mut owner = root.slots();
        owner.confirm_idle().unwrap();
        let raw = bundle(6);
        let next = owner.stage(&raw, reference()).unwrap();
        owner.disk.stop.set(Some(cut));
        assert_eq!(owner.activate(next, reference()).is_ok(), cut == 7);
        drop(owner);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(restored.selected().unwrap().release().build(), 5);
        if cut >= 5 {
            assert_eq!(restored.last_failure(), Ok(Some((6, Failure::Interrupted))));
            assert_eq!(restored.stage(&raw, reference()), Err(Error::Downgrade));
        } else {
            assert!(restored.stage(&raw, reference()).is_ok());
        }
    }
}

#[test]
fn confirmation_is_atomic_and_manual_rollback_is_one_verified_step() {
    for cut in 1..=5 {
        let root = Temp::new();
        let mut owner = root.slots();
        owner.confirm_idle().unwrap();
        let next = owner.stage(&bundle(8), reference()).unwrap();
        let trial = owner.activate(next, reference()).unwrap();
        let local = ready(Uuid::new_v4(), 8, false);
        let now = trial.started();
        assert_eq!(owner.observe_at(trial, local, now), Ok(Progress::Probing));
        owner.disk.stop.set(Some(cut));
        assert_eq!(
            owner
                .observe_at(trial, local, now + Duration::from_secs(6))
                .is_ok(),
            cut == 5
        );
        if cut < 5 {
            assert_eq!(owner.last_failure(), Err(Error::Storage));
            assert!(owner.selected().is_err());
        }
        drop(owner);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        let before = restored.current().unwrap();
        assert_eq!(before.build(), if cut >= 3 { 8 } else { 5 });
        restored.confirm_idle().unwrap();
        if cut >= 3 {
            let work = restored.admission().enter().unwrap();
            assert_eq!(restored.rollback(), Err(Error::Busy));
            drop(work);
            assert_eq!(restored.rollback().unwrap().build(), 5);
            restored.confirm_idle().unwrap();
        }
        assert!(restored.rollback().is_err());
        assert_eq!(
            restored.stage(&bundle(8), reference()),
            Err(Error::Downgrade)
        );
    }
}

#[test]
fn a_failed_storage_or_health_check_does_not_bless_changed_bytes() {
    let root = Temp::new();
    let mut owner = root.slots();
    owner.confirm_idle().unwrap();
    let next = owner.stage(&bundle(6), reference()).unwrap();
    owner.disk.free.set(Some(0));
    assert_eq!(owner.activate(next, reference()), Err(Error::Space));
    owner.disk.free.set(None);
    let bad = root.0.join("release-next");
    fs::write(&bad, b"broken").unwrap();
    assert!(owner.activate(next, reference()).is_err());
    let next = owner.stage(&bundle(6), reference()).unwrap();
    let trial = owner.activate(next, reference()).unwrap();
    let health = ready(Uuid::new_v4(), 6, true);
    assert_eq!(
        owner.observe_at(trial, health, trial.started()),
        Ok(Progress::Probing)
    );
    fs::write(root.0.join("release-b"), bundle(9)).unwrap();
    assert!(owner.selected().is_err());
    assert_eq!(
        owner.observe_at(trial, health, trial.started() + Duration::from_secs(5)),
        Ok(Progress::RolledBack(Failure::Image))
    );
    assert_eq!(owner.current().unwrap().build(), 5);
    owner.confirm_idle().unwrap();
    let next = owner.stage(&bundle(7), reference()).unwrap();
    let trial = owner.activate(next, reference()).unwrap();
    confirm(&mut owner, trial);
    owner.confirm_idle().unwrap();
    fs::write(root.0.join("release-a"), bundle(4)).unwrap();
    assert!(owner.rollback().is_err());
    assert_eq!(owner.selected().unwrap().release().build(), 7);
}
