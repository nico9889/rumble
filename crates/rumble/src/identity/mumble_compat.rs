//! Read-only import of an identity from the official Mumble (Qt) client.
//!
//! The official client's *normal* identity storage is not a file at all — it's a PKCS#12 blob
//! embedded in its `QSettings` (an INI file on Linux, the registry on Windows, a plist on macOS: three
//! different mechanisms, not "a folder"). STEP 3's design discussion scoped this down to the one path
//! that actually is a plain file on every platform: `MumbleAutomaticCertificateBackup.p12`, written by
//! `mumble/src/mumble/main.cpp` next to the user's Documents folder (`QStandardPaths::
//! DocumentsLocation`) as a backup whenever the client had to generate or import a certificate. This
//! module only ever *reads* that file (`std::fs::read`, no write/remove capability exists here at
//! all — see `pkcs12.rs`'s module doc) and, on explicit user action, saves a **copy** into rumble's
//! own [`super::IdentityStore`]. The original file is never modified.

use std::path::PathBuf;

use super::error::IdentityError;
use super::pkcs12;
use super::{Identity, IdentityStore};

/// The filename the official client writes its backup identity under — see the module doc.
const BACKUP_FILE_NAME: &str = "MumbleAutomaticCertificateBackup.p12";

/// Looks for the official client's backup identity file in its default location (the user's
/// Documents folder). Returns `None` if there's no Documents folder for this user, or no such file in
/// it — both are ordinary "nothing to import" outcomes, not errors: most working Mumble installs keep
/// their identity in `QSettings` only and never write this file at all (see the module doc).
pub fn find_official_backup() -> Option<PathBuf> {
    let candidate = directories::UserDirs::new()?.document_dir()?.join(BACKUP_FILE_NAME);
    candidate.is_file().then_some(candidate)
}

/// Reads (never writes) `path` — expected to be what [`find_official_backup`] returned, though any
/// PKCS#12 file works — and saves a copy of the identity it contains into `store`.
///
/// `password` is tried as-is; the official client's own default is an empty password
/// (`CertWizard::exportCert`'s `PKCS12_create(SSL_STRING(""), ...)`), so callers with no reason to
/// think otherwise should pass `""` first.
///
/// Bugfix (user-reported: an imported identity showed a meaningless numeric/file-derived label):
/// `default_label` is only a *fallback*, used when the certificate itself has no Subject Common Name
/// — [`common_name_of`] is tried first and, if present, always wins (even the generic "Mumble User"
/// fallback [`super::generate::generate_identity`] uses for a blank one, per explicit product
/// decision — a CN the user can recognize beats a label they can't). Every caller benefits from this
/// automatically, without needing its own CN-reading logic.
pub fn import_official_backup(store: &IdentityStore, path: &std::path::Path, password: &str, default_label: &str) -> Result<Identity, IdentityError> {
    let bytes = std::fs::read(path)?;
    let (cert_der, key_der) = pkcs12::read(&bytes, password)?;
    let label = common_name_of(&cert_der).unwrap_or_else(|| default_label.to_string());
    let identity = Identity { label, cert_der, key_der };
    store.save(&identity)?;
    Ok(identity)
}

/// The certificate's Subject Common Name, if it has one — `None` for a cert with no CN attribute at
/// all (or one that isn't valid UTF-8), never for a merely-generic one; the caller decides what "no
/// CN" falls back to. Real-world imported certs may carry other Subject RDN components (O, OU, C, …)
/// besides CN, unlike the certs this app itself generates (CN-only) — `x509_parser::X509Name::
/// iter_common_name` reads just the CN attribute regardless of what else is present, rather than
/// assuming (as a naive "strip a `CN=` prefix off the whole subject string" approach would) that CN is
/// the *only* RDN.
fn common_name_of(cert_der: &[u8]) -> Option<String> {
    let (_, cert) = x509_parser::parse_x509_certificate(cert_der).ok()?;
    let common_name = cert.subject().iter_common_name().next()?.as_str().ok()?.to_string();
    Some(common_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Real `.p12` files produced by the actual `openssl` CLI (RSA 2048, self-signed, empty
    // password), not round-tripped through our own writer — this is what proves `pkcs12::read`
    // actually interoperates with the encryption schemes a real OpenSSL-linked Mumble client would
    // produce, in both the legacy and modern default configurations (see
    // `rumble/planning/STEP_3_identity_and_certificates.md` for how these were generated).
    const BACKUP_LEGACY: &[u8] = include_bytes!("../../tests/fixtures/mumble_backup_legacy.p12");
    const BACKUP_MODERN: &[u8] = include_bytes!("../../tests/fixtures/mumble_backup_modern.p12");

    use crate::identity::test_support::TestDir;

    /// A `TestDir` holding a `backup` file plus an already-created `identities/` store directory,
    /// mirroring what a real per-user environment looks like (Documents folder + app-data dir).
    struct TestEnv {
        dir: TestDir,
        backup_path: PathBuf,
        store: IdentityStore,
    }

    fn test_env(backup_contents: &[u8]) -> TestEnv {
        let dir = TestDir::new("mumble-compat");
        let backup_path = dir.path().join(BACKUP_FILE_NAME);
        std::fs::write(&backup_path, backup_contents).unwrap();
        let identities_dir = dir.path().join("identities");
        std::fs::create_dir_all(&identities_dir).unwrap();
        TestEnv { dir, backup_path, store: IdentityStore::at(identities_dir) }
    }

    #[test]
    fn imports_a_legacy_openssl_pkcs12_backup() {
        let env = test_env(BACKUP_LEGACY);

        let identity = import_official_backup(&env.store, &env.backup_path, "", "imported").unwrap();

        assert!(!identity.cert_der.is_empty());
        assert!(!identity.key_der.is_empty());
        assert_eq!(env.store.list().unwrap().len(), 1);
    }

    #[test]
    fn imports_a_modern_openssl_pkcs12_backup() {
        let env = test_env(BACKUP_MODERN);

        let identity = import_official_backup(&env.store, &env.backup_path, "", "imported").unwrap();

        assert!(!identity.cert_der.is_empty());
        assert!(!identity.key_der.is_empty());
    }

    /// Bugfix: the imported identity's label must come from the certificate's own Subject CN
    /// ("rumble-test-identity", both fixtures' real subject) rather than the caller-supplied
    /// `default_label` ("imported") — proves the CN actually wins, not just that it's read correctly.
    #[test]
    fn import_uses_the_certificates_common_name_as_the_label_instead_of_the_default() {
        let env = test_env(BACKUP_LEGACY);

        let identity = import_official_backup(&env.store, &env.backup_path, "", "imported").unwrap();

        assert_eq!(identity.label, "rumble-test-identity");
    }

    #[test]
    fn does_not_modify_the_original_file() {
        let env = test_env(BACKUP_LEGACY);

        import_official_backup(&env.store, &env.backup_path, "", "imported").unwrap();

        assert_eq!(std::fs::read(&env.backup_path).unwrap(), BACKUP_LEGACY);
    }

    #[test]
    fn wrong_password_is_rejected() {
        let env = test_env(BACKUP_LEGACY);

        assert!(import_official_backup(&env.store, &env.backup_path, "wrong", "imported").is_err());
    }

    #[test]
    fn find_official_backup_is_none_when_the_file_does_not_exist() {
        // Exercises the "nothing to import" path against whatever this test-runner's real Documents
        // folder is (never written to) — a fresh CI/dev environment has no
        // `MumbleAutomaticCertificateBackup.p12` there. Not exhaustive (can't force "no Documents
        // folder at all" portably), but covers the common case cheaply.
        if let Some(docs) = directories::UserDirs::new().and_then(|d| d.document_dir().map(|p| p.to_path_buf())) {
            assert_eq!(docs.join(BACKUP_FILE_NAME).is_file(), find_official_backup().is_some());
        }
    }
}
