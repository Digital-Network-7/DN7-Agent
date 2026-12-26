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
    issue_as(ca, dir, role, role, installation)
}

fn issue_as(
    ca: &CertifiedIssuer<'_, KeyPair>,
    dir: &Path,
    file: &str,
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
    write(dir, &format!("{file}.der"), cert.der())?;
    let secret = Zeroizing::new(key.serialize_der());
    write(dir, &format!("{file}.key"), &secret)?;
    Ok(cert.der().to_vec())
}

fn authority(label: &str) -> Result<CertifiedIssuer<'static, KeyPair>> {
    let mut p = params(label, false)?;
    p.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
    p.key_usages.push(KeyUsagePurpose::KeyCertSign);
    Ok(CertifiedIssuer::self_signed(p, KeyPair::generate()?)?)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Profile {
    Agent,
    Standby,
    Network,
}

pub fn provision(base: &Path, second: bool, profile: Profile) -> Result<()> {
    let deadline = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_secs()
        + 6 * 3600;
    directory(base)?;
    let server = base.join("server");
    directory(&server)?;
    let ca = authority("DN7 temporary Agent CA")?;
    let mut identities = Vec::new();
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
        identities.push((agent.clone(), id));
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
    if profile != Profile::Agent {
        provision_routes(base, &identities, profile)?;
    }
    Ok(())
}

fn provision_routes(
    base: &Path,
    agents: &[(std::path::PathBuf, Uuid)],
    profile: Profile,
) -> Result<()> {
    const CONTROL: &str = "127.0.0.1:18446";
    const STANDBY: &str = "127.0.0.1:17446";
    let server = base.join("server-routes");
    let relay = base.join("relay-routes");
    directory(&server)?;
    directory(&relay)?;
    let relay_id = Uuid::new_v4().to_string();
    let instance = Uuid::new_v4();
    let instance_id = instance.to_string();

    let control = authority("DN7 temporary Relay control CA")?;
    write(&server, "control-ca.der", control.der())?;
    write(&relay, "control-ca.der", control.der())?;
    let control_leaf = issue(&control, &server, "control", None)?;
    write(&relay, "control.der", &control_leaf)?;
    let cert = issue(&control, &relay, "instance", Some(instance))?;
    write(&server, "instance.der", &cert)?;

    let standby = authority("DN7 temporary standby CA")?;
    write(&relay, "standby-ca.der", standby.der())?;
    let cert = issue(&standby, &relay, "standby", None)?;
    let mut bindings = Vec::new();
    let mut peers = Vec::new();
    for (agent, installation) in agents {
        let peer = Uuid::new_v4();
        let peer_id = peer.to_string();
        let leaf = issue(&standby, agent, "peer", Some(peer))?;
        let filename = format!("{peer}.der");
        write(&relay, &filename, &leaf)?;
        write(agent, "standby-ca.der", standby.der())?;
        write(agent, "standby.der", &cert)?;
        let config = serde_json::json!({
            "relay_id": relay_id, "instance_id": instance_id,
            "peer_id": peer_id, "standby": STANDBY,
        });
        write(agent, "routes.json", &serde_json::to_vec(&config)?)?;
        bindings.push(
            serde_json::json!({"installation_id":installation.to_string(),"peer_id":peer_id}),
        );
        peers.push(serde_json::json!({"peer_id":peer_id,"certificate":filename}));
    }
    let mut server_config = serde_json::json!({
        "relay_id":relay_id, "instance_id":instance_id,
        "standby":STANDBY, "control":CONTROL, "peers":bindings,
    });
    let relay_config = serde_json::json!({
        "relay_id":relay_id, "instance_id":instance_id, "admin":"127.0.0.1:19092",
        "standby":STANDBY, "control":CONTROL, "max_standby":16, "peers":peers,
    });
    if profile == Profile::Network {
        const LINK: &str = "127.0.0.1:18448";
        let authority_dir = server.join("network");
        let receiver = base.join("relay-network");
        directory(&authority_dir)?;
        directory(&receiver)?;
        let ca = authority("DN7 temporary network control CA")?;
        write(&authority_dir, "control-ca.der", ca.der())?;
        write(&receiver, "control-ca.der", ca.der())?;
        let leaf = issue(&ca, &authority_dir, "control", None)?;
        write(&receiver, "control.der", &leaf)?;
        let client = issue_as(&ca, &receiver, "instance", "network", Some(instance))?;
        write(&authority_dir, "instance.der", &client)?;
        server_config["region"] = serde_json::json!("mainland");
        server_config["network_control"] = serde_json::json!(LINK);
        let cfg = serde_json::json!({
            "carrier":{"relay_id":relay_id,"instance_id":instance_id,"region":"mainland"},
            "control":LINK
        });
        write(&receiver, "network.json", &serde_json::to_vec(&cfg)?)?;
    }
    write(&server, "routes.json", &serde_json::to_vec(&server_config)?)?;
    write(&relay, "routes.json", &serde_json::to_vec(&relay_config)?)?;
    Ok(())
}
