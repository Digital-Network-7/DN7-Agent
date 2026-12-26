//! The entire standby future, including a partial TLS handshake, is owned
//! directly by the Server exchange. Cancellation drops it without a child task.
use super::*;
use dn7_agent::protocol::{RouteAction, Routes, StandbyOpen};
use std::{
    future::{Future, pending},
    pin::Pin,
};
use tokio::time::timeout_at;

type Dial<'a> = Pin<Box<dyn Future<Output = Result<(Socket, Vec<u8>)>> + Send + 'a>>;

enum Link<'a> {
    Idle,
    Dialing(Dial<'a>),
    Accepted(Box<Socket>),
}

pub(super) struct Runtime<'a> {
    pub state: Routes,
    config: &'a Standby,
    warning: bool,
    link: Link<'a>,
}

fn send_limit(now: Instant, control: Instant, route: Option<Instant>) -> Instant {
    let until = control.min(now + IO_LIMIT);
    route.map_or(until, |bound| until.min(bound))
}

async fn open(endpoint: &Endpoint, permit: StandbyOpen) -> Result<(Socket, Vec<u8>)> {
    let until = permit.deadline.min(Instant::now() + IO_LIMIT);
    timeout_at(until.into(), async {
        if Instant::now() >= until || wall()? >= permit.expires_at {
            return Err(Error::Timeout);
        }
        let mut socket = endpoint.connect().await?;
        if wall()? >= permit.expires_at {
            return Err(Error::Timeout);
        }
        socket.send(permit.bytes, until).await?;
        let proof = socket.text(until).await?;
        Ok((socket, proof))
    })
    .await
    .map_err(|_| Error::Timeout)?
}

impl<'a> Runtime<'a> {
    pub fn new(state: Routes, config: &'a Standby) -> Self {
        Self {
            state,
            config,
            warning: false,
            link: Link::Idle,
        }
    }

    /// Drop the link first when revoking. The release is best-effort and can
    /// never revive a standby after the control connection ends.
    pub async fn apply(
        &mut self,
        action: RouteAction,
        server: &mut Socket,
        client: &mut Client,
        notify: &mut impl FnMut(Notice),
    ) -> Result<()> {
        let warning = self.state.placement_warning();
        if self.warning != warning {
            self.warning = warning;
            notify(if warning {
                Notice::PlacementWarning
            } else {
                Notice::PlacementRestored
            });
        }
        let message = match action {
            RouteAction::Idle => None,
            RouteAction::Control(bytes) => Some(bytes),
            RouteAction::Open(permit) => {
                if !matches!(self.link, Link::Idle) {
                    return Err(Error::Protocol);
                }
                let endpoint = self
                    .state
                    .active_peer()
                    .and_then(|p| self.config.lookup(p))
                    .ok_or(Error::Protocol)?;
                self.link = Link::Dialing(Box::pin(open(endpoint, permit)));
                None
            }
            RouteAction::Ready => {
                if !matches!(self.link, Link::Accepted(_)) {
                    return Err(Error::Protocol);
                }
                notify(Notice::StandbyReady);
                None
            }
            RouteAction::Refreshed => {
                notify(Notice::StandbyRefreshed);
                None
            }
            RouteAction::Close(release) => {
                self.link = Link::Idle;
                notify(Notice::StandbyUnavailable);
                release
            }
        };
        if let Some(bytes) = message {
            let now = Instant::now();
            let until = client
                .schedule(now)
                .map_err(protocol_error)?
                .status
                .next_check
                .ok_or(Error::Timeout)?;
            let deadline = send_limit(now, until, self.state.write_deadline());
            server.send(bytes, deadline).await?;
        }
        Ok(())
    }

    pub fn observed(
        &mut self,
        client: &mut Client,
        result: Result<(Socket, Vec<u8>)>,
    ) -> Result<RouteAction> {
        self.link = Link::Idle;
        if let Ok((socket, frame)) = result {
            match self.state.accepted(client, &frame, Instant::now(), wall()?) {
                Ok(action) => {
                    self.link = Link::Accepted(Box::new(socket));
                    return Ok(action);
                }
                // Invalid standby traffic closes only this standby. Its registration
                // is still owned by the independently authenticated Server.
                Err(protocol::Error::Route(_) | protocol::Error::Mismatch) => {}
                Err(error) => return Err(protocol_error(error)),
            }
        }
        self.state
            .lost(client, Instant::now())
            .map_err(protocol_error)
    }
}

/// Keep pending work inside Runtime when select cancels the waiting branch.
pub(super) async fn observe(
    runtime: &mut Option<Runtime<'_>>,
    until: Instant,
) -> Result<(Socket, Vec<u8>)> {
    match runtime.as_mut().map(|r| &mut r.link) {
        None | Some(Link::Idle) => pending().await,
        Some(Link::Dialing(future)) => future.await,
        Some(Link::Accepted(socket)) => match socket.text(until.min(socket.valid().deadline)).await
        {
            Err(Error::Timeout) if socket.valid().live() => pending().await,
            Err(error) => Err(error),
            Ok(_) => Err(Error::Protocol),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_send_uses_the_first_of_route_control_and_io_bounds() {
        let now = Instant::now();
        let control = now + Duration::from_secs(10);
        let route = now + Duration::from_millis(100);
        assert_eq!(send_limit(now, control, Some(route)), route);
        assert_eq!(send_limit(now, route, Some(control)), route);
        assert_eq!(send_limit(now, control, None), now + IO_LIMIT);
        assert_eq!(send_limit(now, control, Some(now)), now);
    }
}
