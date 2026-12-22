//! Thin wrapper around `p12_keystore` translating to/from [`super::Identity`]'s plain DER fields.
//!
//! `write` is called only from `store.rs` (rumble's own native storage). `mumble_compat.rs`
//! deliberately imports only `read` from this module — never `write` — so that reading the official
//! Mumble client's backup file can never turn into a write, structurally, not just by convention.

use zeroize::Zeroizing;

use super::error::IdentityError;

/// STEP 3's design call (see `PLAN.md`/STEP 3 summary): rumble's own PKCS#12 files use an empty
/// password, same as the original Qt client's `CertWizard::exportCert` default
/// (`PKCS12_create(SSL_STRING(""), ...)`) — the file's confidentiality already rests on filesystem
/// permissions in the per-user app-data directory, same trust boundary the original client relies on.
/// Those permissions are set explicitly since review AR-06 (`crate::secure_fs`: 0600 files in a 0700
/// directory on Unix), not left to the umask.
pub(super) const EMPTY_PASSWORD: &str = "";

/// Packages a certificate + private key (both DER) into PKCS#12 bytes with a single alias, `label`.
pub(super) fn write(label: &str, cert_der: &[u8], key_der: &[u8]) -> Result<Zeroizing<Vec<u8>>, IdentityError> {
    let key = p12_keystore::PrivateKey::from_der(key_der)?;
    let cert = p12_keystore::Certificate::from_der(cert_der)?;
    let chain = p12_keystore::PrivateKeyChain::new(label, key, [cert]);

    let mut keystore = p12_keystore::KeyStore::new();
    keystore.add_entry(label, p12_keystore::KeyStoreEntry::PrivateKeyChain(chain));
    Ok(Zeroizing::new(keystore.writer(EMPTY_PASSWORD).write()?))
}

/// Parses PKCS#12 bytes and extracts the first private-key entry's certificate + key as DER.
/// `password` is tried as given — callers wanting the "try empty password first" convention (the
/// original client's default) pass `""` themselves; this function has no opinion on that policy.
pub(super) fn read(data: &[u8], password: &str) -> Result<(Vec<u8>, Zeroizing<Vec<u8>>), IdentityError> {
    let keystore = p12_keystore::KeyStore::from_pkcs12(data, password, p12_keystore::Pkcs12ImportPolicy::Strict)?;
    let (_alias, chain) = keystore.private_key_chain().ok_or(IdentityError::NoPrivateKeyInKeystore)?;
    let cert = chain.certs().first().ok_or(IdentityError::NoCertificateInKeystore)?;
    Ok((cert.as_der().to_vec(), Zeroizing::new(chain.key().as_der().to_vec())))
}

/// Parses PKCS#12 bytes and returns only the first private-key entry's certificate (DER), for the
/// identity lists (UX-36). `p12_keystore` has no certificate-only reader, so the key bag is decrypted
/// in memory as by [`read`]; it is not copied out and is dropped with the keystore.
pub(super) fn read_certificate(data: &[u8], password: &str) -> Result<Vec<u8>, IdentityError> {
    let policy = p12_keystore::Pkcs12ImportPolicy::Strict;
    let keystore = p12_keystore::KeyStore::from_pkcs12(data, password, policy)?;
    let (_alias, chain) = keystore
        .private_key_chain()
        .ok_or(IdentityError::NoPrivateKeyInKeystore)?;
    let cert = chain.certs().first();
    Ok(cert
        .ok_or(IdentityError::NoCertificateInKeystore)?
        .as_der()
        .to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::generate::{CertificateSubject, generate_identity};

    #[test]
    fn write_then_read_round_trips_cert_and_key() {
        let identity = generate_identity("round-trip", CertificateSubject::default()).unwrap();
        let bytes = write(&identity.label, &identity.cert_der, &identity.key_der).unwrap();

        let (cert_der, key_der) = read(&bytes, EMPTY_PASSWORD).unwrap();
        assert_eq!(cert_der, identity.cert_der);
        assert_eq!(*key_der, identity.key_der);
    }

    #[test]
    fn read_certificate_returns_the_certificate_alone() {
        let identity = generate_identity("cert-only", CertificateSubject::default()).unwrap();
        let bytes = write(&identity.label, &identity.cert_der, &identity.key_der).unwrap();

        let cert_der = read_certificate(&bytes, EMPTY_PASSWORD).unwrap();
        assert_eq!(cert_der, identity.cert_der);
        assert!(read_certificate(&bytes, "not the password").is_err());
    }

    #[test]
    fn read_rejects_wrong_password() {
        let identity = generate_identity("wrong-password", CertificateSubject::default()).unwrap();
        let bytes = write(&identity.label, &identity.cert_der, &identity.key_der).unwrap();

        assert!(read(&bytes, "not the password").is_err());
    }
}
