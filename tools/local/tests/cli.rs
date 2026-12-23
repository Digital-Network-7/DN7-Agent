//! Command-line guardrails run before configuration loading or network access.
use std::process::{Command, Stdio};

fn agent() -> Command {
    Command::new(env!("CARGO_BIN_EXE_dn7-agent-local"))
}

#[test]
fn comparison_details_require_a_tty_or_an_explicit_private_pipe() {
    let ordinary_pipe = agent()
        .args(["pair", "missing", "fixture"])
        .output()
        .unwrap();
    assert!(!ordinary_pipe.status.success());
    assert!(ordinary_pipe.stdout.is_empty());
    assert!(String::from_utf8_lossy(&ordinary_pipe.stderr).contains("private operator"));
    let redirect = agent()
        .args(["pair", "missing", "fixture", "--operator-pipe"])
        .stdout(Stdio::null())
        .output()
        .unwrap();
    assert!(!redirect.status.success());
    assert!(String::from_utf8_lossy(&redirect.stderr).contains("private operator"));
}

#[test]
fn no_alternate_endpoint_or_silent_background_mode() {
    for option in ["--endpoint", "--daemon", "--insecure"] {
        let response = agent().args(["run", "missing", option]).output().unwrap();
        assert!(!response.status.success());
        assert!(String::from_utf8_lossy(&response.stderr).contains("Usage"));
    }
    let info = agent().arg("--help").output().unwrap();
    assert!(info.status.success());
    assert!(String::from_utf8_lossy(&info.stdout).contains("127.0.0.1:18444"));
}
