//! Foreground loopback Agent with optional outbound mTLS standby.
//! No inbound sockets, forwarding, terminal or file transport.
mod config;
mod driver;
pub use driver::{Notice, pair, run, run_with_options};
mod transport;
mod validity;

use thiserror::Error;

/// Boundaries are explicit so callers can distinguish terminal and transient errors
/// without printing untrusted text, transport diagnostics or certificate details.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum Error {
    /// Non-private configuration, unavailable credential or malformed metadata.
    #[error("invalid or unavailable private local configuration")]
    Configuration,
    /// Concurrent startup would invalidate the first connection.
    #[error("this local installation is already in use")]
    InUse,
    /// Binding metadata could not be committed safely.
    #[error("local binding state could not be saved. Verify the device in Server")]
    Storage,
    /// Revoked, already bound or missing a confirmed binding.
    #[error("this installation cannot perform the requested operation")]
    State,
    /// The TLS handshake did not establish the configured identities.
    #[error("local Server identity or TLS handshake could not be verified")]
    Tls,
    /// An absolute or monotonic credential bound was reached.
    #[error("local identity expired or is not yet active")]
    Credentials,
    /// A transient loopback connection problem.
    #[error("the local control connection ended")]
    Disconnected,
    /// A bounded operation expired.
    #[error("operation expired")]
    Timeout,
    /// Malformed frame, uncorrelated reply or unexpected direction.
    #[error("invalid local Agent V1 exchange")]
    Protocol,
    /// Account consent or an existing binding is required.
    #[error("Server refused this installation")]
    Refused,
    /// Explicit revocation.
    #[error("this installation was revoked")]
    Revoked,
    /// Actual host sampling is available on Linux.
    #[error("host measurements require Linux")]
    Unsupported,
    /// Unable to safely display a short-lived comparison code.
    #[error("a private operator terminal or explicit operator pipe is required")]
    Operator,
}
type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
#[path = "../lab/issuer.rs"]
mod issuer;
#[cfg(test)]
mod tests;
