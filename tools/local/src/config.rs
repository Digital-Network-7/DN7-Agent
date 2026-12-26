use super::{
    Error, Result,
    transport::{Endpoint, Role},
    validity::{Lifetime, Purpose, RoleSet},
};
use dn7_agent::{coordinator::Binding, protocol::PinnedRelay};
use dn7_protocol::agent::v1 as wire;
use dn7_protocol::route::v1::{InstanceId, PeerId};
use dn7_types::{RelayId, RequestId};
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer, UnixTime},
    server::WebPkiClientVerifier,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{Read, Write},
    net::SocketAddrV4,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Arc,
    time::{Duration, SystemTime},
};
use uuid::Uuid;
use zeroize::Zeroizing;

const MAX_FILE: u64 = 32 * 1024;
const BINDING: &str = "binding.json";
const RETIRED: &str = "retired";
const READ: OFlags = OFlags::RDONLY
    .union(OFlags::CLOEXEC)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::NONBLOCK);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Config {
    installation_id: RequestId,
    expires_unix_s: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteConfig {
    relay_id: RelayId,
    instance_id: InstanceId,
    peer_id: PeerId,
    standby: String,
    #[serde(default)]
    placement: bool,
    #[serde(default)]
    alternates: Vec<RelayId>,
}

pub(super) struct Identity {
    pub config: Arc<ClientConfig>,
    pub valid: Lifetime,
}

pub(super) struct Standby {
    pub pins: PinnedRelay,
    pub endpoint: Option<Endpoint>,
    pub placement: bool,
    others: Vec<(PinnedRelay, Option<Endpoint>)>,
}

impl Standby {
    pub fn profiles(&self) -> Vec<PinnedRelay> {
        std::iter::once((self.pins, self.endpoint.as_ref()))
            .chain(self.others.iter().map(|v| (v.0, v.1.as_ref())))
            .filter_map(|(pins, endpoint)| endpoint.filter(|e| e.valid().live()).map(|_| pins))
            .collect()
    }

    pub fn configured(&self) -> usize {
        1 + self.others.len()
    }

    pub fn lookup(&self, peer: PinnedRelay) -> Option<&Endpoint> {
        if self.pins == peer {
            return self.endpoint.as_ref();
        }
        self.others
            .iter()
            .find(|v| v.0 == peer)
            .and_then(|v| v.1.as_ref())
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    installation_id: RequestId,
    #[serde(deserialize_with = "dn7_protocol::strict::object")]
    binding: wire::Binding,
}

// Explicitly require maps. Serde otherwise also accepts positional arrays
// for structs, including nested device bindings.
fn object<T: DeserializeOwned>(raw: &[u8]) -> Result<T> {
    dn7_protocol::strict::from_slice(raw).map_err(|_| Error::Configuration)
}

pub(super) struct Local {
    dir: File,
    _lock: File,
    installation: RequestId,
    pub valid: Lifetime,
}

fn owned(file: &File, directory: bool) -> Result<()> {
    let m = file.metadata().map_err(|_| Error::Configuration)?;
    if m.uid() != rustix::process::geteuid().as_raw()
        || if directory {
            !m.is_dir() || m.mode() & 0o7777 != 0o700
        } else {
            !m.is_file()
                || m.nlink() != 1
                || m.len() == 0
                || m.len() > MAX_FILE
                || m.mode() & 0o7777 != 0o600
        }
    {
        return Err(Error::Configuration);
    }
    Ok(())
}

fn open_file(dir: &File, name: &str) -> Result<File> {
    let file: File = fs::openat(dir, name, READ, Mode::empty())
        .map_err(|_| Error::Configuration)?
        .into();
    owned(&file, false)?;
    Ok(file)
}

fn bytes(file: &File) -> Result<Vec<u8>> {
    let mut data = Vec::with_capacity(MAX_FILE as usize + 1);
    file.take(MAX_FILE + 1)
        .read_to_end(&mut data)
        .map_err(|_| Error::Configuration)?;
    if data.is_empty() || data.len() as u64 > MAX_FILE {
        return Err(Error::Configuration);
    }
    Ok(data)
}

fn exists(dir: &File, name: &str) -> Result<bool> {
    match fs::statat(dir, name, AtFlags::SYMLINK_NOFOLLOW) {
        Ok(_) => Ok(true),
        Err(rustix::io::Errno::NOENT) => Ok(false),
        Err(_) => Err(Error::Configuration),
    }
}

fn exclude_keys(dir: &File) -> Result<()> {
    for forbidden in [
        "server.key",
        "agent.json",
        "agent-ca.key",
        "instance.key",
        "standby.key",
        "standby-ca.key",
        "control-ca.key",
    ] {
        if exists(dir, forbidden)? {
            return Err(Error::Configuration);
        }
    }
    Ok(())
}

impl Local {
    pub fn open(path: &Path, role: Role) -> Result<Self> {
        let dir: File = fs::open(path, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Configuration)?
            .into();
        owned(&dir, true)?;
        exclude_keys(&dir)?;
        let lock = open_file(&dir, "local.json")?;
        lock.try_lock().map_err(|_| Error::InUse)?;
        let config: Config = object(&bytes(&lock)?)?;
        if exists(&dir, RETIRED)? {
            return Err(Error::Revoked);
        }
        if exists(&dir, BINDING)? != (role == Role::Control) {
            return Err(Error::State);
        }
        let end = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(config.expires_unix_s))
            .ok_or(Error::Configuration)?;
        Ok(Self {
            valid: Lifetime::local(end)?,
            dir,
            _lock: lock,
            installation: config.installation_id,
        })
    }

    fn read(&self, name: &str) -> Result<Vec<u8>> {
        bytes(&open_file(&self.dir, name)?)
    }

    pub fn identity(&self, role: Role) -> Result<Identity> {
        let cert = self.read(&format!("{}.der", role.name()))?;
        let other = if role == Role::Control {
            "enrollment.der"
        } else {
            "control.der"
        };
        let root = self.read("agent-ca.der")?;
        let mut roles = RoleSet::new(self.valid);
        roles.include(&root, Purpose::Root)?;
        roles.include(
            &cert,
            Purpose::Client(&format!("{}.{}", self.installation, role.name())),
        )?;
        roles.distinct(&self.read(other)?)?;
        let key = Zeroizing::new(self.read(&format!("{}.key", role.name()))?);
        Self::tls(root, cert, key, roles.valid)
    }

    pub fn standby(&self) -> Result<Standby> {
        let route: RouteConfig = object(&self.read("routes.json")?)?;
        if route.alternates.len() > 98 || (!route.placement && !route.alternates.is_empty()) {
            return Err(Error::Configuration);
        }
        let mut distinct = RoleSet::new(self.valid);
        for name in ["agent-ca.der", "enrollment.der", "control.der"] {
            distinct.distinct(&self.read(name)?)?;
        }
        let (pins, endpoint) = self.profile(&self.dir, &route, &mut distinct)?;
        // Legacy single-Relay mode explicitly binds the process lifetime
        // to that endpoint. Only scheduled profiles may be quarantined.
        if !route.placement && endpoint.is_none() {
            return Err(Error::Credentials);
        }
        let mut others = Vec::with_capacity(route.alternates.len());
        let mut approved = vec![pins];
        for id in route.alternates {
            // A canonical typed UUID is the only allowed path component.
            // Keep the descriptor across all reads. Reject symlinks, borrowed
            // signing material, recursive bundles and repeated role keys.
            let dir: File = fs::openat(
                &self.dir,
                id.to_string(),
                READ | OFlags::DIRECTORY,
                Mode::empty(),
            )
            .map_err(|_| Error::Configuration)?
            .into();
            owned(&dir, true)?;
            exclude_keys(&dir)?;
            let alt: RouteConfig = object(&bytes(&open_file(&dir, "routes.json")?)?)?;
            if alt.relay_id != id || !alt.alternates.is_empty() || alt.placement {
                return Err(Error::Configuration);
            }
            let (other, endpoint) = self.profile(&dir, &alt, &mut distinct)?;
            if approved.iter().any(|p| {
                p.relay_id == other.relay_id
                    || p.endpoint == other.endpoint
                    || p.instance_id == other.instance_id
                    || p.peer_id == other.peer_id
            }) {
                return Err(Error::Configuration);
            }
            approved.push(other);
            others.push((other, endpoint));
        }
        Ok(Standby {
            pins,
            endpoint,
            placement: route.placement,
            others,
        })
    }

    fn profile(
        &self,
        dir: &File,
        route: &RouteConfig,
        distinct: &mut RoleSet,
    ) -> Result<(PinnedRelay, Option<Endpoint>)> {
        let read = |name: &str| bytes(&open_file(dir, name)?);
        let addr: SocketAddrV4 = route.standby.parse().map_err(|_| Error::Configuration)?;
        if addr.to_string() != route.standby || !Endpoint::standby_address(addr) {
            return Err(Error::Configuration);
        }
        let root = read("standby-ca.der")?;
        let cert = read("peer.der")?;
        let leaf = read("standby.der")?;
        let key = Zeroizing::new(read("peer.key")?);
        let mut roles = RoleSet::new(self.valid);
        // An inactive window disables just this candidate. Still check
        // all three roles and uniqueness across *every* profile. Never
        // manufacture a valid window or hand disabled material to a dialer.
        let label = format!("{}.peer", route.peer_id);
        let mut active = true;
        for (data, purpose) in [
            (&root, Purpose::Root),
            (&cert, Purpose::Client(&label)),
            (&leaf, Purpose::Server),
        ] {
            match roles.include(data, purpose) {
                Ok(()) => (),
                Err(Error::Credentials) => active = false,
                Err(e) => return Err(e),
            }
        }
        for cert in [&root, &cert, &leaf] {
            distinct.distinct(cert)?;
        }
        let endpoint = if active {
            let identity = Self::tls(root, cert, key, roles.valid)?;
            Some(Endpoint::standby(addr, identity, leaf)?)
        } else {
            // Even quarantined files must match their local private key.
            Self::key_pair(CertificateDer::from(cert), &key)?;
            None
        };
        let pins = PinnedRelay {
            relay_id: route.relay_id,
            instance_id: route.instance_id,
            peer_id: route.peer_id,
            endpoint: addr,
        };
        Ok((pins, endpoint))
    }

    fn key_pair(cert: CertificateDer<'static>, key: &[u8]) -> Result<rustls::sign::CertifiedKey> {
        let signing = rustls::crypto::aws_lc_rs::sign::any_supported_type(
            &PrivatePkcs8KeyDer::from(key).into(),
        )
        .map_err(|_| Error::Configuration)?;
        let identity = rustls::sign::CertifiedKey::new(vec![cert], signing);
        identity.keys_match().map_err(|_| Error::Configuration)?;
        Ok(identity)
    }

    fn tls(
        root: Vec<u8>,
        cert: Vec<u8>,
        key: Zeroizing<Vec<u8>>,
        valid: Lifetime,
    ) -> Result<Identity> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(root))
            .map_err(|_| Error::Configuration)?;
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let cert = CertificateDer::from(cert);
        let verifier =
            WebPkiClientVerifier::builder_with_provider(Arc::new(roots.clone()), provider.clone())
                .build()
                .map_err(|_| Error::Configuration)?;
        verifier
            .verify_client_cert(&cert, &[], UnixTime::now())
            .map_err(|_| Error::Configuration)?;
        let identity = Self::key_pair(cert, &key)?;
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Configuration)?
            .with_root_certificates(roots)
            .with_client_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(identity)));
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Identity {
            config: Arc::new(config),
            valid,
        })
    }

    pub fn binding(&self) -> Result<Binding> {
        let stored: Stored = object(&self.read(BINDING)?)?;
        if stored.installation_id != self.installation {
            return Err(Error::Configuration);
        }
        stored.binding.try_into().map_err(|_| Error::Configuration)
    }

    /// Publish complete metadata once. Never overwrite an earlier binding.
    fn publish(&self, name: &str, bytes: &[u8]) -> Result<()> {
        let temp = format!(".{}.new", Uuid::new_v4());
        let mut file: File = fs::openat(
            &self.dir,
            temp.as_str(),
            OFlags::WRONLY | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::RUSR | Mode::WUSR,
        )
        .map_err(|_| Error::Storage)?
        .into();
        let result = file
            .write_all(bytes)
            .and_then(|_| file.sync_all())
            .and_then(|_| {
                fs::renameat_with(
                    &self.dir,
                    temp.as_str(),
                    &self.dir,
                    name,
                    RenameFlags::NOREPLACE,
                )
                .map_err(Into::into)
            });
        if result.is_err() {
            let _ = fs::unlinkat(&self.dir, temp.as_str(), AtFlags::empty());
            return Err(Error::Storage);
        }
        self.dir.sync_all().map_err(|_| Error::Storage)
    }

    pub fn store(&self, binding: Binding) -> Result<()> {
        let data = Stored {
            installation_id: self.installation,
            binding: binding.try_into().map_err(|_| Error::Storage)?,
        };
        self.publish(
            BINDING,
            &serde_json::to_vec(&data).map_err(|_| Error::Storage)?,
        )
    }

    pub fn retire(&self) -> Result<()> {
        self.publish(RETIRED, b"revoked\n")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn duplicate_keys_in_nested_maps_cannot_be_silently_replaced() {
        let raw = br#"{"items":[{"name":1,"\u006eame":2}]}"#;
        assert!(object::<serde_json::Value>(raw).is_err());
        assert!(object::<serde_json::Value>(br#"{"items":[{"name":1},{"name":2}]}"#).is_ok());
    }
}
