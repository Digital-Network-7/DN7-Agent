//! Create an isolated, time-limited loopback configuration in a new directory.
#[path = "../lab/issuer.rs"]
mod issuer;

use std::{env, path::PathBuf, process::ExitCode};

fn config() -> Option<(PathBuf, bool, issuer::Profile)> {
    let mut args = env::args_os().skip(1);
    let dir = args.next()?;
    if dir.as_encoded_bytes().starts_with(b"-") {
        return None;
    }
    let (mut second, mut routes, mut networks) = (false, false, false);
    for arg in args {
        if !second && arg == "--second" {
            second = true;
        } else if !routes && arg == "--routes" {
            routes = true;
        } else if !networks && arg == "--networks" {
            networks = true;
        } else {
            return None;
        }
    }
    let profile = match (routes, networks) {
        (false, false) => issuer::Profile::Agent,
        (true, false) => issuer::Profile::Standby,
        (true, true) => issuer::Profile::Network,
        (false, true) => return None,
    };
    Some((dir.into(), second, profile))
}

fn main() -> ExitCode {
    let Some((dir, second, profile)) = config() else {
        eprintln!("Usage: provision NEW_DIRECTORY [--second] [--routes [--networks]]");
        return ExitCode::from(2);
    };
    if issuer::provision(&dir, second, profile).is_err() {
        eprintln!("Could not provision the lab. Use an unused path in a private parent directory.");
        return ExitCode::FAILURE;
    }
    println!("Created isolated local configurations for six hours.");
    ExitCode::SUCCESS
}
