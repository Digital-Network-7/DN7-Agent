//! Generates disposable material only. No production login or CA files are read.
use rcgen::{
    BasicConstraints, CertificateParams, CertifiedIssuer, DnType, ExtendedKeyUsagePurpose, IsCa,
    KeyPair, KeyUsagePurpose,
};
use std::{
    fs::{DirBuilder, OpenOptions},
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;
use zeroize::Zeroizing;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

fn directory(path: &Path) -> Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    Ok(())
}

fn write(dir: &Path, name: &str, data: &[u8]) -> Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(dir.join(name))?;
    file.write_all(data)?;
    file.sync_all()?;
    Ok(())
}

fn params(label: &str, server: bool) -> Result<CertificateParams> {
    let mut p = CertificateParams::new(if server {
        vec!["127.0.0.1".to_owned()]
    } else {
        vec![]
    })?;
    let now = SystemTime::now();
    p.not_before = (now - Duration::from_secs(60)).into();
    p.not_after = (now + Duration::from_secs(6 * 3600)).into();
    p.distinguished_name.push(DnType::CommonName, label);
    Ok(p)
}

fn issue(
    ca: &CertifiedIssuer<'_, KeyPair>,
    dir: &Path,
    role: &str,
    installation: Option<Uuid>,
) -> Result<Vec<u8>> {
    let label = installation.map_or_else(
        || "DN7 local Server".to_owned(),
        |id| format!("{id}.{role}"),
    );
    let mut p = params(&label, installation.is_none())?;
    p.key_usages.push(KeyUsagePurpose::DigitalSignature);
    p.extended_key_usages.push(if installation.is_none() {
        ExtendedKeyUsagePurpose::ServerAuth
    } else {
        ExtendedKeyUsagePurpose::ClientAuth
    });
    let key = KeyPair::generate()?;
    let cert = p.signed_by(&key, ca)?;
    write(dir, &format!("{role}.der"), cert.der())?;
    let secret = Zeroizing::new(key.serialize_der());
    write(dir, &format!("{role}.key"), &secret)?;
    Ok(cert.der().to_vec())
}

pub fn provision(base: &Path, second: bool) -> Result<()> {
    let deadline = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs()
        + 6 * 3600;
    directory(base)?;
    let server = base.join("server");
    directory(&server)?;
    let mut p = params("DN7 temporary Agent CA", false)?;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages.push(KeyUsagePurpose::KeyCertSign);
    let ca = CertifiedIssuer::self_signed(p, KeyPair::generate()?)?;
    write(&server, "agent-ca.der", ca.der())?;
    issue(&ca, &server, "server", None)?;
    let mut installations = Vec::new();
    for name in ["agent", "agent2"]
        .into_iter()
        .take(if second { 2 } else { 1 })
    {
        let agent = base.join(name);
        directory(&agent)?;
        let id = Uuid::new_v4();
        installations.push(id.to_string());
        write(&agent, "agent-ca.der", ca.der())?;
        for role in ["enrollment", "control"] {
            let cert = issue(&ca, &agent, role, Some(id))?;
            write(&server, &format!("{id}.{role}.der"), &cert)?;
        }
        let config =
            serde_json::json!({"installation_id":id.to_string(),"expires_unix_s":deadline});
        write(&agent, "local.json", &serde_json::to_vec(&config)?)?;
    }
    let config = serde_json::json!({"listen":"127.0.0.1:18444","installations":installations});
    write(&server, "agent.json", &serde_json::to_vec(&config)?)?;
    Ok(())
}
