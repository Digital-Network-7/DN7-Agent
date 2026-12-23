//! Create an isolated, time-limited loopback configuration in a new directory.
#[path = "../lab/issuer.rs"]
mod issuer;

use std::{env, path::PathBuf, process::ExitCode};

fn config() -> Option<(PathBuf, bool, bool)> {
    let mut args = env::args_os().skip(1);
    let dir = args.next()?;
    if dir.as_encoded_bytes().starts_with(b"-") {
        return None;
    }
    let (mut second, mut routes) = (false, false);
    for arg in args {
        if !second && arg == "--second" {
            second = true;
        } else if !routes && arg == "--routes" {
            routes = true;
        } else {
            return None;
        }
    }
    Some((dir.into(), second, routes))
}

fn main() -> ExitCode {
    let Some((dir, second, routes)) = config() else {
        eprintln!("Usage: provision NEW_DIRECTORY [--second] [--routes]");
        return ExitCode::from(2);
    };
    if issuer::provision(&dir, second, routes).is_err() {
        eprintln!("Could not provision the lab. Use an unused path in a private parent directory.");
        return ExitCode::FAILURE;
    }
    println!("Created isolated local configurations for six hours.");
    ExitCode::SUCCESS
}
