use super::{Error, Result, transport::Role};
use dn7_agent::coordinator::Binding;
use dn7_protocol::agent::v1 as wire;
use dn7_types::RequestId;
use rustix::fs::{self, AtFlags, Mode, OFlags, RenameFlags};
use rustls::{
    ClientConfig, RootCertStore,
    pki_types::{CertificateDer, PrivatePkcs8KeyDer},
};
use serde::{Deserialize, Serialize};
use std::{
    fs::File,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
    sync::Arc,
    time::{Duration, Instant, SystemTime},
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

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    installation_id: RequestId,
    binding: wire::Binding,
}

pub(super) struct Local {
    dir: File,
    _lock: File,
    installation: RequestId,
    pub deadline: Instant,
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

impl Local {
    pub fn open(path: &Path, role: Role) -> Result<Self> {
        let dir: File = fs::open(path, READ | OFlags::DIRECTORY, Mode::empty())
            .map_err(|_| Error::Configuration)?
            .into();
        owned(&dir, true)?;
        for forbidden in ["server.key", "agent.json", "agent-ca.key"] {
            if exists(&dir, forbidden)? {
                return Err(Error::Configuration);
            }
        }
        let lock = open_file(&dir, "local.json")?;
        lock.try_lock().map_err(|_| Error::InUse)?;
        let config: Config =
            serde_json::from_slice(&bytes(&lock)?).map_err(|_| Error::Configuration)?;
        if exists(&dir, RETIRED)? {
            return Err(Error::Revoked);
        }
        if exists(&dir, BINDING)? != (role == Role::Control) {
            return Err(Error::State);
        }
        let now = Instant::now();
        let remaining = SystemTime::UNIX_EPOCH
            .checked_add(Duration::from_secs(config.expires_unix_s))
            .ok_or(Error::Configuration)?
            .duration_since(SystemTime::now())
            .map_err(|_| Error::Timeout)?;
        if remaining.is_zero() || remaining > Duration::from_secs(6 * 3600) {
            return Err(Error::Configuration);
        }
        Ok(Self {
            deadline: now + remaining,
            dir,
            _lock: lock,
            installation: config.installation_id,
        })
    }

    fn read(&self, name: &str) -> Result<Vec<u8>> {
        bytes(&open_file(&self.dir, name)?)
    }

    pub fn identity(&self, role: Role) -> Result<Arc<ClientConfig>> {
        let mut roots = RootCertStore::empty();
        roots
            .add(CertificateDer::from(self.read("agent-ca.der")?))
            .map_err(|_| Error::Configuration)?;
        let cert = self.read(&format!("{}.der", role.name()))?;
        let other = if role == Role::Control {
            "enrollment.der"
        } else {
            "control.der"
        };
        if self.read(other)? == cert {
            return Err(Error::Configuration);
        }
        let key = Zeroizing::new(self.read(&format!("{}.key", role.name()))?);
        let provider = rustls::crypto::aws_lc_rs::default_provider();
        let signing = rustls::crypto::aws_lc_rs::sign::any_supported_type(
            &PrivatePkcs8KeyDer::from(key.as_slice()).into(),
        )
        .map_err(|_| Error::Configuration)?;
        let identity = rustls::sign::CertifiedKey::new(vec![CertificateDer::from(cert)], signing);
        identity.keys_match().map_err(|_| Error::Configuration)?;
        let mut config = ClientConfig::builder_with_provider(Arc::new(provider))
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(|_| Error::Configuration)?
            .with_root_certificates(roots)
            .with_client_cert_resolver(Arc::new(rustls::sign::SingleCertAndKey::from(identity)));
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        config.resumption = rustls::client::Resumption::disabled();
        Ok(Arc::new(config))
    }

    pub fn binding(&self) -> Result<Binding> {
        let stored: Stored =
            serde_json::from_slice(&self.read(BINDING)?).map_err(|_| Error::Configuration)?;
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
