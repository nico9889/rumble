use std::fmt;

/// Errors from generating, storing, loading, or importing an [`super::Identity`]. Hand-rolled rather
/// than `thiserror` (no such dependency exists anywhere in this workspace or `librumble`).
#[derive(Debug)]
pub enum IdentityError {
    Io(std::io::Error),
    Generate(rcgen::Error),
    Pkcs12(p12_keystore::error::Error),
    /// The store's directory couldn't be determined — no home directory for the current user.
    NoHomeDirectory,
    /// A `.p12` file was read (ours or an imported one) but contained no private-key entry.
    NoPrivateKeyInKeystore,
    /// A private-key entry was found but carries no certificate.
    NoCertificateInKeystore,
    /// An email passed to `generate::generate_identity` was non-blank but didn't match the
    /// original client's own validation (`(^$)|((.+)@(.+))` — blank, or non-empty text on both
    /// sides of an `@`).
    InvalidEmail(String),
    /// STEP 7.7: a `crate::secret_store::SecretStore` operation (real Keychain or the test mock) failed
    /// — see that module's doc for when this is treated as fatal vs. a silent fallback to file storage.
    Secret(crate::secret_store::SecretStoreError),
    /// STEP 7.7: a migration to/from the Keychain wrote a new copy but reading it back didn't match
    /// the original — the pre-migration copy is deliberately left in place rather than deleted, so
    /// this is always recoverable (retried on the next migration attempt).
    KeychainVerificationFailed,
    /// The settings that say where the identities are could not be saved, so a migration was taken back.
    Settings(std::io::Error),
    /// An identity's private key is still in the Keychain, although its file is gone.
    KeyLeftInKeychain(crate::secret_store::SecretStoreError),
    /// The file that a migration replaced is still there.
    OldCopyLeft(std::path::PathBuf, std::io::Error),
}

impl fmt::Display for IdentityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            IdentityError::Io(e) => write!(f, "I/O error: {e}"),
            IdentityError::Generate(e) => write!(f, "certificate generation failed: {e}"),
            IdentityError::Pkcs12(e) => write!(f, "PKCS#12 error: {e}"),
            IdentityError::NoHomeDirectory => write!(f, "could not determine the user's home directory"),
            IdentityError::NoPrivateKeyInKeystore => write!(f, "PKCS#12 file has no private-key entry"),
            IdentityError::NoCertificateInKeystore => write!(f, "PKCS#12 file's private-key entry has no certificate"),
            IdentityError::InvalidEmail(email) => write!(f, "invalid email '{email}': must be blank or contain '@' with text on both sides"),
            IdentityError::Secret(e) => write!(f, "secret store error: {e}"),
            IdentityError::KeychainVerificationFailed => write!(f, "the Keychain entry written during migration could not be read back correctly"),
            IdentityError::Settings(e) => write!(f, "the settings could not be saved: {e}"),
            IdentityError::KeyLeftInKeychain(e) => write!(f, "the private key is still in the Keychain: {e}"),
            IdentityError::OldCopyLeft(path, e) => write!(f, "{} could not be deleted: {e}", path.display()),
        }
    }
}

impl std::error::Error for IdentityError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            IdentityError::Io(e) | IdentityError::Settings(e) | IdentityError::OldCopyLeft(_, e) => Some(e),
            IdentityError::Generate(e) => Some(e),
            IdentityError::Pkcs12(e) => Some(e),
            IdentityError::Secret(e) | IdentityError::KeyLeftInKeychain(e) => Some(e),
            IdentityError::NoHomeDirectory
            | IdentityError::NoPrivateKeyInKeystore
            | IdentityError::NoCertificateInKeystore
            | IdentityError::InvalidEmail(_)
            | IdentityError::KeychainVerificationFailed => None,
        }
    }
}

impl From<crate::secret_store::SecretStoreError> for IdentityError {
    fn from(e: crate::secret_store::SecretStoreError) -> Self {
        IdentityError::Secret(e)
    }
}

impl From<std::io::Error> for IdentityError {
    fn from(e: std::io::Error) -> Self {
        IdentityError::Io(e)
    }
}

impl From<rcgen::Error> for IdentityError {
    fn from(e: rcgen::Error) -> Self {
        IdentityError::Generate(e)
    }
}

impl From<p12_keystore::error::Error> for IdentityError {
    fn from(e: p12_keystore::error::Error) -> Self {
        IdentityError::Pkcs12(e)
    }
}
