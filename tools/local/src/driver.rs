use super::{
    Error, Result,
    config::{Local, Standby},
    transport::{Endpoint, IO_LIMIT, Role, Socket},
};
use dn7_agent::{
    coordinator::Registration,
    metrics::{Report, Sample},
    protocol::{self, Client, ControlEvent, Enrollment, Event, RouteAction},
};
use dn7_protocol::agent::v1::{FailureCode, Pending};
use dn7_types::UtcTimestamp;
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::{
    sync::{Semaphore, oneshot},
    time::{sleep_until, timeout_at},
};

mod standby;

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
    endpoint
        .valid()
        .during(enroll(&local, &endpoint, device_name, display))
        .await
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
    let reply = socket
        .text(owner.deadline().min(socket.valid().deadline()))
        .await?;
    if !socket.valid().live() {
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
    /// Both Server and Relay confirmed the current standby.
    StandbyReady,
    /// Server accepted this Agent's distinct lease refresh.
    StandbyRefreshed,
    /// No current standby. Device registration may still be healthy.
    StandbyUnavailable,
    /// One or more scheduled bundles have an inactive certificate window.
    StandbyCredentialsUnavailable,
    /// A replacement is missing, unavailable or not locally approved.
    PlacementWarning,
    /// A complete usable placement was received after a warning.
    PlacementRestored,
}

/// Run in the foreground until the owner cancels or Server refuses the device.
/// Only transient failures and explicitly busy replies are retried.
pub async fn run(path: &Path, metrics: bool, notify: impl FnMut(Notice)) -> Result<()> {
    run_with_options(path, metrics, false, notify).await
}

/// Enable the dedicated local standby only on explicit request. This never
/// accepts a network destination, credentials or SSH instructions from callers.
pub async fn run_with_options(
    path: &Path,
    metrics: bool,
    routes: bool,
    notify: impl FnMut(Notice),
) -> Result<()> {
    if metrics && !cfg!(target_os = "linux") {
        return Err(Error::Unsupported);
    }
    let local = Local::open(path, Role::Control)?;
    let endpoint = Endpoint::new(Role::Control, local.identity(Role::Control)?);
    let standby = routes.then(|| local.standby()).transpose()?;
    // Scheduled standby profiles each have their own validity bounds.
    // A retired endpoint cannot shorten a healthy registration.
    let mut valid = endpoint.valid();
    if let Some(plan) = standby.as_ref().filter(|p| !p.placement) {
        let relay = plan.endpoint.as_ref().ok_or(Error::Credentials)?;
        valid = valid.intersect(relay.valid());
    }
    valid
        .during(monitor(
            &local,
            &endpoint,
            metrics,
            standby.as_ref(),
            notify,
        ))
        .await
}

pub(super) async fn monitor(
    local: &Local,
    endpoint: &Endpoint,
    metrics: bool,
    standby: Option<&Standby>,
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
                let result = socket
                    .valid()
                    .during(exchange(
                        &mut client,
                        attempt,
                        &mut socket,
                        request,
                        metrics,
                        standby,
                        &mut notify,
                    ))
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

// Recheck the generation before dispatching any standby event. A timeout
// invalidates its owner and the route in the same coordinator transition.
fn active(client: &mut Client, attempt: Registration, now: Instant) -> Result<protocol::Schedule> {
    let state = client.schedule(now).map_err(protocol_error)?;
    match state.attempt {
        Some(current) if current == attempt => Ok(state),
        None if state.halted => Err(Error::Refused),
        None => Err(Error::Timeout),
        Some(_) => Err(Error::Protocol),
    }
}

async fn exchange(
    client: &mut Client,
    attempt: Registration,
    socket: &mut Socket,
    request: Vec<u8>,
    metrics: bool,
    config: Option<&Standby>,
    notify: &mut impl FnMut(Notice),
) -> Result<()> {
    let mut observer = None;
    let mut route: Option<standby::Runtime<'_>> = None;
    let until = client
        .write_deadline(Instant::now())
        .map_err(protocol_error)?;
    socket
        .send(request, until.min(Instant::now() + IO_LIMIT))
        .await?;
    loop {
        let now = Instant::now();
        let state = active(client, attempt, now)?;
        if let Some(runtime) = route.as_mut() {
            let action = runtime
                .state
                .poll(client, now, wall()?)
                .map_err(protocol_error)?;
            if !matches!(action, RouteAction::Idle) {
                runtime.apply(action, socket, client, notify).await?;
                continue;
            }
        }
        let mut expires = state.status.next_check.ok_or(Error::Timeout)?;
        if let Some(route_deadline) = route.as_ref().and_then(|rt| rt.state.deadline()) {
            expires = expires.min(route_deadline);
        }
        let due = state.heartbeat_at.unwrap_or(expires);
        let heartbeat_due = Instant::now() >= due;
        // Drop both connections on control loss. The Server gets priority
        // over standby frames, even during a pending mTLS handshake.
        let raw = tokio::select! {
            biased;
            _=sleep_until(expires.into())=>continue,
            reply=socket.text(expires)=>match reply {
                Err(Error::Timeout)=>continue,
                result=>result?,
            },
            result=standby::observe(&mut route,expires)=>{
                let now=Instant::now();
                active(client,attempt,now)?;
                let rt=route.as_mut().ok_or(Error::Protocol)?;
                let action=rt.observed(client,result,now)?;
                rt.apply(action,socket,client,notify).await?;
                continue;
            }
            _=sleep_until(due.into()),if !heartbeat_due && due<expires=>continue,
            _=observe(&mut observer),if heartbeat_due=>{
                let now=Instant::now();
                if now>=expires {continue}
                let sample = observer.as_mut().and_then(Observer::take);
                let bytes=client.heartbeat(attempt,sample,now).map_err(protocol_error)?;
                let control = client.write_deadline(now).map_err(protocol_error)?;
                let route_limit = route.as_ref().and_then(|rt| rt.state.write_deadline());
                socket.send(bytes, standby::send_limit(now,control,route_limit)).await?;
                continue;
            }
        };
        let now = Instant::now();
        active(client, attempt, now)?;
        let event = if let Some(rt) = route.as_mut() {
            match rt
                .state
                .control(client, &raw, now, wall()?)
                .map_err(protocol_error)?
            {
                ControlEvent::Agent(event) => event,
                ControlEvent::Route(action) => {
                    rt.apply(action, socket, client, notify).await?;
                    continue;
                }
            }
        } else {
            client.receive(attempt, &raw, now).map_err(protocol_error)?
        };
        match event {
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
                if let Some(plan) = config {
                    let state = if plan.placement {
                        let profiles = plan.profiles();
                        if profiles.len() != plan.configured() {
                            notify(Notice::StandbyCredentialsUnavailable);
                        }
                        if profiles.is_empty() {
                            notify(Notice::StandbyUnavailable);
                            None
                        } else {
                            Some(client.scheduled_routes(attempt, &profiles, now))
                        }
                    } else {
                        Some(client.routes(attempt, plan.pins, now))
                    }
                    .transpose()
                    .map_err(protocol_error)?;
                    route = state.map(|state| standby::Runtime::new(state, plan));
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

// A blocked statvfs cannot be cancelled. One permit covers all control
// generations, including a read whose owner has disconnected. A detached
// read-only thread keeps runtime shutdown independent of the filesystem.
static HOST_READ: Semaphore = Semaphore::const_new(1);
const READ_BUDGET: Duration = Duration::from_millis(500);
type PendingSample = oneshot::Receiver<Option<Sample>>;

fn sample_once(
    slot: &'static Semaphore,
    until: Instant,
    collect: impl FnOnce() -> Option<Sample> + Send + 'static,
) -> Option<PendingSample> {
    let permit = slot.try_acquire().ok()?;
    let (send, receive) = oneshot::channel();
    std::thread::Builder::new()
        .name("dn7-metrics".into())
        .spawn(move || {
            if send.is_closed() || Instant::now() >= until {
                return;
            }
            // An initial baseline might only be consumed at the next
            // heartbeat. Check its original deadline on this thread too.
            let result = collect().filter(|_| Instant::now() < until);
            drop(permit);
            let _ = send.send(result);
        })
        .ok()?;
    Some(receive)
}

// The select can drop the waiter on a routine wakeup, a control reply or
// standby traffic. Keep the read, its original budget and the completed result
// with this heartbeat until it can be sent on the same control generation.
enum Observation {
    Idle,
    Reading(Instant),
    Ready(Option<Report>),
}

struct Observer {
    observation: Observation,
    previous: Option<Sample>,
    task: Option<PendingSample>,
}

impl Observer {
    fn start() -> Self {
        Self::start_with(|| Sample::collect().ok())
    }

    fn start_with(collect: impl FnOnce() -> Option<Sample> + Send + 'static) -> Self {
        Self {
            observation: Observation::Idle,
            previous: None,
            task: sample_once(&HOST_READ, Instant::now() + READ_BUDGET, collect),
        }
    }

    async fn read(&mut self) -> Option<Report> {
        let until = match self.observation {
            Observation::Ready(report) => return report,
            Observation::Reading(until) => until,
            Observation::Idle => {
                // Only registration leaves an initial baseline here. A
                // pending read still owns the permit even after we drop it.
                if let Some(mut baseline) = self.task.take() {
                    self.previous = baseline.try_recv().ok().flatten();
                }
                let until = Instant::now() + READ_BUDGET;
                self.task = sample_once(&HOST_READ, until, || Sample::collect().ok());
                self.observation = Observation::Reading(until);
                until
            }
        };
        let result = match self.task.as_mut() {
            Some(task) => timeout_at(until.into(), task)
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten(),
            None => None,
        };
        self.task = None;
        let previous = self.previous.take();
        // A ready receiver can win timeout_at even after its deadline.
        if Instant::now() >= until {
            return None;
        }
        self.previous = result;
        self.previous.as_ref()?.since(previous.as_ref()?).ok()
    }

    fn take(&mut self) -> Option<Report> {
        let Observation::Ready(report) = self.observation else {
            return None;
        };
        self.observation = Observation::Idle;
        report
    }
}

async fn observe(state: &mut Option<Observer>) {
    if let Some(state) = state {
        state.observation = Observation::Ready(state.read().await);
    }
}

#[cfg(test)]
mod tests;
