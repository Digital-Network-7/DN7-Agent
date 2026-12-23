use super::{Error, Result};
use dn7_protocol::agent::v1::MAX_BYTES;
use futures_util::{SinkExt, StreamExt};
use rustls::{ClientConfig, pki_types::ServerName};
use std::{
    net::{Ipv4Addr, SocketAddrV4},
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    time::{timeout, timeout_at},
};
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
    pub fn name(self) -> &'static str {
        match self {
            Self::Enrollment => "enrollment",
            Self::Control => "control",
        }
    }
}

/// No URL, host, port, path, proxy or trust store comes from a remote message.
pub(super) struct Endpoint {
    addr: SocketAddrV4,
    role: Role,
    identity: Arc<ClientConfig>,
}

impl Endpoint {
    pub fn new(role: Role, identity: Arc<ClientConfig>) -> Self {
        Self {
            addr: SERVER,
            role,
            identity,
        }
    }

    #[cfg(test)]
    pub fn test_port(&mut self, port: u16) {
        self.addr.set_port(port);
    }

    pub async fn connect(&self) -> Result<Socket> {
        timeout(IO_LIMIT, self.dial())
            .await
            .map_err(|_| Error::Timeout)?
    }

    async fn dial(&self) -> Result<Socket> {
        let stream = TcpStream::connect(self.addr)
            .await
            .map_err(|_| Error::Disconnected)?;
        stream.set_nodelay(true).map_err(|_| Error::Disconnected)?;
        let name = ServerName::IpAddress((*self.addr.ip()).into());
        let tls = TlsConnector::from(self.identity.clone())
            .connect(name, stream)
            .await
            .map_err(|error| match error.kind() {
                std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::UnexpectedEof
                | std::io::ErrorKind::TimedOut => Error::Disconnected,
                _ => Error::Tls,
            })?;
        let url = format!("wss://{}/agent/v1/{}", self.addr, self.role.name());
        let settings = WebSocketConfig::default()
            .max_message_size(Some(MAX_BYTES))
            .max_frame_size(Some(MAX_BYTES))
            .read_buffer_size(MAX_BYTES)
            .write_buffer_size(0)
            .max_write_buffer_size(MAX_BYTES * 2);
        let (socket, response) = client_async_with_config(url, tls, Some(settings))
            .await
            .map_err(ws_error)?;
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
        Ok(Socket(socket))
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

pub(super) struct Socket(WebSocketStream<TlsStream<TcpStream>>);

impl Socket {
    pub async fn send(&mut self, bytes: Vec<u8>, deadline: Instant) -> Result<()> {
        if Instant::now() >= deadline {
            return Err(Error::Timeout);
        }
        if bytes.len() > MAX_BYTES {
            return Err(Error::Protocol);
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::Protocol)?;
        timeout_at(deadline.into(), self.0.send(Message::Text(text.into())))
            .await
            .map_err(|_| Error::Timeout)?
            .map_err(|_| Error::Disconnected)
    }

    /// The original deadline covers all transport control frames, including pings.
    pub async fn text(&mut self, deadline: Instant) -> Result<Vec<u8>> {
        timeout_at(deadline.into(), async {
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
        })
        .await
        .map_err(|_| Error::Timeout)?
    }

    pub async fn close(&mut self) {
        let _ = timeout(Duration::from_secs(1), self.0.close(None)).await;
    }
}
