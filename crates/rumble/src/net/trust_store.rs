//! The store of pinned server certificates (PLAN.md STEP 8.3, rule of STEP 9.10): for each `host:port` whose
//! certificate the user accepted, the SHA-256 pin of that leaf certificate, as a
//! [`mumble_client::tls::CertificatePin`].
//!
//! **The rule (WP-R03 §1.7.3, owner decision D-2 (E)).** `net::connect::run_connection` reads the pins of the
//! server before the TCP connect and installs them in the TLS verifier:
//! - a server **with** a stored pin is accepted only when its leaf matches the pin; any other certificate,
//!   publicly valid or not, stops the handshake and asks ("Certificate changed");
//! - a server **without** a pin is accepted when its chain validates against the operating system's roots for
//!   the host name typed; otherwise the handshake stops and asks ("Untrusted certificate"), and Accept stores
//!   the pin;
//! - a pin whose certificate turns out to validate (after a successful connection) is removed, so a server
//!   that moved to a public certificate, or that was pinned before STEP 9.10, stops being pinned.
//!
//! Every pin written since STEP 9.10 therefore names a certificate that did not validate, which is why a
//! stored pin can be strict without costing public servers anything. The comparison happens inside
//! librumble's verifier; a pin is the digest of public data, so it is not constant-time (as
//! `CertificatePin::matches` documents).
//!
//! **Format (owner decision D-3).** Unchanged since STEP 8.3: a TOML table from the literal `"host:port"` to
//! exactly 64 ASCII hex digits (SHA-256 of the leaf DER). Written in lower case, read in either case; anything
//! else (including librumble's `sha256:` text form, which rumble does not use) marks the file damaged and moves
//! it aside (fail closed, review M4). An older rumble therefore reads the file as it is, and a downgrade keeps
//! every pin.
//!
//! Keyed by the literal, unnormalized `"host:port"` string — no case-folding. Doing less to a string that can
//! originate from outside input (a shared `mumble://` link) is doing less that can go wrong, and it matches the
//! original client's own un-normalized host key. A dedicated store (not a field on `servers::Favorite`): an
//! anonymous, never-saved connection is pinned too, as upstream's `Database::getDigest` is keyed by host and
//! port only.
//!
//! Not a `gpui::Global`: read and written only from `net::bridge`'s network thread, opened afresh per
//! connection attempt through a [`TrustStoreLocation`] (plain local file I/O, at most once per manual connect).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mumble_client::tls::{CertificatePin, PinAlgorithm};

/// The one algorithm rumble stores, and the length of its hex text.
const STORED_ALGORITHM: PinAlgorithm = PinAlgorithm::Sha256;
const STORED_HEX_LEN: usize = 64;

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
    /// An accepted certificate (or the removal of a pin) could not be saved. Connecting anyway would ask
    /// again on every reconnect, forever, so the connection is not retried.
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

/// Where the bridge opens the store (WP-R03 §1.7.3, R3-03): the real per-user file, or a given path in tests,
/// so that no test ever reads or moves the developer's own `trusted_certs.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustStoreLocation {
    /// `None` when there is no per-user configuration directory: an empty store that cannot be saved.
    path: Option<PathBuf>,
}

impl TrustStoreLocation {
    /// `trusted_certs.toml` in the per-user configuration directory.
    pub fn per_user() -> Self {
        Self {
            path: crate::config_file::default_path("trusted_certs.toml"),
        }
    }

    /// A store at `path` (tests).
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    /// Opens the store. A missing file (or no home directory) is an empty store; an unreadable or damaged
    /// file is an error (review M4), see [`TrustStoreError`].
    pub fn open(&self) -> Result<TrustStore, TrustStoreError> {
        let entries = match self.path.as_deref() {
            Some(path) => read(path)?,
            None => BTreeMap::new(),
        };
        Ok(TrustStore {
            path: self.path.clone(),
            entries,
        })
    }
}

/// The pinned certificates, in memory, with the path they are saved to. See the module doc.
pub struct TrustStore {
    path: Option<PathBuf>,
    /// `"host:port"` → 64 hex digits, as read (either case) or written (lower case).
    entries: BTreeMap<String, String>,
}

impl TrustStore {
    /// The pins accepted for `host:port`: none or one (a `Vec` because the verifier takes several).
    pub fn pins_for(&self, host: &str, port: u16) -> Vec<CertificatePin> {
        self.entries
            .get(&key(host, port))
            .and_then(|hex| pin_from_hex(hex))
            .into_iter()
            .collect()
    }

    /// Stores `pin` as the accepted certificate for `host:port`, replacing any previous pin: from now on only
    /// this certificate is accepted for it. The write is atomic and owner-only (`secure_fs`); a failure is
    /// returned, not just logged (see [`TrustStoreError::SaveFailed`]). Only SHA-256 pins are stored (D-3).
    pub fn accept(
        &mut self,
        host: &str,
        port: u16,
        pin: &CertificatePin,
    ) -> Result<(), TrustStoreError> {
        if pin.algorithm() != STORED_ALGORITHM || pin.digest().len() * 2 != STORED_HEX_LEN {
            return Err(TrustStoreError::SaveFailed {
                path: self.path.clone(),
                error: std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    format!("only SHA-256 pins are stored, not {pin:?}"),
                ),
            });
        }
        self.entries
            .insert(key(host, port), encode_hex(pin.digest()));
        self.save()
    }

    /// Removes the pin of `host:port`, if there is one (WP-R03 §1.7.3: the server's certificate validates, so
    /// it needs no pin). Nothing is written when there was none.
    pub fn remove(&mut self, host: &str, port: u16) -> Result<(), TrustStoreError> {
        if self.entries.remove(&key(host, port)).is_none() {
            return Ok(());
        }
        self.save()
    }

    /// Compare-and-set (review of STEP 9.10, finding 2): sets the pin of `host:port` to `new` (`None` removes it)
    /// only if the stored pin is still `expected` (`None`: no pin stored). `Ok(false)`, and nothing written, when
    /// it is not: the store changed since the prompt that led here was shown.
    pub fn set_pin_if(
        &mut self,
        host: &str,
        port: u16,
        expected: Option<&CertificatePin>,
        new: Option<&CertificatePin>,
    ) -> Result<bool, TrustStoreError> {
        if self.pins_for(host, port).first() != expected {
            return Ok(false);
        }
        match new {
            Some(pin) => self.accept(host, port, pin)?,
            None => self.remove(host, port)?,
        }
        Ok(true)
    }

    fn save(&self) -> Result<(), TrustStoreError> {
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

/// Loads the store at `path`: a missing file is empty, an unreadable one an error (left in place), and
/// one that does not parse or holds a malformed pin is moved aside and reported as
/// [`TrustStoreError::Corrupt`]. A truncated value must not silently drop one pin either, so a single
/// bad entry marks the whole file as damaged.
fn read(path: &Path) -> Result<BTreeMap<String, String>, TrustStoreError> {
    let contents = match std::fs::read_to_string(path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(TrustStoreError::Unreadable { path: path.to_path_buf(), error }),
    };
    let detail = match toml::from_str::<BTreeMap<String, String>>(&contents) {
        Ok(entries) => match entries.iter().find(|(_, hex)| pin_from_hex(hex).is_none()) {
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

fn encode_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The reading rule of D-3 (owner, 2026-12-12; review R3-13): exactly 64 ASCII hex digits, either case, and
/// nothing else (no sign, no prefix, no separator).
fn pin_from_hex(hex: &str) -> Option<CertificatePin> {
    if hex.len() != STORED_HEX_LEN || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    // Every byte is an ASCII hex digit (checked above), so `to_digit` cannot fail.
    let nibble = |b: u8| char::from(b).to_digit(16).unwrap_or(0) as u8;
    let digest: Vec<u8> = hex
        .as_bytes()
        .as_chunks::<2>()
        .0
        .iter()
        .map(|[high, low]| nibble(*high) << 4 | nibble(*low))
        .collect();
    CertificatePin::from_digest(STORED_ALGORITHM, &digest).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use rustls::pki_types::CertificateDer;

    use super::*;

    /// A unique temp file path, removed on drop — same rationale as `state::settings::tests::TestDir`
    /// (not reused directly: that one is private to the `state::settings` module).
    pub(crate) struct TestPath(pub(crate) PathBuf);

    impl TestPath {
        pub(crate) fn new() -> Self {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "rumble-trust-test-{}-{nanos}-{n}.toml",
                std::process::id()
            )))
        }

        pub(crate) fn location(&self) -> TrustStoreLocation {
            TrustStoreLocation::at(self.0.clone())
        }
    }

    impl Drop for TestPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            remove_backups(&self.0);
        }
    }

    /// Removes `<path>.bck*` backups a test created.
    fn remove_backups(path: &Path) {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        let Ok(entries) = std::fs::read_dir(path.parent().unwrap()) else {
            return;
        };
        for entry in entries.flatten() {
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(&format!("{name}.bck"))
            {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    fn pin(seed: u8) -> CertificatePin {
        let mut d = [0u8; 32];
        d[0] = seed;
        CertificatePin::from_digest(PinAlgorithm::Sha256, &d).unwrap()
    }

    /// Any bytes stand for a certificate DER here: a pin is the SHA-256 of the DER, whatever it encodes.
    const FIXTURE_DER: &[u8] = b"rumble-trust-store-legacy-fixture";
    /// `printf 'rumble-trust-store-legacy-fixture' | sha256sum`, as STEP 8.3 stored it.
    const FIXTURE_SHA256_HEX: &str =
        "c92ca6ebf6b7918bc81104f08478c510a1841aa24b92d721a3774cf7c2f09c82";

    #[test]
    fn unknown_host_port_has_no_pin() {
        let path = TestPath::new();
        let store = path.location().open().unwrap();
        assert!(store.pins_for("example.org", 64738).is_empty());
    }

    #[test]
    fn accept_then_pins_exactly_that_certificate() {
        let path = TestPath::new();
        let mut store = path.location().open().unwrap();
        store.accept("example.org", 64738, &pin(1)).unwrap();
        assert_eq!(store.pins_for("example.org", 64738), vec![pin(1)]);
        store.accept("example.org", 64738, &pin(2)).unwrap();
        assert_eq!(
            store.pins_for("example.org", 64738),
            vec![pin(2)],
            "a new accept replaces the old pin"
        );
    }

    #[test]
    fn host_port_key_is_literal_and_case_sensitive() {
        let path = TestPath::new();
        let mut store = path.location().open().unwrap();
        store.accept("Example.org", 64738, &pin(1)).unwrap();
        assert!(
            store.pins_for("example.org", 64738).is_empty(),
            "no case-folding of the host key"
        );
        assert!(
            store.pins_for("Example.org", 64739).is_empty(),
            "port is part of the key"
        );
    }

    #[test]
    fn persists_across_reopening_the_same_path() {
        let path = TestPath::new();
        path.location()
            .open()
            .unwrap()
            .accept("example.org", 64738, &pin(7))
            .unwrap();
        assert_eq!(
            path.location()
                .open()
                .unwrap()
                .pins_for("example.org", 64738),
            vec![pin(7)]
        );
    }

    /// D-3: the file format does not change. STEP 8.3's file (64 lower-case hex digits of the SHA-256 of the
    /// leaf DER) is read, every pin matches the certificate it was made from, and `accept` writes the same form.
    #[test]
    fn a_legacy_file_is_read_and_its_pins_match_their_certificates() {
        let path = TestPath::new();
        std::fs::write(
            &path.0,
            format!("\"example.org:64738\" = \"{FIXTURE_SHA256_HEX}\"\n"),
        )
        .unwrap();
        let pins = path
            .location()
            .open()
            .unwrap()
            .pins_for("example.org", 64738);
        assert_eq!(pins.len(), 1);
        assert!(pins[0].matches(&CertificateDer::from(FIXTURE_DER)));
        assert_eq!(
            pins[0],
            CertificatePin::of(&CertificateDer::from(FIXTURE_DER), PinAlgorithm::Sha256)
        );
    }

    #[test]
    fn accept_writes_sixty_four_lower_case_hex_digits_without_a_prefix() {
        let path = TestPath::new();
        let fixture = CertificatePin::of(&CertificateDer::from(FIXTURE_DER), PinAlgorithm::Sha256);
        path.location()
            .open()
            .unwrap()
            .accept("example.org", 64738, &fixture)
            .unwrap();
        let written: BTreeMap<String, String> =
            toml::from_str(&std::fs::read_to_string(&path.0).unwrap()).unwrap();
        assert_eq!(
            written.get("example.org:64738").map(String::as_str),
            Some(FIXTURE_SHA256_HEX)
        );
    }

    #[test]
    fn upper_case_hex_is_read() {
        let path = TestPath::new();
        std::fs::write(
            &path.0,
            format!(
                "\"example.org:64738\" = \"{}\"\n",
                FIXTURE_SHA256_HEX.to_uppercase()
            ),
        )
        .unwrap();
        let pins = path
            .location()
            .open()
            .unwrap()
            .pins_for("example.org", 64738);
        assert!(pins[0].matches(&CertificateDer::from(FIXTURE_DER)));
    }

    /// R3-13 and D-3: only exactly 64 ASCII hex digits are a pin. A sign that `from_str_radix` would accept,
    /// a short value, librumble's `sha256:` text form and another algorithm all mark the file damaged.
    #[test]
    fn anything_but_sixty_four_hex_digits_marks_the_store_as_corrupt() {
        let plus = format!("+f{}", &FIXTURE_SHA256_HEX[2..]);
        let short = FIXTURE_SHA256_HEX[1..].to_string();
        let prefixed = format!("sha256:{FIXTURE_SHA256_HEX}");
        let md5 = "md5:0123456789abcdef0123456789abcdef".to_string();
        for value in [plus, short, prefixed, md5] {
            let path = TestPath::new();
            let contents =
                format!("\"a.org:1\" = \"{FIXTURE_SHA256_HEX}\"\n\"b.org:2\" = \"{value}\"\n");
            std::fs::write(&path.0, &contents).unwrap();
            let Err(TrustStoreError::Corrupt {
                backup: Some(backup),
                ..
            }) = path.location().open()
            else {
                panic!("{value:?} must mark the store as corrupt, with a backup");
            };
            assert_eq!(
                std::fs::read_to_string(&backup).unwrap(),
                contents,
                "{value:?}"
            );
        }
    }

    #[test]
    fn remove_persists_and_leaves_other_pins() {
        let path = TestPath::new();
        let mut store = path.location().open().unwrap();
        store.accept("a.org", 1, &pin(1)).unwrap();
        store.accept("b.org", 2, &pin(2)).unwrap();
        store.remove("a.org", 1).unwrap();
        let reopened = path.location().open().unwrap();
        assert!(reopened.pins_for("a.org", 1).is_empty());
        assert_eq!(reopened.pins_for("b.org", 2), vec![pin(2)]);
    }

    #[test]
    fn set_pin_if_changes_the_store_only_when_the_expected_pin_is_still_stored() {
        let path = TestPath::new();
        let mut store = path.location().open().unwrap();
        assert!(
            store.set_pin_if("a.org", 1, None, Some(&pin(1))).unwrap(),
            "first use: nothing stored, as expected"
        );
        assert!(
            !store.set_pin_if("a.org", 1, None, Some(&pin(2))).unwrap(),
            "a pin is stored now"
        );
        assert!(
            !store.set_pin_if("a.org", 1, Some(&pin(9)), None).unwrap(),
            "another pin than the one shown"
        );
        assert_eq!(
            path.location().open().unwrap().pins_for("a.org", 1),
            vec![pin(1)]
        );
        assert!(store
            .set_pin_if("a.org", 1, Some(&pin(1)), Some(&pin(3)))
            .unwrap());
        assert!(store.set_pin_if("a.org", 1, Some(&pin(3)), None).unwrap());
        assert!(path
            .location()
            .open()
            .unwrap()
            .pins_for("a.org", 1)
            .is_empty());
    }

    #[test]
    fn removing_an_absent_pin_writes_nothing() {
        let path = TestPath::new();
        path.location().open().unwrap().remove("a.org", 1).unwrap();
        assert!(!path.0.exists());
    }

    /// Review M4: a damaged store must be an error, never an empty store (which would turn a changed
    /// certificate into a "first seen" one), and its content must be kept.
    #[test]
    fn a_corrupt_store_is_an_error_and_is_backed_up_not_overwritten() {
        let path = TestPath::new();
        std::fs::write(&path.0, "\"example.org:64738\" = \"00").unwrap();

        let Err(TrustStoreError::Corrupt {
            backup: Some(backup),
            ..
        }) = path.location().open()
        else {
            panic!("a corrupt store must be reported as Corrupt with a backup");
        };
        assert_eq!(std::fs::read_to_string(&backup).unwrap(), "\"example.org:64738\" = \"00");
        assert!(!path.0.exists(), "the damaged file is moved aside, so the next save cannot overwrite it");

        let reopened = path.location().open().unwrap();
        assert!(reopened.pins_for("example.org", 64738).is_empty());
    }

    #[test]
    fn accept_without_a_config_directory_is_an_error_not_a_silent_no_op() {
        let mut store = TrustStore {
            path: None,
            entries: BTreeMap::new(),
        };
        assert!(matches!(
            store.accept("example.org", 64738, &pin(1)),
            Err(TrustStoreError::SaveFailed { .. })
        ));
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_written_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = TestPath::new();
        path.location()
            .open()
            .unwrap()
            .accept("example.org", 64738, &pin(1))
            .unwrap();
        assert_eq!(
            std::fs::metadata(&path.0).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
