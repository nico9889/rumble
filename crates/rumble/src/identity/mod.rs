//! Identity/certificate management (PLAN.md STEP 3): generating, storing, and managing multiple
//! self-signed client-identity certificates, plus read-only import from the official Mumble client.
//!
//! No UI here yet — same backend-first pattern STEP 2 used for `net`/`sound`/`state` before STEP 4
//! added the first real screen. Wiring an identity picker into a connect flow is STEP 8/9's job.
//!
//! Mumble servers recognize a "registered user" by the fingerprint of the TLS client certificate
//! presented during the handshake — this module's `Identity` is exactly that certificate + its
//! private key, in DER form. `mumble_client::tls` deliberately does not plumb a client certificate
//! into the TLS layer (its own module doc: the identity cert is an application-level concept there,
//! not a TLS-level one — see `net::client_cert_tls` for how `rumble` wires one in anyway).

// This module's public API (generation/storage/import) has no caller yet — `net::bridge::
// ConnectParams::identity` is the one production wiring point so far, and it's only ever set from
// tests until STEP 8/9 add UI that can produce an `Identity`. Same shape as STEP 2's
// `NetworkBridge::disconnect`, just module-wide instead of one function since almost the entire
// module (and its `pub use` re-exports, otherwise flagged the same way since `rumble` is a binary
// crate with no external consumer to make `pub` alone sufficient) is in this position for now.
#![allow(dead_code, unused_imports)]

mod error;
mod generate;
mod mumble_compat;
mod pkcs12;
mod store;
mod summary;
#[cfg(test)]
mod test_support;

use std::fmt;

pub use error::IdentityError;
pub use generate::{CertificateSubject, generate_identity};
pub use mumble_compat::{find_official_backup, import_official_backup};
pub use store::{IdentityStore, MigratedIdentity, MigrationOutcome, StoredIdentity};
pub use summary::{bounded, format_local, CertificateSummary, UserCertificate};

/// A self-signed client-identity certificate and its private key (both DER-encoded), with a
/// user-facing label. See the module doc for what this is used for.
///
/// `Debug` is hand-implemented (not derived) to avoid ever printing `key_der`'s raw private-key
/// bytes into logs. `ZeroizeOnDrop` zeroizes `key_der` on drop instead of relying on plain `Drop`
/// (freed, not zeroed, memory) — `label`/`cert_der` are skipped, neither is sensitive (the
/// certificate is always presented in clear during the TLS handshake anyway).
#[derive(Clone, zeroize::ZeroizeOnDrop)]
pub struct Identity {
    #[zeroize(skip)]
    pub label: String,
    #[zeroize(skip)]
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl Identity {
    /// The (cert, key) pair as needed for TLS client-certificate authentication — see
    /// `net::client_cert_tls`.
    pub fn client_certificate(&self) -> ClientCertificate {
        ClientCertificate { cert_der: self.cert_der.clone(), key_der: self.key_der.clone() }
    }
}

impl fmt::Debug for Identity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identity")
            .field("label", &self.label)
            .field("cert_der_len", &self.cert_der.len())
            .field("key_der", &"<redacted>")
            .finish()
    }
}

/// The subset of an [`Identity`] `net::client_cert_tls` needs to present it as a TLS
/// client-authentication certificate. A separate type (rather than passing `Identity` itself) so
/// `net` doesn't need to depend on how identities are labeled, generated, or stored.
///
/// `Debug` is hand-implemented for the same reason as `Identity`'s; `ZeroizeOnDrop` for the same
/// reason too (`cert_der` skipped, `key_der` zeroized). `PartialEq` (an ordinary byte comparison, not
/// a secret-vs-attacker-input check, so no constant-time concern applies) so `net::bridge::
/// ConnectParams` — which embeds this — can derive it in turn, needed for `NetEvent::
/// CertificateUntrusted` to carry the retry parameters as plain data.
#[derive(Clone, PartialEq, zeroize::ZeroizeOnDrop)]
pub struct ClientCertificate {
    #[zeroize(skip)]
    pub cert_der: Vec<u8>,
    pub key_der: Vec<u8>,
}

impl fmt::Debug for ClientCertificate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClientCertificate")
            .field("cert_der_len", &self.cert_der.len())
            .field("key_der", &"<redacted>")
            .finish()
    }
}
