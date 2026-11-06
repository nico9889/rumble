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

/// Persists accepted server-certificate digests across restarts. See the module doc.
pub struct TrustStore {
    path: Option<PathBuf>,
    entries: BTreeMap<String, String>,
}

impl TrustStore {
    /// Opens the real per-user trust file, loading whatever is there (or nothing, on any error —
    /// missing file, corrupt content, no home directory) — same "never block/fail on a bad file"
    /// precedent as `SettingsStore`/`IdentityStore`.
    pub fn open() -> Self {
        let path = default_path();
        let entries = path.as_deref().and_then(read).unwrap_or_default();
        Self { path, entries }
    }

    /// For tests: a store rooted at an arbitrary path, so tests never touch the real per-user config
    /// directory `open()` resolves to — same rationale as `IdentityStore::at`/`SettingsStore::at`.
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf) -> Self {
        let entries = read(&path).unwrap_or_default();
        Self { path: Some(path), entries }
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
    /// silently, mirroring the original's "won't ask again" behavior.
    pub fn accept(&mut self, host: &str, port: u16, digest: [u8; DIGEST_LEN]) {
        self.entries.insert(key(host, port), encode_hex(&digest));
        self.save();
    }

    /// Best-effort save — a failure (e.g. a read-only filesystem) is logged, never surfaced to the
    /// caller, same "the rest of this session still works" precedent as `SettingsStore::save`.
    fn save(&self) {
        crate::config_file::save_pretty_toml(self.path.as_deref(), &self.entries, "trust store");
    }
}

fn key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

fn default_path() -> Option<PathBuf> {
    crate::config_file::default_path("trusted_certs.toml")
}

fn read(path: &Path) -> Option<BTreeMap<String, String>> {
    let contents = std::fs::read_to_string(path).ok()?;
    toml::from_str(&contents).ok()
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
        let store = TrustStore::at(TestPath::new().0.clone());
        assert!(!store.check("example.org", 64738, &digest(1)).0);
        assert_eq!(store.digest_for("example.org", 64738), None);
    }

    #[test]
    fn accept_then_matches_the_same_digest() {
        let mut store = TrustStore::at(TestPath::new().0.clone());
        store.accept("example.org", 64738, digest(1));
        assert!(store.check("example.org", 64738, &digest(1)).0);
        assert!(!store.check("example.org", 64738, &digest(2)).0, "a different digest must not match");
    }

    #[test]
    fn host_port_key_is_literal_and_case_sensitive() {
        let mut store = TrustStore::at(TestPath::new().0.clone());
        store.accept("Example.org", 64738, digest(1));
        assert!(!store.check("example.org", 64738, &digest(1)).0, "no case-folding of the host key");
        assert!(!store.check("Example.org", 64739, &digest(1)).0, "port is part of the key");
    }

    #[test]
    fn persists_across_reopening_the_same_path() {
        let path = TestPath::new();
        let mut store = TrustStore::at(path.0.clone());
        store.accept("example.org", 64738, digest(7));

        let reopened = TrustStore::at(path.0.clone());
        assert!(reopened.check("example.org", 64738, &digest(7)).0);
    }
}
