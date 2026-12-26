//! Independent role and lifetime bounds. Rustls still verifies the chain,
//! signature, expected name and proof of possession at the live handshake.
use super::{Error, Result};
use dn7_policy::{
    identity::{self, Role},
    lifetime::{InvalidTime, Window, unix_seconds},
};
use std::{
    collections::HashSet,
    future::poll_fn,
    task::Poll,
    time::{Duration, Instant, SystemTime},
};
use tokio::time::sleep_until;
use x509_parser::prelude::X509Certificate;

#[derive(Clone, Copy)]
pub(super) struct Lifetime(Window);

impl Lifetime {
    pub fn deadline(self) -> Instant {
        self.0.deadline()
    }
    pub fn local(end: SystemTime) -> Result<Self> {
        let range = Self::new(SystemTime::UNIX_EPOCH, end)?;
        if range.deadline().saturating_duration_since(Instant::now())
            > Duration::from_secs(6 * 3600)
        {
            return Err(Error::Configuration);
        }
        Ok(range)
    }
    fn new(start: SystemTime, end: SystemTime) -> Result<Self> {
        Window::at(start, end, Instant::now(), SystemTime::now())
            .map(Self)
            .map_err(|e| match e {
                InvalidTime::Inactive => Error::Credentials,
                InvalidTime::Overflow => Error::Configuration,
            })
    }
    pub fn intersect(self, other: Self) -> Self {
        Self(self.0.intersect(other.0))
    }
    fn contains(self, now: Instant, wall: SystemTime) -> bool {
        self.0.contains(now, wall)
    }
    pub fn live(self) -> bool {
        self.contains(Instant::now(), SystemTime::now())
    }
    /// A clock jump cannot extend a lease. Check before every resumption and
    /// during otherwise idle network waits, including a blocked socket write.
    pub async fn during<T>(self, task: impl Future<Output = Result<T>>) -> Result<T> {
        tokio::pin!(task);
        loop {
            let check = (Instant::now() + Duration::from_secs(1)).min(self.deadline());
            tokio::select! {
                biased;
                _=sleep_until(check.into())=>{
                    if !self.live(){return Err(Error::Credentials)}
                }
                value=poll_fn(|cx|{
                    if !self.live(){return Poll::Ready(Err(Error::Credentials))}
                    task.as_mut().poll(cx)
                })=>return value,
            }
        }
    }
}

fn date(seconds: i64) -> Result<SystemTime> {
    let seconds = u64::try_from(seconds).map_err(|_| Error::Configuration)?;
    unix_seconds(seconds).map_err(|_| Error::Configuration)
}

fn parse(bytes: &[u8]) -> Result<X509Certificate<'_>> {
    identity::parse(bytes).ok_or(Error::Configuration)
}

pub(super) enum Purpose<'a> {
    Root,
    Client(&'a str),
    Server,
}

fn validate(cert: &X509Certificate<'_>, role: Purpose<'_>) -> Result<Lifetime> {
    let expected = match role {
        Purpose::Client(label) if identity::has_label(cert, label) => Role::Client,
        Purpose::Client(_) => return Err(Error::Configuration),
        Purpose::Root => Role::Root,
        Purpose::Server => Role::Server,
    };
    if !identity::has_role(cert, expected) {
        return Err(Error::Configuration);
    }
    let validity = cert.validity();
    if validity.not_before >= validity.not_after {
        return Err(Error::Configuration);
    }
    Lifetime::new(
        date(validity.not_before.timestamp())?,
        date(validity.not_after.timestamp())?,
    )
}

pub(super) fn server(bytes: &[u8]) -> Result<Lifetime> {
    validate(&parse(bytes)?, Purpose::Server)
}

/// Track public key bits, independently of certificate serial, labels, dates
/// and PKCS#8 encoding. Never inspect another role's private key.
pub(super) struct RoleSet {
    keys: HashSet<Vec<u8>>,
    pub valid: Lifetime,
}
impl RoleSet {
    pub fn new(valid: Lifetime) -> Self {
        Self {
            valid,
            keys: HashSet::new(),
        }
    }
    fn add<'a>(&mut self, bytes: &'a [u8]) -> Result<X509Certificate<'a>> {
        let cert = parse(bytes)?;
        let bits = &cert.public_key().subject_public_key;
        if bits.unused_bits != 0 || bits.data.is_empty() || !self.keys.insert(bits.data.to_vec()) {
            return Err(Error::Configuration);
        }
        Ok(cert)
    }
    pub fn distinct(&mut self, bytes: &[u8]) -> Result<()> {
        self.add(bytes)?;
        Ok(())
    }
    pub fn include(&mut self, bytes: &[u8], usage: Purpose<'_>) -> Result<()> {
        let cert = self.add(bytes)?;
        self.valid = self.valid.intersect(validate(&cert, usage)?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rcgen::{CertificateParams, KeyPair};

    #[test]
    fn different_certificates_with_one_key_are_still_one_role() {
        let issuer = KeyPair::generate().unwrap();
        let issue = |name: &str| {
            CertificateParams::new(vec![name.to_owned()])
                .unwrap()
                .self_signed(&issuer)
                .unwrap()
        };
        let a = issue("a.invalid");
        let b = issue("b.invalid");
        assert_ne!(a.der(), b.der());
        let mut roles =
            RoleSet::new(Lifetime::local(SystemTime::now() + Duration::from_secs(30)).unwrap());
        roles.distinct(a.der()).unwrap();
        assert!(matches!(roles.distinct(b.der()), Err(Error::Configuration)));
    }

    #[tokio::test]
    async fn both_clocks_bound_identity_and_preempt_blocked_io() {
        let now = Instant::now();
        let wall = SystemTime::now();
        let local = Lifetime::local(wall + Duration::from_secs(60)).unwrap();
        let certificate = Lifetime::new(
            wall - Duration::from_secs(30),
            wall + Duration::from_secs(30),
        )
        .unwrap();
        let valid = local.intersect(certificate);
        assert_eq!(valid.deadline(), certificate.deadline());
        assert!(valid.contains(now, wall));
        assert!(!valid.contains(now, valid.0.end()));
        assert!(!valid.contains(now, valid.0.start() - Duration::from_secs(1)));
        assert!(!valid.contains(valid.deadline(), wall));
        let near = Lifetime(valid.0.cap(Instant::now() + Duration::from_millis(30)));
        assert_eq!(
            near.during(std::future::pending::<Result<()>>()).await,
            Err(Error::Credentials)
        );
        assert_eq!(
            near.during(async { panic!("expired identity polled") })
                .await,
            Err::<(), _>(Error::Credentials)
        );
    }
}
