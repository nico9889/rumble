//! What the identity lists show about a saved identity (UX-36, STEP 9.11): the certificate's subject
//! Common Name and email, a short SHA-256 fingerprint, and the time the identity was added to rumble —
//! read once per [`super::IdentityStore::list`], never per render.
//!
//! The certificate bytes come from a file, so they are untrusted input: every field is optional, a
//! certificate that does not parse gives an empty [`CertificateSummary`], and every string shown is
//! cleaned of control characters and cut to [`MAX_SHOWN_CHARS`].

use std::path::Path;

use chrono::{DateTime, Local, Utc};
use mumble_client::tls::{CertificatePin, PinAlgorithm};
use rustls::pki_types::CertificateDer;
use x509_parser::certificate::X509Certificate;
use x509_parser::extensions::GeneralName;

/// The longest name or email the lists show, in characters; longer ones end in "…".
pub const MAX_SHOWN_CHARS: usize = 64;

/// How many bytes of the SHA-256 fingerprint the lists show (`BA:4B:1F:9C`): enough to tell apart two
/// certificates with the same name at a glance, not a security check.
const FINGERPRINT_PREFIX_BYTES: usize = 4;

/// The certificate fields the identity lists show. All `None` when the certificate could not be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CertificateSummary {
    /// The subject Common Name (what Mumble shows as the registered user's name), cleaned and bounded.
    pub common_name: Option<String>,
    /// The first `subjectAltName` email (rfc822Name), else the subject's `emailAddress`, cleaned and
    /// bounded.
    pub email: Option<String>,
    /// The first [`FINGERPRINT_PREFIX_BYTES`] bytes of the SHA-256 digest of the certificate DER, as
    /// colon-separated upper-case hex (`BA:4B:1F:9C`).
    pub fingerprint_prefix: Option<String>,
}

impl CertificateSummary {
    /// Reads the summary of a DER certificate. Never panics; a certificate that does not parse as X.509
    /// gives an empty summary (no fingerprint either: the digest of garbage would only look meaningful).
    pub fn from_der(cert_der: &[u8]) -> Self {
        let Ok((_, cert)) = x509_parser::parse_x509_certificate(cert_der) else {
            return Self::default();
        };
        Self {
            common_name: first_common_name(&cert)
                .map(|cn| bounded(&cn))
                .filter(|cn| !cn.is_empty()),
            email: first_email(&cert)
                .map(|email| bounded(&email))
                .filter(|email| !email.is_empty()),
            fingerprint_prefix: Some(fingerprint_prefix(cert_der)),
        }
    }
}

/// The certificate another user connected with, as the server passes it on. Shown for information: the server decides
/// what it is worth.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UserCertificate {
    pub common_name: Option<String>,
    pub email: Option<String>,
    /// The issuer's Common Name.
    pub issuer: Option<String>,
    pub valid_until: Option<DateTime<Utc>>,
    /// The start of the SHA-256 fingerprint. Present also when the certificate cannot be read.
    pub fingerprint_prefix: String,
}

impl UserCertificate {
    pub fn from_der(cert_der: &[u8]) -> Self {
        let CertificateSummary { common_name, email, .. } = CertificateSummary::from_der(cert_der);
        let (issuer, valid_until) = match x509_parser::parse_x509_certificate(cert_der) {
            Ok((_, cert)) => (
                cert.issuer().iter_common_name().next().and_then(|name| name.as_str().ok()).map(bounded).filter(|name| !name.is_empty()),
                DateTime::from_timestamp(cert.validity().not_after.timestamp(), 0),
            ),
            Err(_) => (None, None),
        };
        Self { common_name, email, issuer, valid_until, fingerprint_prefix: fingerprint_prefix(cert_der) }
    }
}

/// The certificate's subject Common Name, unbounded — `None` for a certificate without a CN attribute
/// (or with one that is not a string). Real-world certificates may carry other RDNs (O, OU, C, …);
/// only the CN is read.
pub(super) fn common_name_of(cert_der: &[u8]) -> Option<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der).ok()?;
    first_common_name(&cert)
}

fn first_common_name(cert: &X509Certificate<'_>) -> Option<String> {
    Some(
        cert.subject()
            .iter_common_name()
            .next()?
            .as_str()
            .ok()?
            .to_string(),
    )
}

/// The email Mumble's certificate wizard writes (a `subjectAltName` rfc822Name), or else the subject's
/// legacy `emailAddress` attribute that some other tools write.
fn first_email(cert: &X509Certificate<'_>) -> Option<String> {
    if let Ok(Some(san)) = cert.subject_alternative_name() {
        let email = san.value.general_names.iter().find_map(|name| match name {
            GeneralName::RFC822Name(email) => Some(email.to_string()),
            _ => None,
        });
        if email.is_some() {
            return email;
        }
    }
    Some(
        cert.subject()
            .iter_email()
            .next()?
            .as_str()
            .ok()?
            .to_string(),
    )
}

/// `BA:4B:1F:9C`: the first bytes of the certificate's SHA-256 fingerprint, the same digest the server
/// trust store pins (`net::trust_store`), so no hashing crate is added for it.
fn fingerprint_prefix(cert_der: &[u8]) -> String {
    let pin = CertificatePin::of(&CertificateDer::from(cert_der), PinAlgorithm::Sha256);
    pin.digest()
        .iter()
        .take(FINGERPRINT_PREFIX_BYTES)
        .map(|byte| format!("{byte:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// `text` without control characters (a name with a newline would break the row) and cut to
/// [`MAX_SHOWN_CHARS`] characters, the last one replaced by "…" when cut. Surrounding white space is
/// trimmed.
pub fn bounded(text: &str) -> String {
    let cleaned: String = text.chars().filter(|c| !c.is_control()).collect();
    let cleaned = cleaned.trim();
    if cleaned.chars().count() <= MAX_SHOWN_CHARS {
        return cleaned.to_string();
    }
    let mut cut: String = cleaned.chars().take(MAX_SHOWN_CHARS - 1).collect();
    cut.push('…');
    cut
}

/// When the identity stored at `path` was added to rumble: its file stem is `identity-<nanoseconds since
/// the Unix epoch>`, written by [`super::IdentityStore::save`] (kept by a Keychain migration, which only
/// changes the extension). `None` for a file named any other way.
///
/// Chosen over the certificate's notBefore: every certificate rumble generates has rcgen's default
/// notBefore (1975-01-01), so it would tell nothing apart; the stem is when the identity was generated
/// or imported here, for both kinds.
pub(super) fn added_at(path: &Path) -> Option<DateTime<Utc>> {
    let stem = path.file_stem()?.to_str()?;
    let nanos: i64 = stem.strip_prefix("identity-")?.parse().ok()?;
    (nanos > 0).then(|| DateTime::from_timestamp_nanos(nanos))
}

/// `added` as a local date and time, `YYYY-MM-DD HH:MM`, in the computer's time zone.
pub fn format_local(added: DateTime<Utc>) -> String {
    added
        .with_timezone(&Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::generate::{generate_identity, CertificateSubject};

    #[test]
    fn a_user_certificate_shows_its_issuer_and_expiry() {
        let identity = generate_identity("alice", CertificateSubject::default()).unwrap();
        let certificate = UserCertificate::from_der(&identity.cert_der);
        assert!(certificate.common_name.is_some());
        assert_eq!(certificate.issuer, certificate.common_name, "self-signed");
        assert!(certificate.valid_until.is_some());
    }

    #[test]
    fn an_unreadable_user_certificate_has_only_a_fingerprint() {
        let certificate = UserCertificate::from_der(&[0x30, 0xff]);
        assert!(!certificate.fingerprint_prefix.is_empty());
        assert_eq!(certificate, UserCertificate { fingerprint_prefix: certificate.fingerprint_prefix.clone(), ..Default::default() });
    }

    #[test]
    fn a_generated_identity_shows_its_name_email_and_fingerprint() {
        let subject = CertificateSubject {
            common_name: Some("Alice".into()),
            email: Some("alice@example.com".into()),
        };
        let identity = generate_identity("label", subject).unwrap();

        let summary = CertificateSummary::from_der(&identity.cert_der);

        assert_eq!(summary.common_name.as_deref(), Some("Alice"));
        assert_eq!(summary.email.as_deref(), Some("alice@example.com"));
        let pin = CertificatePin::of(
            &CertificateDer::from(identity.cert_der.as_slice()),
            PinAlgorithm::Sha256,
        );
        let expected = pin.digest()[..4]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        assert_eq!(
            summary.fingerprint_prefix.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(expected.len(), "BA:4B:1F:9C".len());
    }

    #[test]
    fn a_generated_identity_without_email_has_none() {
        let identity = generate_identity("label", CertificateSubject::default()).unwrap();
        let summary = CertificateSummary::from_der(&identity.cert_der);
        assert_eq!(summary.common_name.as_deref(), Some("Mumble User"));
        assert_eq!(summary.email, None);
    }

    #[test]
    fn a_certificate_without_common_name_has_no_name_but_a_fingerprint() {
        let key_pair = rcgen::KeyPair::generate().unwrap();
        let mut params = rcgen::CertificateParams::new(vec![]).unwrap();
        params.distinguished_name = rcgen::DistinguishedName::new();
        params
            .distinguished_name
            .push(rcgen::DnType::OrganizationName, "Example");
        let cert = params.self_signed(&key_pair).unwrap();

        let summary = CertificateSummary::from_der(cert.der());

        assert_eq!(summary.common_name, None);
        assert_eq!(summary.email, None);
        assert!(summary.fingerprint_prefix.is_some());
    }

    #[test]
    fn bytes_that_are_not_a_certificate_give_an_empty_summary() {
        assert_eq!(
            CertificateSummary::from_der(b"not a certificate"),
            CertificateSummary::default()
        );
        assert_eq!(
            CertificateSummary::from_der(&[]),
            CertificateSummary::default()
        );
    }

    #[test]
    fn a_very_long_common_name_is_cut_and_control_characters_dropped() {
        let long = "A".repeat(500);
        let subject = CertificateSubject {
            common_name: Some(format!("{long}\nB")),
            ..Default::default()
        };
        let identity = generate_identity("label", subject).unwrap();

        let name = CertificateSummary::from_der(&identity.cert_der)
            .common_name
            .unwrap();

        assert_eq!(name.chars().count(), MAX_SHOWN_CHARS);
        assert!(name.ends_with('…'));
        assert!(!name.contains('\n'));
        assert_eq!(bounded(" Bob\u{7}\r\n "), "Bob");
        assert_eq!(bounded("Ünïcödé"), "Ünïcödé");
    }

    #[test]
    fn the_added_time_comes_from_the_file_stem() {
        let added = added_at(Path::new("/x/identity-1797081588360110581.p12")).unwrap();
        assert_eq!(added.timestamp(), 1_797_081_588);
        assert_eq!(
            added.format("%Y-%m-%d %H:%M").to_string(),
            "2026-12-12 13:19"
        );
        assert_eq!(
            format_local(added),
            added
                .with_timezone(&Local)
                .format("%Y-%m-%d %H:%M")
                .to_string()
        );

        assert_eq!(
            added_at(Path::new("/x/identity-1797081588360110581.cert")),
            Some(added)
        );
        assert_eq!(added_at(Path::new("/x/my-cert.p12")), None);
        assert_eq!(added_at(Path::new("/x/identity-abc.p12")), None);
        assert_eq!(
            added_at(Path::new("/x/identity-99999999999999999999999.p12")),
            None,
            "beyond i64: no date, no panic"
        );
        assert_eq!(added_at(Path::new("/x/identity--5.p12")), None);
    }
}
