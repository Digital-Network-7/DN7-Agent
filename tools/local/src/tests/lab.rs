use super::*;
use rustls::{
    RootCertStore, ServerConfig,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
    server::WebPkiClientVerifier,
};
use std::{
    fs,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    sync::Arc,
};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{TlsAcceptor, server::TlsStream};
use tokio_tungstenite::{
    WebSocketStream, accept_hdr_async,
    tungstenite::handshake::server::{Request, Response},
};

pub type Peer = WebSocketStream<TlsStream<TcpStream>>;

pub struct Fixture(PathBuf);
impl Fixture {
    pub fn new() -> Self {
        Self::new_with_routes(false)
    }
    pub fn new_with_routes(routes: bool) -> Self {
        let base = std::env::temp_dir().join(format!("dn7-agent-lab-{}", Uuid::new_v4()));
        issuer::provision(
            &base,
            true,
            if routes {
                issuer::Profile::Standby
            } else {
                issuer::Profile::Agent
            },
        )
        .unwrap();
        Self(base)
    }
    pub fn root(&self) -> &Path {
        &self.0
    }
    pub fn agent(&self) -> PathBuf {
        self.0.join("agent")
    }
    pub fn server(&self) -> PathBuf {
        self.0.join("server")
    }
    pub fn peer_cert(&self, role: Role) -> Vec<u8> {
        let meta: serde_json::Value =
            serde_json::from_slice(&fs::read(self.agent().join("local.json")).unwrap()).unwrap();
        let id = meta["installation_id"].as_str().unwrap();
        fs::read(self.server().join(format!("{id}.{}.der", role.name()))).unwrap()
    }
    pub fn tls(&self) -> TlsAcceptor {
        Self::acceptor(&self.server(), "agent-ca.der", "server")
    }

    pub fn standby_tls(&self) -> TlsAcceptor {
        Self::acceptor(&self.0.join("relay-routes"), "standby-ca.der", "standby")
    }

    fn acceptor(dir: &Path, root: &str, leaf: &str) -> TlsAcceptor {
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut roots = RootCertStore::empty();
        let read = |name: &str| fs::read(dir.join(name)).unwrap();
        roots.add(CertificateDer::from(read(root))).unwrap();
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider.clone())
                .build()
                .unwrap();
        let config = ServerConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap()
            .with_client_cert_verifier(verifier)
            .with_single_cert(
                vec![CertificateDer::from(read(&format!("{leaf}.der")))],
                PrivatePkcs8KeyDer::from(read(&format!("{leaf}.key"))).into(),
            )
            .unwrap();
        TlsAcceptor::from(Arc::new(config))
    }

    pub async fn accept(&self, listener: &TcpListener, role: Role) -> Peer {
        let socket = listener.accept().await.unwrap().0;
        let tls = self.tls().accept(socket).await.unwrap();
        let cert = tls.get_ref().1.peer_certificates().unwrap();
        assert_eq!(cert.len(), 1);
        assert_eq!(cert[0].as_ref(), self.peer_cert(role));
        let expected = listener.local_addr().unwrap().to_string();
        let validate = move |request: &Request, response: Response| {
            assert_eq!(request.method(), "GET");
            assert_eq!(
                request.uri().to_string(),
                format!("/agent/v1/{}", role.name())
            );
            assert_eq!(request.headers()["host"], expected);
            for name in [
                "origin",
                "cookie",
                "authorization",
                "sec-websocket-protocol",
                "sec-websocket-extensions",
            ] {
                assert!(!request.headers().contains_key(name));
            }
            Ok(response)
        };
        accept_hdr_async(tls, validate).await.unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn channel(local: &Local, role: Role) -> (TcpListener, Endpoint) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
    let mut endpoint = Endpoint::new(role, local.identity(role).unwrap());
    endpoint.test_port(listener.local_addr().unwrap().port());
    (listener, endpoint)
}

pub async fn receive(peer: &mut Peer, direction: Direction) -> Message {
    let Frame::Text(raw) = peer.next().await.unwrap().unwrap() else {
        panic!()
    };
    wire::decode(direction, raw.as_bytes()).unwrap()
}

pub async fn send(peer: &mut Peer, body: Body, request: Option<&Message>) {
    let bytes = wire::encode(
        body.direction(),
        &Message {
            request_id: request.and_then(|r| r.request_id),
            body,
        },
    )
    .unwrap();
    peer.send(Frame::text(String::from_utf8(bytes).unwrap()))
        .await
        .unwrap();
}
