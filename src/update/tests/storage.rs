use super::*;
use std::fs;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};

mod trial;

struct Temp(PathBuf);

impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("dn7-stage-{}", uuid::Uuid::new_v4()));
        fs::DirBuilder::new().mode(0o700).create(&path).unwrap();
        Self(path)
    }

    fn slots(&self) -> Slots {
        Slots::provision(&self.0, trust(), &bundle(5), reference()).unwrap()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

#[test]
fn staging_is_exclusive_private_and_keeps_the_confirmed_slot() {
    let root = Temp::new();
    let mut slots = root.slots();
    assert!(matches!(Slots::open(&root.0, trust()), Err(Error::Busy)));
    let known = slots.current().unwrap();
    let raw = bundle(6);
    assert_eq!(slots.stage(&raw, reference()).unwrap().build(), 6);
    assert_eq!(slots.current().unwrap(), known);
    for name in ["release-a", "release-state", "release-next"] {
        let metadata = fs::metadata(root.0.join(name)).unwrap();
        assert_eq!(metadata.permissions().mode() & 0o7777, 0o600);
    }
    assert_eq!(slots.stage(&bundle(4), reference()), Err(Error::Downgrade));
    let mut bad = bundle(7);
    bad[24] ^= 1;
    assert_eq!(slots.stage(&bad, reference()), Err(Error::Signature));
    assert_eq!(fs::read(root.0.join("release-next")).unwrap(), raw);
    drop(slots);
    assert!(Slots::provision(&root.0, trust(), &bundle(2), reference()).is_err());
    let restored = Slots::open(&root.0, trust()).unwrap();
    assert_eq!(restored.current().unwrap(), known);
    drop(restored);
    let beta = Trust::new(Channel::Test, signer().verifying_key().to_bytes()).unwrap();
    assert!(Slots::open(&root.0, beta).is_err());
}

#[test]
fn private_directory_and_fixed_files_reject_links_and_external_data() {
    let root = Temp::new();
    let elsewhere = Temp::new();
    let file = elsewhere.0.join("identity");
    fs::write(&file, b"fixture").unwrap();
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    let alias = elsewhere.0.join("store");
    symlink(&root.0, &alias).unwrap();
    let init = |dir: &Path| Slots::provision(dir, trust(), &bundle(1), reference());
    assert!(init(&alias).is_err());
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(init(&root.0).is_err());
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o700)).unwrap();
    let config = root.0.join("agent.json");
    fs::write(&config, b"reserved").unwrap();
    assert!(init(&root.0).is_err());
    assert_eq!(fs::read(&config).unwrap(), b"reserved");
    fs::remove_file(config).unwrap();
    let mut slots = root.slots();
    for name in ["release-next", "release-tmp"] {
        let target = root.0.join(name);
        symlink(&file, &target).unwrap();
        assert!(slots.stage(&bundle(8), reference()).is_err());
        fs::remove_file(&target).unwrap();
        fs::hard_link(&file, &target).unwrap();
        assert!(slots.stage(&bundle(8), reference()).is_err());
        fs::remove_file(&target).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"fixture");
    }
}

#[test]
fn a_damaged_or_missing_ledger_never_reinitializes_from_unconfirmed_files() {
    for name in ["release-state", "release-a"] {
        let root = Temp::new();
        let mut slots = root.slots();
        slots.stage(&bundle(9), reference()).unwrap();
        let path = root.0.join(name);
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 1;
        fs::write(&path, bytes).unwrap();
        assert!(slots.current().is_err());
        drop(slots);
        assert!(Slots::open(&root.0, trust()).is_err());
        fs::remove_file(path).unwrap();
        assert!(Slots::open(&root.0, trust()).is_err());
        assert!(Slots::provision(&root.0, trust(), &bundle(1), reference()).is_err());
    }
}

#[test]
fn low_space_and_interrupted_staging_never_damage_the_confirmed_package() {
    let root = Temp::new();
    let mut slots = root.slots();
    let base = slots.current().unwrap();
    slots.disk.free.set(Some(0));
    assert_eq!(slots.stage(&bundle(6), reference()), Err(Error::Space));
    assert!(!root.0.join("release-next").exists());
    slots.disk.free.set(None);
    for cut in 1..=4 {
        slots.disk.stop.set(Some(cut));
        assert!(slots.stage(&bundle(6), reference()).is_err());
        drop(slots);
        slots = Slots::open(&root.0, trust()).unwrap();
        assert_eq!(slots.current().unwrap(), base);
    }
    slots.stage(&bundle(6), reference()).unwrap();
}

#[test]
fn retry_cleans_only_the_private_interrupted_write_before_checking_space() {
    let root = Temp::new();
    let mut slots = root.slots();
    let original = bundle(6);
    slots.stage(&original, reference()).unwrap();
    let other = root.0.join("unrelated");
    fs::write(&other, b"untouched").unwrap();
    let package = bundle(7);
    slots.disk.stop.set(Some(2));
    assert_eq!(slots.stage(&package, reference()), Err(Error::Storage));
    drop(slots);
    let tmp = root.0.join("release-tmp");
    assert_eq!(fs::read(&tmp).unwrap(), package);
    let mut slots = Slots::open(&root.0, trust()).unwrap();
    // Even if the filesystem has not returned any blocks yet, retry must
    // release the old temporary allocation before enforcing the reserve.
    slots.disk.free.set(Some(4 * 1024 * 1024 - 1));
    assert_eq!(slots.stage(&package, reference()), Err(Error::Space));
    assert!(!tmp.exists());
    assert_eq!(fs::read(root.0.join("release-next")).unwrap(), original);
    assert_eq!(fs::read(&other).unwrap(), b"untouched");
    assert_eq!(slots.current().unwrap().build(), 5);
    slots
        .disk
        .free
        .set(Some(4 * 1024 * 1024 + package.len() as u64));
    assert_eq!(slots.stage(&package, reference()).unwrap().build(), 7);
}

#[test]
fn retry_after_a_completed_rename_can_reuse_only_the_exact_package() {
    let root = Temp::new();
    let mut slots = root.slots();
    let package = bundle(6);
    slots.disk.stop.set(Some(3));
    assert_eq!(slots.stage(&package, reference()), Err(Error::Storage));
    drop(slots);
    let mut slots = Slots::open(&root.0, trust()).unwrap();
    slots.disk.free.set(Some(4 * 1024 * 1024));
    assert_eq!(slots.stage(&package, reference()).unwrap().build(), 6);
    assert_eq!(slots.stage(&bundle(7), reference()), Err(Error::Space));
    slots.disk.free.set(Some(4 * 1024 * 1024 - 1));
    assert_eq!(slots.stage(&package, reference()), Err(Error::Space));
    assert_eq!(fs::read(root.0.join("release-next")).unwrap(), package);
}

#[test]
fn ambiguous_temp_metadata_stops_recovery_without_deleting_anything() {
    let root = Temp::new();
    let mut slots = root.slots();
    let path = root.0.join("release-tmp");
    fs::write(&path, b"other").unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(slots.stage(&bundle(6), reference()), Err(Error::Storage));
    assert_eq!(fs::read(&path).unwrap(), b"other");
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let invalid_length = MAX_PACKAGE_BYTES as u64 + 1;
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(invalid_length)
        .unwrap();
    assert_eq!(slots.stage(&bundle(6), reference()), Err(Error::Storage));
    assert_eq!(fs::metadata(&path).unwrap().len(), invalid_length);
}

#[test]
fn staging_rejects_utc_regression_even_within_the_reference_tolerance() {
    let root = Temp::new();
    let mut slots = root.slots();
    let now = reference();
    let behind = Reference::new(instant(now.utc.unix_millis() - 1_000), now.at);
    assert_eq!(slots.stage(&bundle(6), behind), Err(Error::Time));
}
