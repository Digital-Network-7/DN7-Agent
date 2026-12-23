//! Launch the real binary without a configuration directory, credentials or a network listener.
use std::process::{Command, Output};

fn run(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_dn7-agent"))
        .args(args)
        .output()
        .unwrap()
}

#[test]
fn explicit_commands_only_and_no_echo_of_arguments() {
    for arg in ["--version", "--help", "-h"] {
        let out = run(&[arg]);
        assert!(out.status.success());
        assert!(out.stderr.is_empty());
        assert!(String::from_utf8_lossy(&out.stdout).contains("dn7-agent"));
    }
    for args in [
        vec![],
        vec!["--listen"],
        vec!["inspect", "sensitive"],
        vec!["--version", "sensitive"],
    ] {
        let out = run(&args);
        assert_eq!(out.status.code(), Some(2));
        assert!(out.stdout.is_empty());
        assert!(!String::from_utf8_lossy(&out.stderr).contains("sensitive"));
    }
}

#[cfg(not(target_os = "linux"))]
#[test]
fn other_platforms_never_simulate_linux_metrics() {
    let out = run(&["inspect"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(out.stdout.is_empty());
    assert!(String::from_utf8_lossy(&out.stderr).contains("Linux"));
}

#[cfg(target_os = "linux")]
#[test]
fn linux_samples_real_procfs_and_root_without_privileges() {
    let out = run(&["inspect"]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.stderr.is_empty());
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(report["elapsed_ms"].as_u64().unwrap() >= 1000);
    if let Some(bp) = report.get("cpu_busy_bp") {
        assert!(bp.as_u64().unwrap() <= 10_000);
    }
    let bytes = |value: &serde_json::Value| value.as_str().unwrap().parse::<u64>().unwrap();
    for key in ["memory", "root_filesystem"] {
        let total = bytes(&report[key]["total_bytes"]);
        assert!(total > 0);
        assert!(bytes(&report[key]["available_bytes"]) <= total);
    }
    bytes(&report["network"]["received_bytes"]);
    bytes(&report["network"]["sent_bytes"]);
}
