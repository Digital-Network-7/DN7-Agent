use super::{
    Error, Result,
    config::Local,
    transport::{Endpoint, IO_LIMIT, Role, Socket},
};
use dn7_agent::{
    coordinator::Registration,
    metrics::{Report, Sample},
    protocol::{self, Client, Enrollment, Event},
};
use dn7_protocol::agent::v1::{FailureCode, Pending};
use dn7_types::UtcTimestamp;
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    task::JoinHandle,
    time::{sleep_until, timeout},
};

fn wall() -> Result<UtcTimestamp> {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| Error::Timeout)?
        .as_millis();
    UtcTimestamp::from_unix_millis(i64::try_from(millis).map_err(|_| Error::Timeout)?)
        .map_err(|_| Error::Timeout)
}
fn protocol_error(error: protocol::Error) -> Error {
    match error {
        protocol::Error::Expired => Error::Timeout,
        protocol::Error::Refused(_) => Error::Refused,
        _ => Error::Protocol,
    }
}

/// Request enrollment once. Display the comparison details locally and return
/// only after the matching owner-confirmed binding has been persisted.
pub async fn pair(
    path: &Path,
    device_name: String,
    display: impl FnOnce(&str, &Pending) -> Result<()>,
) -> Result<()> {
    let local = Local::open(path, Role::Enrollment)?;
    let endpoint = Endpoint::new(Role::Enrollment, local.identity(Role::Enrollment)?);
    tokio::time::timeout_at(
        local.deadline.into(),
        enroll(&local, &endpoint, device_name, display),
    )
    .await
    .map_err(|_| Error::Timeout)?
}

pub(super) async fn enroll(
    local: &Local,
    endpoint: &Endpoint,
    device_name: String,
    display: impl FnOnce(&str, &Pending) -> Result<()>,
) -> Result<()> {
    let mut socket = endpoint.connect().await?;
    let now = Instant::now();
    let (attempt, start) = Enrollment::start(device_name.clone(), now).map_err(protocol_error)?;
    let by = now + IO_LIMIT;
    socket.send(start, by).await?;
    let reply = socket.text(by).await?;
    let owner = attempt
        .pending(&reply, Instant::now(), wall()?)
        .map_err(protocol_error)?;
    display(&device_name, owner.details())?;
    let reply = socket.text(owner.deadline().min(local.deadline)).await?;
    if Instant::now() >= local.deadline {
        return Err(Error::Timeout);
    }
    let binding = owner
        .bound(&reply, Instant::now(), wall()?)
        .map_err(protocol_error)?;
    local.store(binding)?;
    socket.close().await;
    Ok(())
}

/// Status notices intentionally omit identifiers and measurements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Notice {
    /// Server registered this control connection.
    Registered,
    /// One heartbeat receipt was accepted.
    Received,
    /// Connection ended. Backoff applies before contacting Server again.
    Retrying,
}

/// Run in the foreground until the owner cancels or Server refuses the device.
/// Only transient failures and explicitly busy replies are retried.
pub async fn run(path: &Path, metrics: bool, notify: impl FnMut(Notice)) -> Result<()> {
    if metrics && !cfg!(target_os = "linux") {
        return Err(Error::Unsupported);
    }
    let local = Local::open(path, Role::Control)?;
    let endpoint = Endpoint::new(Role::Control, local.identity(Role::Control)?);
    tokio::time::timeout_at(
        local.deadline.into(),
        monitor(&local, &endpoint, metrics, notify),
    )
    .await
    .map_err(|_| Error::Timeout)?
}

pub(super) async fn monitor(
    local: &Local,
    endpoint: &Endpoint,
    metrics: bool,
    mut notify: impl FnMut(Notice),
) -> Result<()> {
    let mut client = Client::new(local.binding()?, metrics, Instant::now());
    loop {
        let schedule = client.schedule(Instant::now()).map_err(protocol_error)?;
        if schedule.halted {
            return Err(Error::Refused);
        }
        if let Some(at) = schedule.status.retry_at {
            sleep_until(at.into()).await;
        }
        let (attempt, request) = client.register(Instant::now()).map_err(protocol_error)?;
        let result = match endpoint.connect().await {
            Ok(mut socket) => {
                let result = exchange(
                    &mut client,
                    attempt,
                    &mut socket,
                    request,
                    metrics,
                    &mut notify,
                )
                .await;
                if result == Err(Error::Revoked) {
                    // Revoke before trying to flush a close frame to a slow Server.
                    local.retire()?;
                }
                if matches!(result, Err(Error::Revoked | Error::Refused) | Ok(())) {
                    socket.close().await;
                }
                result
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(()) | Err(Error::Disconnected | Error::Timeout) => {
                let now = Instant::now();
                if client.schedule(now).map_err(protocol_error)?.attempt == Some(attempt) {
                    client.disconnected(attempt, now).map_err(protocol_error)?;
                }
                notify(Notice::Retrying);
            }
            Err(error) => return Err(error),
        }
    }
}

async fn exchange(
    client: &mut Client,
    attempt: Registration,
    socket: &mut Socket,
    request: Vec<u8>,
    metrics: bool,
    notify: &mut impl FnMut(Notice),
) -> Result<()> {
    let mut observer = None;
    let until = client
        .schedule(Instant::now())
        .map_err(protocol_error)?
        .status
        .next_check
        .ok_or(Error::Timeout)?;
    socket
        .send(request, until.min(Instant::now() + IO_LIMIT))
        .await?;
    loop {
        let state = client.schedule(Instant::now()).map_err(protocol_error)?;
        if state.attempt != Some(attempt) {
            return Err(Error::Timeout);
        }
        let expires = state.status.next_check.ok_or(Error::Timeout)?;
        let due = state.heartbeat_at.unwrap_or(expires);
        let raw = if Instant::now() >= due {
            // A revocation wins over a slow procfs read. Only a receipt, never
            // a local write or a WebSocket ping, can extend the idle deadline.
            tokio::select! {
                biased;
                reply=socket.text(expires)=>reply?,
                sample=observe(&mut observer)=>{
                    let now=Instant::now();
                    if now>=expires {return Err(Error::Timeout);}
                    let bytes=client.heartbeat(attempt,sample,now).map_err(protocol_error)?;
                    socket.send(bytes,expires.min(now+IO_LIMIT)).await?;
                    continue;
                }
            }
        } else {
            match socket.text(due.min(expires)).await {
                Err(Error::Timeout) if due < expires => continue,
                result => result?,
            }
        };
        let now = Instant::now();
        match client.receive(attempt, &raw, now).map_err(protocol_error)? {
            Event::Registered => {
                let next = client
                    .schedule(now)
                    .map_err(protocol_error)?
                    .heartbeat_at
                    .ok_or(Error::Protocol)?;
                // This lab only accepts low-frequency observations.
                if !(Duration::from_secs(1)..=Duration::from_secs(300))
                    .contains(&next.saturating_duration_since(now))
                {
                    return Err(Error::Protocol);
                }
                if metrics {
                    observer = Some(Observer::start());
                }
                notify(Notice::Registered);
            }
            Event::Received => notify(Notice::Received),
            Event::Revoked => return Err(Error::Revoked),
            Event::Refused(reply) if reply.code == FailureCode::Busy => return Ok(()),
            Event::Refused(_) => return Err(Error::Refused),
        }
    }
}

struct Observer {
    previous: Option<Sample>,
    task: Option<JoinHandle<Option<Sample>>>,
}

impl Observer {
    fn start() -> Self {
        Self {
            previous: None,
            task: Some(tokio::task::spawn_blocking(|| Sample::collect().ok())),
        }
    }
}

async fn observe(state: &mut Option<Observer>) -> Option<Report> {
    let state = state.as_mut()?;
    // Never queue a new read behind a stalled one. A late observation can
    // serve as a fresh baseline, never as the new end of a previous interval.
    if let Some(task) = state.task.as_ref() {
        if !task.is_finished() {
            return None;
        }
        state.previous = state.task.take()?.await.ok().flatten();
    }
    state.task = Some(tokio::task::spawn_blocking(|| Sample::collect().ok()));
    let result = timeout(Duration::from_millis(500), state.task.as_mut()?)
        .await
        .ok()?;
    state.task = None;
    let sample = result.ok().flatten();
    let previous = std::mem::replace(&mut state.previous, sample);
    state.previous.as_ref()?.since(previous.as_ref()?).ok()
}
