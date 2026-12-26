use super::*;

fn confirmed(root: &Temp) -> Slots {
    let mut owner = root.slots();
    owner.confirm_idle().unwrap();
    let next = owner.stage(&bundle(6), reference()).unwrap();
    let trial = owner.activate(next, reference()).unwrap();
    confirm(&mut owner, trial);
    owner
}

#[test]
fn authorized_rollback_can_keep_admission_closed_before_and_after_restart() {
    for restart in [false, true] {
        let root = Temp::new();
        let mut owner = confirmed(&root);
        if restart {
            drop(owner);
            owner = Slots::open(&root.0, trust()).unwrap();
        }
        let gate = owner.admission();
        assert!(matches!(gate.enter(), Err(Error::Busy)));
        assert_eq!(owner.rollback().unwrap().build(), 5);
        assert!(matches!(gate.enter(), Err(Error::Busy)));
        assert_eq!(owner.last_failure(), Ok(Some((6, Failure::Manual))));
        assert_eq!(owner.rollback(), Err(Error::Stale));
        assert_eq!(owner.stage(&bundle(6), reference()), Err(Error::Downgrade));
        owner.confirm_idle().unwrap();
        drop(gate.enter().unwrap());
    }
}

#[test]
fn a_live_guard_outlives_its_owner_and_prevents_reopening_to_rollback() {
    let root = Temp::new();
    let mut owner = confirmed(&root);
    let gate = owner.admission();
    owner.confirm_idle().unwrap();
    let work = gate.enter().unwrap();
    assert_eq!(owner.rollback(), Err(Error::Busy));
    drop(owner);
    assert!(matches!(Slots::open(&root.0, trust()), Err(Error::Busy)));
    assert!(matches!(gate.enter(), Err(Error::Busy)));
    drop(work);
    let mut restored = Slots::open(&root.0, trust()).unwrap();
    assert_eq!(restored.rollback().unwrap().build(), 5);
    assert!(matches!(gate.enter(), Err(Error::Busy)));
}

#[test]
fn a_concurrent_entry_cannot_overlap_manual_rollback() {
    let root = Temp::new();
    let mut owner = confirmed(&root);
    owner.confirm_idle().unwrap();
    let gate = owner.admission();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let job = scope.spawn(|| {
            start.wait();
            gate.enter()
        });
        start.wait();
        let rolled = owner.rollback();
        let entered = job.join().unwrap();
        assert_ne!(rolled.is_ok(), entered.is_ok());
        drop(entered);
        if rolled == Err(Error::Busy) {
            assert_eq!(owner.rollback().unwrap().build(), 5);
        }
    });
    assert_eq!(owner.current().unwrap().build(), 5);
    assert!(matches!(gate.enter(), Err(Error::Busy)));
}
