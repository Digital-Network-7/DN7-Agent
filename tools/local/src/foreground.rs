use crate::Error;
use std::process::ExitCode;
use tokio::signal::unix::{SignalKind, signal};

pub(crate) async fn execute(
    run: bool,
    command: impl Future<Output = Result<(), Error>>,
) -> ExitCode {
    let (Ok(mut terminate), Ok(mut interrupt)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        return ExitCode::FAILURE;
    };
    let result = tokio::select! {
        biased;
        _ = terminate.recv() => None,
        _ = interrupt.recv() => None,
        result = command => Some(result),
    };
    match result {
        Some(Ok(())) => ExitCode::SUCCESS,
        Some(Err(error)) => {
            eprintln!("DN7 Agent stopped. {error}");
            ExitCode::FAILURE
        }
        None if run => ExitCode::SUCCESS,
        None => {
            // Server might already have committed the owner's confirmation.
            eprintln!(
                "Pairing interrupted. Check the local binding and Server device list before retrying."
            );
            ExitCode::FAILURE
        }
    }
}
