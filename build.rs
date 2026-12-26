//! Keep direct Cargo builds subject to the same offline check as CI.
use std::process::{Command, Stdio};

fn main() {
    // Read the path only after the lock and the checkout have passed the
    // offline check. Tests must not silently use an older local checkout.
    let checked = Command::new("sh")
        .args(["scripts/core.sh", "verified-path"])
        .stderr(Stdio::inherit())
        .output()
        .expect("run the Core revision check with sh");
    assert!(
        checked.status.success(),
        "Core checkout verification failed"
    );
    let core = std::str::from_utf8(&checked.stdout)
        .expect("Core checkout path")
        .trim_end();
    assert!(
        core.starts_with(".deps/DN7-Core-")
            && core
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"./-".contains(&b)),
        "Unexpected Core checkout path"
    );
    for path in [
        "BUILD",
        "core.lock",
        "Cargo.toml",
        "tools/local/Cargo.toml",
        "scripts/core.sh",
        core,
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rustc-env=DN7_VERIFIED_CORE={core}");

    // One canonical decimal line. Never silently substitute a development
    // number for an absent, ambiguous or overflowing build identifier.
    let raw = std::fs::read_to_string("BUILD").expect("read BUILD");
    let build: u64 = raw.trim_end().parse().expect("unsigned build number");
    assert_eq!(
        raw,
        format!("{build}\n"),
        "expected one decimal line in BUILD"
    );
    println!("cargo:rustc-env=DN7_AGENT_BUILD={build}");
}
