//! Explicit foreground commands. No service registration or background launch.
use dn7_agent_local::{Error, Notice, pair, run_with_options};
use dn7_protocol::agent::v1::Pending;
use rustix::fs::{FileType, fstat};
use std::{
    env,
    io::{self, IsTerminal, Write},
    path::Path,
    process::ExitCode,
};
use tokio::signal::unix::{SignalKind, signal};

const HELP: &str = "Usage:
  dn7-agent-local pair AGENT_DIR DEVICE_NAME [--operator-pipe]
  dn7-agent-local run AGENT_DIR [--metrics] [--routes]

Contact the isolated Server at 127.0.0.1:18444 first.
Use --routes only with a provisioned loopback standby. No SSH or forwarding.
Use --operator-pipe only with a private pipe to a trusted local operator.";

fn operator_output(pipe: bool) -> Result<(), Error> {
    let out = io::stdout();
    let allowed = if pipe {
        fstat(&out).is_ok_and(|s| FileType::from_raw_mode(s.st_mode) == FileType::Fifo)
    } else {
        out.is_terminal()
    };
    allowed.then_some(()).ok_or(Error::Operator)
}

fn show(name: &str, pending: &Pending, pipe: bool) -> Result<(), Error> {
    operator_output(pipe)?;
    let mut out = io::stdout().lock();
    if pipe {
        let preview=serde_json::json!({
            "device_name":name,
            "pairing_id":pending.pairing_id,
            "code":pending.code.expose(),
            "expires_at":pending.expires_at
        });
        writeln!(out,"{preview}")
    } else {
        writeln!(out,"Device {name}\nPairing ID {}\nCode {}\nExpires {}\nCompare the full ID and name before approving in DN7.",pending.pairing_id,pending.code.expose(),pending.expires_at)
    }.and_then(|_|out.flush()).map_err(|_|Error::Operator)
}

async fn command() -> Result<(), Error> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    match args.as_slice() {
        [help] if help == "--help" || help == "-h" => {
            println!("{HELP}");
            Ok(())
        }
        [cmd, dir, name, flags @ ..]
            if cmd == "pair" && (flags.is_empty() || flags == ["--operator-pipe"]) =>
        {
            let pipe = !flags.is_empty();
            operator_output(pipe)?;
            let name = name.to_str().ok_or(Error::Configuration)?;
            pair(Path::new(dir), name.to_owned(), |name, details| {
                show(name, details, pipe)
            })
            .await?;
            eprintln!("Owner-confirmed binding saved.");
            Ok(())
        }
        [cmd, dir, flags @ ..] if cmd == "run" => {
            let metrics = flags.iter().any(|f| f == "--metrics");
            let routes = flags.iter().any(|f| f == "--routes");
            if flags.len() != usize::from(metrics) + usize::from(routes) {
                eprintln!("{HELP}");
                return Err(Error::Configuration);
            }
            run_with_options(Path::new(dir), metrics, routes, |notice| match notice {
                Notice::Registered => eprintln!("Registered."),
                Notice::Received => eprintln!("Heartbeat acknowledged."),
                Notice::Retrying => eprintln!("Waiting to retry Server."),
                Notice::StandbyReady => eprintln!("Standby ready."),
                Notice::StandbyRefreshed => eprintln!("Standby lease refreshed."),
                Notice::PlacementWarning => eprintln!("Standby replacement needs attention."),
                Notice::PlacementRestored => eprintln!("Standby placement restored."),
                Notice::StandbyCredentialsUnavailable => eprintln!("Standby profile inactive. Check its certificate dates and reprovision before restart."),
                Notice::StandbyUnavailable => eprintln!("Standby unavailable."),
            })
            .await
        }
        _ => {
            eprintln!("{HELP}");
            Err(Error::Configuration)
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let Ok(mut terminate) = signal(SignalKind::terminate()) else {
        return ExitCode::FAILURE;
    };
    let result = tokio::select! {
        biased;
        _=terminate.recv()=>return ExitCode::SUCCESS,
        _=tokio::signal::ctrl_c()=>return ExitCode::SUCCESS,
        result=command()=>result,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("DN7 Agent stopped. {error}");
            ExitCode::FAILURE
        }
    }
}
