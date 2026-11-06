use super::{Identity, error::IdentityError};

/// What goes into the generated certificate itself — independent of `label`, which stays a
/// separate parameter: `label` is `rumble`'s own bookkeeping name (see `identity::store`'s doc —
/// it never round-trips through the certificate, it's reconstructed from the `.p12` filename), not
/// anything the original client's `CertWizard` had a notion of.
///
/// Both fields are genuinely optional, mirroring the original's own "Name"/"Email" wizard page
/// (`mumble/src/mumble/Cert.cpp`) — blank is a valid input for either.
#[derive(Default)]
pub struct CertificateSubject {
    /// Certificate Common Name (X509 `CN`). Falls back to `"Mumble User"` when `None` or blank
    /// (after trimming), matching the original's own default exactly
    /// (`SelfSignedCertificate.cpp:113-121`).
    pub common_name: Option<String>,
    /// Contact email. When non-blank after trimming, embedded as a `subjectAltName` of type email
    /// (`SanType::Rfc822Name`) — never part of the CN/subject DN, matching the original
    /// (`SelfSignedCertificate.cpp:143-148`). Omitted entirely when blank.
    pub email: Option<String>,
}

const DEFAULT_COMMON_NAME: &str = "Mumble User";

/// Generates a fresh self-signed identity certificate (ECDSA P-256, per the STEP 3 design
/// discussion — modern, fast, no compatibility concern: Mumble servers accept any valid X.509
/// certificate as a TLS client-auth credential regardless of its key algorithm, they only care
/// about the certificate's own fingerprint as the registered-user identifier).
///
/// Uses `rcgen::CertificateParams`'s own default validity window (1975-01-01 to 4096-01-01,
/// effectively "forever") rather than hand-picking a shorter one: unlike the original Qt client's
/// fixed 20-year window, Mumble never gates anything on certificate expiry, so there's no
/// behavioral reason to reproduce that specific choice.
pub fn generate_identity(label: &str, subject: CertificateSubject) -> Result<Identity, IdentityError> {
    let common_name = subject.common_name.as_deref().unwrap_or("").trim();
    let common_name = if common_name.is_empty() { DEFAULT_COMMON_NAME } else { common_name };

    let key_pair = rcgen::KeyPair::generate()?;
    let mut params = rcgen::CertificateParams::new(vec![])?;
    params.distinguished_name.push(rcgen::DnType::CommonName, common_name);

    let email = subject.email.as_deref().unwrap_or("").trim();
    if !email.is_empty() {
        validate_email(email)?;
        // `Ia5String::try_from` rejects non-ASCII input with `rcgen::Error`, already covered by
        // `IdentityError`'s existing `From<rcgen::Error>` impl.
        params.subject_alt_names.push(rcgen::SanType::Rfc822Name(email.try_into()?));
    }

    let cert = params.self_signed(&key_pair)?;

    Ok(Identity { label: label.to_string(), cert_der: cert.der().to_vec(), key_der: key_pair.serialize_der() })
}

/// Mirrors the original `CertWizard`'s email validation exactly (`Cert.cpp:230-246`):
/// `(^$)|((.+)@(.+))`, i.e. blank or two non-empty parts split by `@`. Callers already know `email`
/// is non-blank (trimmed) before calling this, so only the `@`-shape is checked here — kept as its
/// own function so the failure is a clear, specific error instead of an opaque `Ia5String`/rcgen one.
fn validate_email(email: &str) -> Result<(), IdentityError> {
    match email.split_once('@') {
        Some((local, domain)) if !local.is_empty() && !domain.is_empty() => Ok(()),
        _ => Err(IdentityError::InvalidEmail(email.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pulls the `CN=...` value out of a generated cert's subject DN via `p12_keystore::Certificate`
    /// (already used elsewhere in this module's tests as the DER well-formedness check) — its
    /// `subject()` is an x509-parser-formatted RDN string, e.g. `CN=Mumble User`.
    fn common_name_of(cert_der: &[u8]) -> String {
        let subject = p12_keystore::Certificate::from_der(cert_der).unwrap().subject().to_string();
        subject.strip_prefix("CN=").expect("subject DN must be a single CN RDN").to_string()
    }

    /// Whether the cert carries a `subjectAltName` extension with the given RFC822 (email) name.
    fn has_email_san(cert_der: &[u8], email: &str) -> bool {
        let (_, cert) = x509_parser::parse_x509_certificate(cert_der).unwrap();
        let Ok(Some(san)) = cert.subject_alternative_name() else { return false };
        san.value.general_names.iter().any(|name| matches!(name, x509_parser::extensions::GeneralName::RFC822Name(n) if *n == email))
    }

    #[test]
    fn generates_a_well_formed_certificate_and_key() {
        let identity = generate_identity("test-identity", CertificateSubject::default()).unwrap();

        // `p12_keystore`'s DER parsers double as a well-formedness check here: proves `cert_der` is
        // a valid X.509 certificate and `key_der` a valid PKCS#8 key, and specifically that the two
        // parse with the same crate `store.rs` uses to package them into a PKCS#12 file.
        p12_keystore::Certificate::from_der(&identity.cert_der).expect("cert_der must be a valid X.509 DER certificate");
        p12_keystore::PrivateKey::from_der(&identity.key_der).expect("key_der must be a valid PKCS#8 DER private key");
    }

    #[test]
    fn label_is_carried_through_unchanged() {
        let identity = generate_identity("Alice's Rumble Identity", CertificateSubject::default()).unwrap();
        assert_eq!(identity.label, "Alice's Rumble Identity");
    }

    #[test]
    fn two_generated_identities_have_different_keys() {
        let a = generate_identity("a", CertificateSubject::default()).unwrap();
        let b = generate_identity("b", CertificateSubject::default()).unwrap();
        assert_ne!(a.key_der, b.key_der);
        assert_ne!(a.cert_der, b.cert_der);
    }

    #[test]
    fn blank_common_name_defaults_to_mumble_user() {
        let identity = generate_identity("label", CertificateSubject::default()).unwrap();
        assert_eq!(common_name_of(&identity.cert_der), "Mumble User");

        let identity = generate_identity("label", CertificateSubject { common_name: Some("   ".to_string()), ..Default::default() }).unwrap();
        assert_eq!(common_name_of(&identity.cert_der), "Mumble User");
    }

    #[test]
    fn provided_common_name_ends_up_in_the_cert() {
        let subject = CertificateSubject { common_name: Some("Alice".to_string()), ..Default::default() };
        let identity = generate_identity("label", subject).unwrap();
        assert_eq!(common_name_of(&identity.cert_der), "Alice");
    }

    #[test]
    fn blank_email_produces_no_subject_alt_name() {
        let identity = generate_identity("label", CertificateSubject::default()).unwrap();
        let (_, cert) = x509_parser::parse_x509_certificate(&identity.cert_der).unwrap();
        assert!(cert.subject_alternative_name().unwrap().is_none());

        let subject = CertificateSubject { email: Some("   ".to_string()), ..Default::default() };
        let identity = generate_identity("label", subject).unwrap();
        let (_, cert) = x509_parser::parse_x509_certificate(&identity.cert_der).unwrap();
        assert!(cert.subject_alternative_name().unwrap().is_none());
    }

    #[test]
    fn valid_email_ends_up_as_a_subject_alt_name() {
        let subject = CertificateSubject { email: Some("alice@example.com".to_string()), ..Default::default() };
        let identity = generate_identity("label", subject).unwrap();
        assert!(has_email_san(&identity.cert_der, "alice@example.com"));
    }

    #[test]
    fn invalid_email_is_rejected_before_calling_rcgen() {
        let subject = CertificateSubject { email: Some("not-an-email".to_string()), ..Default::default() };
        let err = generate_identity("label", subject).unwrap_err();
        assert!(matches!(err, IdentityError::InvalidEmail(e) if e == "not-an-email"));
    }
}
