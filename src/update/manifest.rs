use super::*;
use ed25519_dalek::Signature;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    format: u8,
    product: String,
    channel: Channel,
    target: String,
    version: String,
    build: u64,
    agent_protocol: u8,
    route_protocol: u8,
    placement_protocol: u8,
    storage_format: u8,
    issued_at: UtcTimestamp,
    expires_at: UtcTimestamp,
    bytes: u64,
    sha256: String,
}

fn version(raw: &str) -> Result<[u16; 3]> {
    let mut parts = raw.split('.');
    let mut value = [0; 3];
    for item in &mut value {
        let part = parts.next().ok_or(Error::Compatibility)?;
        *item = part.parse().map_err(|_| Error::Compatibility)?;
        if part != item.to_string() {
            return Err(Error::Compatibility);
        }
    }
    if parts.next().is_some() {
        return Err(Error::Compatibility);
    }
    Ok(value)
}

impl Trust {
    fn signed(&self, raw: &[u8], signature: &[u8]) -> Result<()> {
        let signature = Signature::from_slice(signature).map_err(|_| Error::Signature)?;
        self.key
            .verify_strict(raw, &signature)
            .map_err(|_| Error::Signature)
    }

    // Recovery may authenticate a previously admitted release after expiry.
    // Every new admission additionally needs Reference::admission.
    pub(super) fn authenticate(&self, package: &[u8]) -> Result<Release> {
        if !(133..=MAX_PACKAGE_BYTES).contains(&package.len()) {
            return Err(Error::Package);
        }
        let (length, rest) = package.split_first_chunk::<4>().ok_or(Error::Package)?;
        let n = u32::from_be_bytes(*length) as usize;
        if !(1..=MAX_MANIFEST).contains(&n) || rest.len() <= n + 128 {
            return Err(Error::Package);
        }
        let (raw, rest) = rest.split_at(n);
        let (signature, rest) = rest.split_at(64);
        let (image_signature, image) = rest.split_at(64);
        if raw.first() != Some(&b'{') || image.len() > MAX_IMAGE {
            return Err(Error::Package);
        }
        let mut message = b"DN7-Agent manifest V1\0".to_vec();
        message.extend_from_slice(raw);
        self.signed(&message, signature)?;
        let m: Manifest = serde_json::from_slice(raw).map_err(|_| Error::Package)?;
        let arch = std::env::consts::ARCH;
        if m.format != 1
            || m.product != env!("CARGO_PKG_NAME")
            || m.channel != self.channel
            || m.build == 0
            || m.target != format!("{arch}-unknown-linux-musl")
            || (
                m.agent_protocol,
                m.route_protocol,
                m.placement_protocol,
                m.storage_format,
            ) != (1, 1, 1, 1)
        {
            return Err(Error::Compatibility);
        }
        let version = version(&m.version)?;
        let valid_for = m.expires_at.unix_millis() - m.issued_at.unix_millis();
        if !(1..=31 * 86_400_000).contains(&valid_for) {
            return Err(Error::Time);
        }
        if m.bytes != image.len() as u64 {
            return Err(Error::Image);
        }
        let digest = Sha256::digest(raw);
        let image_digest = Sha256::digest(image);
        let mut message = b"DN7-Agent image V1\0".to_vec();
        message.extend_from_slice(&digest);
        message.extend_from_slice(&m.bytes.to_be_bytes());
        message.extend_from_slice(&image_digest);
        self.signed(&message, image_signature)?;
        let hex: String = image_digest.iter().map(|b| format!("{b:02x}")).collect();
        if m.sha256 != hex || !elf::compatible(image, arch) {
            return Err(Error::Image);
        }
        Ok(Release {
            version,
            build: m.build,
            channel: m.channel,
            digest: digest.into(),
            length: image.len(),
            issued: m.issued_at,
            expires: m.expires_at,
        })
    }
}
