use super::*;

// A is build 5, B is 6 and C is 7. No candidate is executed.
fn prepared(root: &Temp) -> (Slots, Release) {
    let mut owner = confirmed(root);
    owner.confirm_idle().unwrap();
    let next = owner.stage(&bundle(7), reference()).unwrap();
    (owner, next)
}

#[test]
fn activation_cuts_and_a_lost_owner_preserve_both_confirmed_builds() {
    for cut in 1..=5 {
        let root = Temp::new();
        let (mut owner, next) = prepared(&root);
        owner.disk.stop.set(Some(cut));
        let result = owner.activate(next, reference());
        drop(owner);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(restored.selected().unwrap().release().build(), 6);
        assert_eq!(restored.rollback().unwrap().build(), 5, "cut {cut}");
        assert_eq!(result.is_ok(), cut == 5);
        let retry = restored.stage(&bundle(7), reference());
        if cut < 3 {
            assert!(retry.is_ok());
        } else {
            assert_eq!(retry, Err(Error::Downgrade));
        }
        assert!(matches!(restored.admission().enter(), Err(Error::Busy)));
    }
}

#[test]
fn failed_or_timed_out_trials_never_displace_the_previous_confirmed_build() {
    for failure in [Failure::Local, Failure::Timeout, Failure::Image] {
        let root = Temp::new();
        let (mut owner, next) = prepared(&root);
        let trial = owner.activate(next, reference()).unwrap();
        assert_eq!(owner.selected().unwrap().release(), next);
        assert_eq!(owner.rollback(), Err(Error::Busy));
        let health = ready(Uuid::new_v4(), 7, false);
        assert_eq!(
            owner.observe_at(trial, health, trial.started()),
            Ok(Progress::Probing)
        );
        let result = match failure {
            Failure::Local => owner.observe(trial, Health::Failed),
            Failure::Timeout => owner.observe_at(trial, health, trial.deadline()),
            Failure::Image => {
                fs::write(root.0.join("release-next"), bundle(9)).unwrap();
                assert!(owner.selected().is_err());
                owner.observe_at(trial, health, trial.started() + Duration::from_secs(6))
            }
            _ => unreachable!(),
        };
        assert_eq!(result, Ok(Progress::RolledBack(failure)));
        assert_eq!(owner.current().unwrap().build(), 6);
        assert_eq!(owner.last_failure(), Ok(Some((7, failure))));
        assert_eq!(owner.rollback().unwrap().build(), 5);
        assert_eq!(owner.stage(&bundle(7), reference()), Err(Error::Downgrade));
    }
}

fn confirm_at_cut(root: &Temp, cut: usize) {
    let (mut owner, next) = prepared(root);
    let trial = owner.activate(next, reference()).unwrap();
    let health = ready(Uuid::new_v4(), 7, true);
    assert_eq!(
        owner.observe_at(trial, health, trial.started()),
        Ok(Progress::Probing)
    );
    owner.disk.stop.set(Some(cut));
    let result = owner.observe_at(trial, health, trial.started() + Duration::from_secs(5));
    if cut <= 10 {
        assert_eq!(result, Err(Error::Storage));
        assert!(owner.selected().is_err());
    } else {
        assert_eq!(result, Ok(Progress::Confirmed));
        assert!(!root.0.join("release-next").exists());
    }
}

#[test]
fn confirmation_cuts_preserve_the_exact_committed_pair_and_build_floor() {
    // Four ledger boundaries, two for the rename and four for cleanup.
    for cut in 1..=11 {
        let root = Temp::new();
        confirm_at_cut(&root, cut);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        let current = if cut < 3 { 6 } else { 7 };
        assert_eq!(restored.selected().unwrap().release().build(), current);
        assert_eq!(restored.rollback().unwrap().build(), current - 1);
        assert_eq!(
            restored.stage(&bundle(7), reference()),
            Err(Error::Downgrade)
        );
    }
}

#[test]
fn another_upgrade_resumes_only_the_committed_pair_at_every_promotion_phase() {
    for cut in [1, 3, 5, 9, 11] {
        let root = Temp::new();
        confirm_at_cut(&root, cut);
        let previous = if cut < 3 { 6 } else { 7 };
        let journal = fs::read(root.0.join("release-state")).unwrap();
        let mut owner = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(owner.selected().unwrap().release().build(), previous);
        assert_eq!(fs::read(root.0.join("release-state")).unwrap(), journal);
        let next = owner.stage(&bundle(8), reference()).unwrap();
        assert_eq!(owner.selected().unwrap().release().build(), previous);
        if cut < 3 {
            assert_eq!(owner.last_failure(), Ok(Some((7, Failure::Interrupted))));
        }
        owner.confirm_idle().unwrap();
        let trial = owner.activate(next, reference()).unwrap();
        confirm(&mut owner, trial);
        drop(owner);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(restored.selected().unwrap().release().build(), 8);
        assert_eq!(restored.rollback().unwrap().build(), previous);
        assert_eq!(restored.rollback(), Err(Error::Stale));
    }
}

#[test]
fn repeated_interruption_during_promotion_recovery_cannot_lose_the_committed_pair() {
    for cut in 1..=6 {
        let root = Temp::new();
        confirm_at_cut(&root, 3);
        let mut owner = Slots::open(&root.0, trust()).unwrap();
        owner.disk.stop.set(Some(cut));
        assert_eq!(owner.stage(&bundle(8), reference()), Err(Error::Storage));
        assert!(owner.selected().is_err());
        drop(owner);
        let mut restored = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(restored.selected().unwrap().release().build(), 7);
        assert_eq!(restored.rollback().unwrap().build(), 6);
    }
}

#[test]
fn a_different_signed_package_cannot_stand_in_for_either_promotion_location() {
    for (cut, name) in [(3, "release-next"), (5, "release-a")] {
        let root = Temp::new();
        confirm_at_cut(&root, cut);
        let path = root.0.join(name);
        let correct = fs::read(&path).unwrap();
        fs::write(&path, bundle(8)).unwrap();
        assert!(Slots::open(&root.0, trust()).is_err());
        fs::remove_file(&path).unwrap();
        assert!(Slots::open(&root.0, trust()).is_err());
        fs::write(&path, correct).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            Slots::open(&root.0, trust())
                .unwrap()
                .current()
                .unwrap()
                .build(),
            7
        );
    }
}

#[test]
fn inconsistent_transition_markers_cannot_authorize_a_slot_even_with_an_intact_checksum() {
    for (cut, field, replacement) in [
        (1, r#","transition":"staged_trial""#, ""),
        (3, "promoting", "staged_trial"),
        (3, r#""highest":7"#, r#""highest":8"#),
    ] {
        let root = Temp::new();
        confirm_at_cut(&root, cut);
        let path = root.0.join("release-state");
        let ledger = fs::read(&path).unwrap();
        let raw = std::str::from_utf8(&ledger[32..]).unwrap();
        let altered = raw.replace(field, replacement);
        assert_ne!(altered, raw);
        let mut bytes = Sha256::digest(altered.as_bytes()).to_vec();
        bytes.extend_from_slice(altered.as_bytes());
        fs::write(path, bytes).unwrap();
        assert!(matches!(Slots::open(&root.0, trust()), Err(Error::Storage)));
    }
}
