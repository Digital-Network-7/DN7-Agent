//! Create an isolated, time-limited loopback configuration in a new directory.
#[path = "../lab/issuer.rs"]
mod issuer;

use std::{env, path::PathBuf, process::ExitCode};

fn main() -> ExitCode {
    let mut args = env::args_os().skip(1);
    let (dir, second) = match (args.next(), args.next(), args.next()) {
        (Some(dir), None, None) => (dir, false),
        (Some(dir), Some(flag), None) if flag == "--second" => (dir, true),
        _ => {
            eprintln!("Usage: provision NEW_DIRECTORY [--second]");
            return ExitCode::from(2);
        }
    };
    if issuer::provision(&PathBuf::from(dir), second).is_err() {
        eprintln!("Could not provision the lab. Use an unused path in a private parent directory.");
        return ExitCode::FAILURE;
    }
    println!("Created separate Server and Agent configurations for six hours.");
    ExitCode::SUCCESS
}
