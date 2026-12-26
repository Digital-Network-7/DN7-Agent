//! Offline device diagnostics. No control-plane client is started here.
use dn7_agent::metrics::{Error, Sample};
use std::{
    env,
    io::{self, Write},
    process::ExitCode,
    time::Duration,
};

const VERSION: &str = concat!("dn7-agent ", env!("CARGO_PKG_VERSION"));
const HELP: &str = "Usage: dn7-agent inspect | version | --version | --help
  inspect    Read local Linux host counters for one second and print JSON.
  version    Show the software version and build number.
  --version  Show the software version.";

fn inspect() -> Result<Vec<u8>, Error> {
    let previous = Sample::collect()?;
    std::thread::sleep(Duration::from_secs(1));
    let current = Sample::collect()?;
    let report = current.since(&previous)?;
    serde_json::to_vec(&report).map_err(|_| Error::Invalid)
}

fn run() -> Result<Vec<u8>, ExitCode> {
    let mut args = env::args_os().skip(1);
    let cmd = args.next();
    let command = cmd.as_deref().and_then(|arg| arg.to_str());
    match (command, args.next()) {
        (Some("--help" | "-h"), None) => Ok(HELP.as_bytes().to_vec()),
        (Some("--version"), None) => Ok(VERSION.as_bytes().to_vec()),
        (Some("version"), None) => {
            Ok(format!("{VERSION} (build {})", env!("DN7_AGENT_BUILD")).into_bytes())
        }
        (Some("inspect"), None) => inspect().map_err(|err| {
            eprintln!("DN7 Agent could not sample the host. {err}");
            ExitCode::FAILURE
        }),
        _ => {
            eprintln!("{HELP}");
            Err(ExitCode::from(2))
        }
    }
}

fn main() -> ExitCode {
    let mut bytes = match run() {
        Ok(bytes) => bytes,
        Err(code) => return code,
    };
    bytes.push(b'\n');
    if io::stdout().lock().write_all(&bytes).is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
