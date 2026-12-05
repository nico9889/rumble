//! TLS certificate pinning store (PLAN.md STEP 8.3): persists the SHA-256 digest of the leaf
//! certificate accepted for each `host:port` ever connected to, so `bridge::run_connection` can
//! detect an unknown or changed server certificate and ask before proceeding — mirroring the original
//! client's own `Database::getDigest`/`setDigest` (`ServerHandler.cpp:550-593`, verified against
//! source) exactly in behavior, deliberately deviating only in:
//! - **Digest algorithm**: SHA-256 here, SHA-1 there. This digest never leaves the local machine or
//!   talks to the original client's own SQLite file, so there's no wire/file compatibility cost to a
//!   stronger hash.
//! - **Comparison**: `subtle::ConstantTimeEq`, matching the constant-time discipline `mumble-crypto`
//!   already applies to its own tag comparison.
//!
//! Keyed by the literal, unnormalized `"host:port"` string — no case-folding. Doing less to a string
//! that can originate from outside input (a shared `mumble://` link) is doing less that can go wrong,
//! and it matches the original's own un-normalized host key.
//!
//! A dedicated store (not a field on `servers::Favorite`): an anonymous, never-saved connection must
//! still get TOFU pinning, and the original's own `Database::getDigest` is keyed purely by host:port,
//! independent of any per-favorite/account concept.
//!
//! Not a `gpui::Global`: this is read/written only from `net::bridge`'s dedicated network thread
//! (`run_connection`'s digest check, `command_loop`'s accept-and-reconnect handling), never from the
//! UI thread directly — a fresh [`TrustStore::open`] per connection attempt is cheap enough (plain
//! local file I/O, at most once per manual connect) that there's no need to hold one open across
//! calls or share it, avoiding any cross-thread synchronization for what STEP 8.3's own architecture
//! decision settled as a fail-fast-then-reconnect flow (see `NetEvent::CertificateUntrusted`'s doc).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use subtle::ConstantTimeEq;

pub const DIGEST_LEN: usize = 32; // SHA-256

/// SHA-256 digest of a DER-encoded certificate's raw bytes.
pub fn digest_of(cert_der: &[u8]) -> [u8; DIGEST_LEN] {
    use sha2::Digest;
    sha2::Sha256::digest(cert_der).into()
}

/// Uppercase, colon-separated hex — matches the original client's own `ViewCert::prettifyDigest`
/// formatting exactly (`ViewCert.cpp:89-97`), just applied to a 32-byte digest instead of 20.
pub fn format_digest(digest: &[u8; DIGEST_LEN]) -> String {
    digest.iter().map(|b| format!("{b:02X}")).collect::<Vec<_>>().join(":")
}

/// Why the pin store cannot be used (review M4). Every variant is shown to the user as a connection
/// failure: a store that cannot be read must never be treated as empty, or a changed certificate would
/// look "first seen" and the MITM warning would be lost.
#[derive(Debug)]
pub enum TrustStoreError {
    /// The file exists but could not be read (permissions, I/O error). It is left untouched.
    Unreadable { path: PathBuf, error: std::io::Error },
    /// The file was read but is not a valid pin store. It has been moved to `backup` (never overwritten,
    /// see `secure_fs::back_up_unreadable`), so the next attempt starts from an empty store; `backup` is
    /// `None` if even that move failed, in which case the file is still in place and every attempt fails.
    Corrupt { path: PathBuf, backup: Option<PathBuf>, detail: String },
    /// An accepted certificate could not be saved. Connecting anyway would ask again on every
    /// reconnect, forever, so the connection is not retried.
    SaveFailed { path: Option<PathBuf>, error: std::io::Error },
}

impl std::fmt::Display for TrustStoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TrustStoreError::Unreadable { path, error } => write!(
                f,
                "The list of trusted server certificates ({}) could not be read: {error}. Connections are refused until it can be read, so that a changed certificate is not mistaken for a new one.",
                path.display()
            ),
            TrustStoreError::Corrupt { path, backup: Some(backup), detail } => write!(
                f,
                "The list of trusted server certificates ({}) was damaged ({detail}). It was moved to {} and a new, empty list was started. Every server will now ask to trust its certificate again: compare each fingerprint carefully before accepting.",
                path.display(),
                backup.display()
            ),
            TrustStoreError::Corrupt { path, backup: None, detail } => write!(
                f,
                "The list of trusted server certificates ({}) is damaged ({detail}) and could not be moved aside. Connections are refused until the file is repaired or removed.",
                path.display()
            ),
            TrustStoreError::SaveFailed { path: Some(path), error } => {
                write!(f, "The trusted certificate could not be saved to {}: {error}", path.display())
            }
            TrustStoreError::SaveFailed { path: None, error } => write!(f, "The trusted certificate could not be saved: {error}"),
        }
    }
}

impl std::error::Error for TrustStoreError {}

/// Persists accepted server-certificate digests across restarts. See the module doc.
pub struct TrustStore {
    path: Option<PathBuf>,
    entries: BTreeMap<String, String>,
}

impl TrustStore {
    /// Opens the real per-user trust file. A missing file (or no home directory) is an empty store; an
    /// unreadable or damaged file is an error (review M4), see [`TrustStoreError`].
    pub fn open() -> Result<Self, TrustStoreError> {
        let path = default_path();
        let entries = match path.as_deref() {
            Some(path) => read(path)?,
            None => BTreeMap::new(),
        };
        Ok(Self { path, entries })
    }

    /// For tests: a store rooted at an arbitrary path, so tests never touch the real per-user config
    /// directory `open()` resolves to — same rationale as `IdentityStore::at`/`SettingsStore::at`.
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf) -> Result<Self, TrustStoreError> {
        let entries = read(&path)?;
        Ok(Self { path: Some(path), entries })
    }

    /// The digest previously accepted for `host:port`, if any.
    pub fn digest_for(&self, host: &str, port: u16) -> Option<[u8; DIGEST_LEN]> {
        decode_hex(self.entries.get(&key(host, port))?)
    }

    /// Whether `digest` matches whatever was previously accepted for `host:port` (constant-time, see
    /// the module doc — `false` for a first-ever connection, nothing stored, same as the original
    /// treating "no stored digest" as unconditionally untrusted), alongside the previous digest itself
    /// (if any) in the same lookup — a caller on the mismatch path (`bridge::run_connection`) needs
    /// both the verdict and the previous value to report, without querying the store twice for the
    /// same `host:port`.
    pub fn check(&self, host: &str, port: u16, digest: &[u8; DIGEST_LEN]) -> (bool, Option<[u8; DIGEST_LEN]>) {
        let previous = self.digest_for(host, port);
        let trusted = previous.is_some_and(|stored| stored.ct_eq(digest).into());
        (trusted, previous)
    }

    /// Persists `digest` as the accepted certificate for `host:port` — called once the user accepts
    /// an unknown/changed certificate; every future connection to this exact `host:port` then matches
    /// silently, mirroring the original's "won't ask again" behavior. The write is atomic and
    /// owner-only (`secure_fs`); a failure is returned, not just logged (see
    /// [`TrustStoreError::SaveFailed`]).
    pub fn accept(&mut self, host: &str, port: u16, digest: [u8; DIGEST_LEN]) -> Result<(), TrustStoreError> {
        self.entries.insert(key(host, port), encode_hex(&digest));
        let Some(path) = self.path.as_deref() else {
            return Err(TrustStoreError::SaveFailed {
                path: None,
                error: std::io::Error::new(std::io::ErrorKind::NotFound, "no per-user configuration directory"),
            });
        };
        crate::config_file::write_pretty_toml(path, &self.entries)
            .map_err(|error| TrustStoreError::SaveFailed { path: Some(path.to_path_buf()), error })
    }
}

fn key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

fn default_path() -> Option<PathBuf> {
    crate::config_file::default_path("trusted_certs.toml")
}

/// Loads the store at `path`: a missing file is empty, an unreadable one an error (left in place), and
/// one that does not parse or holds a malformed digest is moved aside and reported as
/// [`TrustStoreError::Corrupt`]. A truncated value must not silently drop one pin either, so a single
/// bad entry marks the whole file as damaged.
fn read(path: &Path) -> Result<BTreeMap<String, String>, TrustStoreError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(TrustStoreError::Unreadable { path: path.to_path_buf(), error }),
    };
    let detail = match toml::from_str::<BTreeMap<String, String>>(&contents) {
        Ok(entries) => match entries.iter().find(|(_, hex)| decode_hex(hex).is_none()) {
            None => return Ok(entries),
            Some((key, _)) => format!("the entry for {key} is not a valid SHA-256 digest"),
        },
        Err(e) => e.message().to_string(),
    };
    let backup = match crate::secure_fs::back_up_unreadable(path) {
        Ok(backup) => Some(backup),
        Err(e) => {
            tracing::warn!("failed to move the damaged trust store {} aside: {e}", path.display());
            None
        }
    };
    tracing::warn!(path = %path.display(), ?backup, "trust store damaged: {detail}");
    Err(TrustStoreError::Corrupt { path: path.to_path_buf(), backup, detail })
}

fn encode_hex(bytes: &[u8; DIGEST_LEN]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn decode_hex(hex: &str) -> Option<[u8; DIGEST_LEN]> {
    if hex.len() != DIGEST_LEN * 2 {
        return None;
    }
    let mut out = [0u8; DIGEST_LEN];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        out[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temp file path, removed on drop — same rationale as `state::settings::tests::TestDir`
    /// (not reused directly: that one is private to the `state::settings` module).
    struct TestPath(PathBuf);

    impl TestPath {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            Self(std::env::temp_dir().join(format!("rumble-trust-test-{nanos}.toml")))
        }
    }

    impl Drop for TestPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }

    fn digest(seed: u8) -> [u8; DIGEST_LEN] {
        let mut d = [0u8; DIGEST_LEN];
        d[0] = seed;
        d
    }

    #[test]
    fn digest_of_is_deterministic_and_sensitive_to_input() {
        assert_eq!(digest_of(b"hello"), digest_of(b"hello"));
        assert_ne!(digest_of(b"hello"), digest_of(b"world"));
    }

    #[test]
    fn unknown_host_port_matches_nothing() {
        let store = TrustStore::at(TestPath::new().0.clone()).unwrap();
        assert!(!store.check("example.org", 64738, &digest(1)).0);
        assert_eq!(store.digest_for("example.org", 64738), None);
    }

    #[test]
    fn accept_then_matches_the_same_digest() {
        let mut store = TrustStore::at(TestPath::new().0.clone()).unwrap();
        store.accept("example.org", 64738, digest(1)).unwrap();
        assert!(store.check("example.org", 64738, &digest(1)).0);
        assert!(!store.check("example.org", 64738, &digest(2)).0, "a different digest must not match");
    }

    #[test]
    fn host_port_key_is_literal_and_case_sensitive() {
        let mut store = TrustStore::at(TestPath::new().0.clone()).unwrap();
        store.accept("Example.org", 64738, digest(1)).unwrap();
        assert!(!store.check("example.org", 64738, &digest(1)).0, "no case-folding of the host key");
        assert!(!store.check("Example.org", 64739, &digest(1)).0, "port is part of the key");
    }

    #[test]
    fn persists_across_reopening_the_same_path() {
        let path = TestPath::new();
        let mut store = TrustStore::at(path.0.clone()).unwrap();
        store.accept("example.org", 64738, digest(7)).unwrap();

        let reopened = TrustStore::at(path.0.clone()).unwrap();
        assert!(reopened.check("example.org", 64738, &digest(7)).0);
    }

    /// Removes `<path>.bck*` backups a test created.
    fn remove_backups(path: &Path) {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        for entry in std::fs::read_dir(path.parent().unwrap()).unwrap().flatten() {
            if entry.file_name().to_string_lossy().starts_with(&format!("{name}.bck")) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Review M4: a damaged store must be an error, never an empty store (which would turn a changed
    /// certificate into a "first seen" one), and its content must be kept.
    #[test]
    fn a_corrupt_store_is_an_error_and_is_backed_up_not_overwritten() {
        let path = TestPath::new();
        std::fs::write(&path.0, "\"example.org:64738\" = \"00").unwrap();

        let Err(TrustStoreError::Corrupt { backup: Some(backup), .. }) = TrustStore::at(path.0.clone()) else {
            panic!("a corrupt store must be reported as Corrupt with a backup");
        };
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "\"example.org:64738\" = \"00");
        assert!(!path.0.exists(), "the damaged file is moved aside, so the next save cannot overwrite it");

        let reopened = TrustStore::at(path.0.clone()).unwrap();
        assert_eq!(reopened.digest_for("example.org", 64738), None);
        remove_backups(&path.0);
    }

    #[test]
    fn a_malformed_digest_marks_the_store_as_corrupt() {
        let path = TestPath::new();
        let valid = encode_hex(&digest(1));
        std::fs::write(&path.0, format!("\"a.org:1\" = \"{valid}\"\n\"b.org:2\" = \"abc\"\n")).unwrap();
        assert!(matches!(TrustStore::at(path.0.clone()), Err(TrustStoreError::Corrupt { .. })));
        remove_backups(&path.0);
    }

    #[test]
    fn accept_without_a_config_directory_is_an_error_not_a_silent_no_op() {
        let mut store = TrustStore { path: None, entries: BTreeMap::new() };
        assert!(matches!(store.accept("example.org", 64738, digest(1)), Err(TrustStoreError::SaveFailed { .. })));
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_written_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = TestPath::new();
        TrustStore::at(path.0.clone()).unwrap().accept("example.org", 64738, digest(1)).unwrap();
        assert_eq!(std::fs::metadata(&path.0).unwrap().permissions().mode() & 0o777, 0o600);
    }
}
