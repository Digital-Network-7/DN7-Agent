use super::{
    Error, Result,
    config::Identity,
    validity::{self, Lifetime},
};
use dn7_protocol::agent::v1::MAX_BYTES;
use futures_util::{SinkExt, StreamExt};
use rustls::pki_types::ServerName;
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    time::{Duration, Instant},
};
use tokio::{net::TcpStream, time::timeout};
use tokio_rustls::{TlsConnector, client::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, client_async_with_config,
    tungstenite::{Error as WsError, Message, error::ProtocolError, protocol::WebSocketConfig},
};

pub(super) const IO_LIMIT: Duration = Duration::from_secs(5);
const SERVER: SocketAddrV4 = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 18444);

#[derive(Clone, Copy, Eq, PartialEq)]
pub(super) enum Role {
    Enrollment,
    Control,
}
impl Role {
    fn path(self) -> &'static str {
        match self {
            Self::Enrollment => dn7_protocol::handshake::ENROLLMENT_PATH,
            Self::Control => dn7_protocol::handshake::AGENT_PATH,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Enrollment => "enrollment",
            Self::Control => "control",
        }
    }
}

/// The destination and trust material come exclusively from local configuration.
pub(super) struct Endpoint {
    addr: SocketAddrV4,
    target: Target,
    identity: Identity,
}

enum Target {
    Server(Role),
    Standby { expected_leaf: Vec<u8> },
}

impl Endpoint {
    pub fn new(role: Role, identity: Identity) -> Self {
        Self {
            addr: SERVER,
            target: Target::Server(role),
            identity,
        }
    }

    pub fn standby_address(addr: SocketAddrV4) -> bool {
        *addr.ip() == Ipv4Addr::LOCALHOST && addr.port() != 0
    }

    pub fn standby(addr: SocketAddrV4, identity: Identity, expected_leaf: Vec<u8>) -> Result<Self> {
        if !Self::standby_address(addr) || expected_leaf.is_empty() {
            return Err(Error::Configuration);
        }
        Ok(Self {
            addr,
            identity,
            target: Target::Standby { expected_leaf },
        })
    }

    #[cfg(test)]
    pub fn test_port(&mut self, port: u16) {
        self.addr.set_port(port);
    }

    pub fn valid(&self) -> Lifetime {
        self.identity.valid
    }

    pub async fn connect(&self) -> Result<Socket> {
        timeout(IO_LIMIT, self.valid().during(self.dial()))
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn dial(&self) -> Result<Socket> {
        let stream = TcpStream::connect(self.addr)
            .await
            .map_err(|_| Error::Disconnected)?;
        stream.set_nodelay(true).map_err(|_| Error::Disconnected)?;
        let name = ServerName::IpAddress((*self.addr.ip()).into());
        let tls = TlsConnector::from(self.identity.config.clone())
            .connect(name, stream)
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::TimedOut => Error::Disconnected,
                _ => Error::Tls,
            })?;
        let Some([leaf]) = tls.get_ref().1.peer_certificates() else {
            return Err(Error::Tls);
        };
        let valid = self.valid().intersect(validity::server(leaf.as_ref())?);
        let url = match &self.target {
            Target::Server(role) => format!("wss://{}{}", self.addr, role.path()),
            Target::Standby { expected_leaf } => {
                if leaf.as_ref() != expected_leaf {
                    return Err(Error::Tls);
                }
                format!(
                    "wss://{}{}",
                    self.addr,
                    dn7_protocol::route::v1::STANDBY_PATH
                )
            }
        };
        let settings = WebSocketConfig::default()
            .max_message_size(Some(MAX_BYTES))
            .max_frame_size(Some(MAX_BYTES))
            .read_buffer_size(MAX_BYTES)
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_BYTES * 2);
        let (socket, response) = valid
            .during(async {
                client_async_with_config(url, tls, Some(settings))
                    .await
                    .map_err(ws_error)
            })
            .await?;
        if [
            "sec-websocket-protocol",
            "sec-websocket-extensions",
            "set-cookie",
        ]
        .iter()
        .any(|h| response.headers().contains_key(*h))
        {
            return Err(Error::Protocol);
        }
        Ok(Socket(socket, valid))
    }
}

fn ws_error(error: WsError) -> Error {
    match error {
        WsError::Io(_)
        | WsError::ConnectionClosed
        | WsError::AlreadyClosed
        | WsError::Protocol(ProtocolError::ResetWithoutClosingHandshake) => Error::Disconnected,
        _ => Error::Protocol,
    }
}

pub(super) struct Socket(WebSocketStream<TlsStream<TcpStream>>, Lifetime);

/// A result that becomes writable at the exclusive deadline must not win.
/// Poll the bound first, including when the write itself is immediately ready.
async fn bounded<T>(deadline: Instant, task: impl Future<Output = Result<T>>) -> Result<T> {
    tokio::pin!(task);
    tokio::select! {
        biased;
        _=tokio::time::sleep_until(deadline.into())=>Err(Error::Timeout),
        value=std::future::poll_fn(|cx|{
            if Instant::now()>=deadline {return std::task::Poll::Ready(Err(Error::Timeout))}
            task.as_mut().poll(cx)
        })=>value,
    }
}

impl Socket {
    pub fn valid(&self) -> Lifetime {
        self.1
    }
    pub async fn send(&mut self, bytes: Vec<u8>, deadline: Instant) -> Result<()> {
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        if bytes.len() > MAX_BYTES {
            return Err(Error::Protocol);
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::Protocol)?;
        self.1
            .during(bounded(deadline, async {
                self.0
                    .send(Message::Text(text.into()))
                    .await
                    .map_err(|_| Error::Disconnected)
            }))
            .await
    }

    /// The original deadline covers all transport control frames, including pings.
    pub async fn text(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        self.1
            .during(bounded(deadline, async {
                loop {
                    if Instant::now() >= deadline {
                        return Err(Error::Timeout);
                    }
                    match self.0.next().await {
                        Some(Ok(Message::Text(bytes))) => return Ok(bytes.as_bytes().to_vec()),
                        Some(Ok(Message::Ping(_))) => {
                            self.0.flush().await.map_err(|_| Error::Disconnected)?
                        }
                        Some(Ok(Message::Pong(_))) => {}
                        Some(Err(error)) => return Err(ws_error(error)),
                        None | Some(Ok(Message::Close(_))) => return Err(Error::Disconnected),
                        _ => return Err(Error::Protocol),
                    }
                }
            }))
            .await
    }

    pub async fn close(&mut self) {
        let _ = timeout(Duration::from_secs(1), self.0.close(None)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn an_expired_write_is_never_polled() {
        let result: Result<()> =
            bounded(Instant::now(), async { panic!("expired operation polled") }).await;
        assert_eq!(result, Err(Error::Timeout));
    }
}
