use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use chrono::{DateTime, Utc};
use zeroize::Zeroizing;

use super::Identity;
use super::error::IdentityError;
use super::generate::{CertificateSubject, generate_identity};
use super::pkcs12;
use super::summary::CertificateSummary;
use crate::migration::Staged;
use crate::secret_store::SecretStore;
use crate::state::NotSaved;

/// The on-disk extension for a Keychain-backed identity (STEP 7.7): the certificate alone (raw DER,
/// no container — a cert isn't sensitive, see `pkcs12`'s own doc on why the *key* is the thing that
/// needed to move), with the private key under a `secret_store::SecretStore` entry keyed by the same
/// filename stem. Sibling of the legacy `"p12"` extension (both cert+key together, on disk) — which
/// extension a given identity's file has *is* its storage mode, there's no separate flag to track.
const KEYCHAIN_EXTENSION: &str = "cert";
const FILE_EXTENSION: &str = "p12";

/// One identity as found on disk, with the stable file handle a caller needs to `delete` or `load` it
/// later — filenames are a creation-time timestamp, not derived from the (mutable, free-text) label, so
/// callers must not try to guess a path from a label.
///
/// No private key is read to build one (review M5), so listing identities never touches the Keychain
/// (a D-Bus round-trip, or an authorisation prompt on macOS, per identity). Since UX-36 (STEP 9.11) the
/// *certificate* is read, once per [`IdentityStore::list`], for what the lists show
/// ([`Self::display_name`], [`Self::summary`]): from the `.cert` file of a Keychain-backed identity, or
/// from the password-less `.p12` of a file-backed one. [`IdentityStore::load`] reads the key, at
/// connect time.
#[derive(Clone, Debug, PartialEq)]
pub struct StoredIdentity {
    pub path: PathBuf,
    /// The file stem (`identity-<nanoseconds>`), exactly as [`IdentityStore::load`] labels the loaded
    /// `Identity`; shown only as a secondary detail, and as the name when the certificate has no CN.
    pub file_stem: String,
    /// The certificate's name, email and fingerprint; empty when the certificate could not be read
    /// (damaged file, `.p12` with a password): the lists then show the file stem, without prompting.
    pub summary: CertificateSummary,
    /// When the identity was added to rumble (generated or imported), from the file stem — see
    /// [`super::summary::added_at`] for why not the certificate's notBefore.
    pub added: Option<DateTime<Utc>>,
}

impl StoredIdentity {
    fn from_path(path: PathBuf) -> Self {
        let file_stem = label_for(&path);
        let summary = read_certificate(&path)
            .map(|der| CertificateSummary::from_der(&der))
            .unwrap_or_default();
        let added = super::summary::added_at(&path);
        Self {
            path,
            file_stem,
            summary,
            added,
        }
    }

    /// The name the lists show: the certificate's subject Common Name, or the file stem without one.
    pub fn display_name(&self) -> &str {
        self.summary
            .common_name
            .as_deref()
            .unwrap_or(&self.file_stem)
    }

    /// [`Self::display_name`] followed by the fingerprint prefix, `Alice (BA:4B:1F:9C)`, for one-line
    /// places (pickers, confirmations) where two identities with the same name must still differ.
    pub fn distinct_name(&self) -> String {
        match &self.summary.fingerprint_prefix {
            Some(fingerprint) => format!("{} ({fingerprint})", self.display_name()),
            None => self.display_name().to_string(),
        }
    }

    /// [`Self::added`] as a local `YYYY-MM-DD HH:MM`.
    pub fn added_local(&self) -> Option<String> {
        self.added.map(super::summary::format_local)
    }
}

/// The label of the identity stored at `path` (its file stem).
fn label_for(path: &Path) -> String {
    path.file_stem().and_then(|s| s.to_str()).unwrap_or("identity").to_string()
}

/// The file that holds the identity now, if a move between file and Keychain gave it another extension since `path` was
/// noted. The settings follow a move, but a window opened before it, or a program that ended during it, still has the old
/// path.
pub fn current_path(path: &Path) -> PathBuf {
    let other = if is_keychain_backed(path) { FILE_EXTENSION } else { KEYCHAIN_EXTENSION };
    let moved = path.with_extension(other);
    if !path.exists() && moved.is_file() { moved } else { path.to_path_buf() }
}

/// Whether the private key of the identity at `path` is in the Keychain, so that loading, copying or deleting it asks there.
pub fn is_keychain_backed(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some(KEYCHAIN_EXTENSION)
}

/// The largest identity file whose certificate the lists read; a real one is a few KiB. A bigger file
/// is not read into memory just to show a name.
const MAX_IDENTITY_FILE_BYTES: u64 = 256 * 1024;

/// The certificate (DER) of the identity stored at `path`, never touching the Keychain: the `.cert`
/// file itself, or the certificate of a `.p12` opened with rumble's empty password. `None` (logged at
/// debug level) when the file cannot be read, is too large, or is a `.p12` that needs another password.
fn read_certificate(path: &Path) -> Option<Vec<u8>> {
    let result = (|| {
        let len = std::fs::metadata(path)?.len();
        if len > MAX_IDENTITY_FILE_BYTES {
            return Err(IdentityError::Io(std::io::Error::other(format!(
                "{len} bytes, more than an identity file holds"
            ))));
        }
        let bytes = std::fs::read(path)?;
        if is_keychain_backed(path) {
            Ok(bytes)
        } else {
            pkcs12::read_certificate(&bytes, pkcs12::EMPTY_PASSWORD)
        }
    })();
    match result {
        Ok(der) => Some(der),
        Err(e) => {
            tracing::debug!(
                "cannot read the certificate of {} for the identity list: {e}",
                path.display()
            );
            None
        }
    }
}

/// The result of migrating one identity between file and Keychain storage (STEP 7.7) — the caller of
/// [`IdentityStore::stage_migration`] needs both paths to update what refers to the identity by path
/// (`state::settings::Settings::identities_moved`), since a migration always renames the file (`.p12` <-> `.cert`).
#[derive(Debug, Clone, PartialEq)]
pub struct MigratedIdentity {
    pub old_path: PathBuf,
    pub new_path: PathBuf,
}

/// The result of moving all the identities, which is all or nothing (see `crate::migration`).
pub type MigrationOutcome = crate::migration::MigrationOutcome<IdentityError>;

/// One identity whose new copy is written and verified, while the old one is still there. `id` is the name of its
/// Keychain entry (the file stem, which a migration keeps).
pub struct StagedMigration {
    old_path: PathBuf,
    new_path: PathBuf,
    id: String,
    direction: MigrationDirection,
}

impl StagedMigration {
    pub fn moved(&self) -> MigratedIdentity {
        MigratedIdentity { old_path: self.old_path.clone(), new_path: self.new_path.clone() }
    }
}

/// Which identities a migration is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Migrate {
    /// Every one, because the user flipped the switch.
    All,
    /// What an interrupted migration left, and old copies that could not be deleted then. A key that is only in the Keychain
    /// stays there while the switch is off: nobody asked for a file with it. That is the case after the settings were lost.
    Unfinished,
}

enum MigrationDirection {
    ToKeychain,
    ToFile,
}

/// Manages rumble's own identities: one file per identity under the OS-standard per-user app-data
/// directory (`directories::ProjectDirs`), in an `identities/` subdirectory. This is genuinely new
/// territory, not a port of anything — the original Qt client has exactly one global identity embedded
/// in its `QSettings`, no per-identity file storage at all (see STEP 3's summary).
///
/// STEP 7.7 split each identity's private key out onto a separate storage backend
/// (`secret_store::SecretStore`) — the OS Keychain, opt-in via [`Self::set_use_keychain`]/
/// [`Self::stage_migration`] — while the certificate (not sensitive, always presented in clear during the
/// TLS handshake anyway) plus the identity's label stay on the filesystem either way. See this
/// module's own `KEYCHAIN_EXTENSION`/`FILE_EXTENSION` doc for how the two formats are told apart.
pub struct IdentityStore {
    dir: PathBuf,
    secrets: Arc<dyn SecretStore>,
    /// Whether newly `save`d identities go to the Keychain or straight to a `.p12` file:
    /// `state::settings::Settings::use_keychain_for_identities`, which `ui::settings` hands over before each use. Not
    /// consulted by `list`/`load`, which dispatch purely on a file's extension. Atomic because the store is shared with
    /// the thread that asks the Keychain (`crate::keychain`).
    use_keychain: AtomicBool,
}

impl IdentityStore {
    /// Opens (creating if needed) the standard identities directory for the current user, with the keys that are not in
    /// files in `secrets` (`use_keychain` starts `false`).
    pub fn open(secrets: Arc<dyn SecretStore>) -> Result<Self, IdentityError> {
        let (qualifier, organization, application) = crate::app_identity::PROJECT_DIRS_IDENTIFIER;
        let project_dirs =
            directories::ProjectDirs::from(qualifier, organization, application).ok_or(IdentityError::NoHomeDirectory)?;
        let dir = project_dirs.data_dir().join("identities");
        crate::secure_fs::create_private_dir_all(&dir)?;
        restrict_existing(&dir);
        Ok(Self { dir, secrets, use_keychain: AtomicBool::new(false) })
    }

    /// For tests: an `IdentityStore` rooted at an arbitrary (already-existing) directory, backed by an
    /// in-memory `SecretStore` mock rather than a real Keychain — see `secret_store::MockSecretStore`'s
    /// own doc for why. `use_keychain` starts `false`, same as `open()`; tests exercising the Keychain
    /// path call [`Self::set_use_keychain`] explicitly.
    #[cfg(test)]
    pub(super) fn at(dir: PathBuf) -> Self {
        Self { dir, secrets: Arc::new(crate::secret_store::MockSecretStore::new()), use_keychain: AtomicBool::new(false) }
    }

    /// For tests: same as [`Self::at`], with the given `SecretStore`, e.g. a `MockSecretStore` of which the test keeps a
    /// clone.
    #[cfg(test)]
    pub(crate) fn at_with_secrets(dir: PathBuf, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            dir,
            secrets,
            use_keychain: AtomicBool::new(false),
        }
    }

    /// For tests: same as [`Self::at`], but every `SecretStore` operation fails — simulates a Keychain
    /// backend that's unreachable at runtime (e.g. no Secret Service daemon), to exercise `save`'s
    /// fallback-to-file behavior.
    #[cfg(test)]
    pub(super) fn at_with_poisoned_keychain(dir: PathBuf) -> Self {
        Self { dir, secrets: Arc::new(crate::secret_store::MockSecretStore::poisoned()), use_keychain: AtomicBool::new(false) }
    }

    /// For tests: same as [`Self::at`], but the Keychain backend fails only for the given identity
    /// ids — lets a test put several identities through the same migration where only some
    /// of them fail, to verify the whole batch stays atomic.
    #[cfg(test)]
    pub(super) fn at_with_failing_keychain_for(dir: PathBuf, ids: impl IntoIterator<Item = String>) -> Self {
        Self { dir, secrets: Arc::new(crate::secret_store::MockSecretStore::failing_for(ids)), use_keychain: AtomicBool::new(false) }
    }

    /// Sets whether a subsequent `save` writes a new identity's private key to the Keychain (`true`)
    /// or alongside its certificate in a `.p12` file (`false`) — does **not** touch any identity
    /// already on disk; see [`Self::stage_migration`] for that.
    pub fn set_use_keychain(&self, enabled: bool) {
        self.use_keychain.store(enabled, Ordering::Relaxed);
    }

    /// Generates a new identity and persists it. `subject` is what goes into the certificate
    /// itself (Common Name, email) — see [`CertificateSubject`], independent of `label`.
    pub fn generate(&self, label: &str, subject: CertificateSubject) -> Result<StoredIdentity, IdentityError> {
        let identity = generate_identity(label, subject)?;
        let path = self.save(&identity)?;
        Ok(StoredIdentity::from_path(path))
    }

    /// Writes `identity` as a new file and returns its path — a `.cert` (Keychain-backed) file if
    /// `use_keychain` is currently on, otherwise the legacy `.p12` (cert+key together). Used both for
    /// freshly generated identities and to persist a copy imported from elsewhere (e.g.
    /// `mumble_compat`).
    ///
    /// If the Keychain write fails for any reason (no backend reachable — e.g. no Secret Service
    /// daemon, plausibly including this project's own headless devcontainer — or any other runtime
    /// error), this silently falls back to writing a `.p12` file instead, logging a warning: STEP 7.7's
    /// design call that the app stays usable even when the Keychain doesn't work, rather than failing
    /// the whole operation.
    pub fn save(&self, identity: &Identity) -> Result<PathBuf, IdentityError> {
        // A creation-time timestamp, not the label, so renaming an identity or two identities
        // sharing a label never collides — see `StoredIdentity`'s doc comment. Shared between the
        // Keychain entry's id and the file's stem so `load` can find the key back from the file name.
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let id = format!("identity-{nanos}");

        if self.use_keychain.load(Ordering::Relaxed) {
            match self.secrets.set_secret(&id, &identity.key_der) {
                Ok(()) => {
                    let path = self.dir.join(format!("{id}.{KEYCHAIN_EXTENSION}"));
                    if let Err(e) = crate::secure_fs::write_private(&path, &identity.cert_der) {
                        // Without its certificate file nothing would ever refer to the key.
                        self.discard_secret(&id);
                        return Err(e.into());
                    }
                    return Ok(path);
                }
                Err(e) => {
                    tracing::warn!("system Keychain unavailable ({e}), falling back to file storage for this identity");
                }
            }
        }

        let bytes = pkcs12::write(&identity.label, &identity.cert_der, &identity.key_der)?;
        let path = self.dir.join(format!("{id}.{FILE_EXTENSION}"));
        crate::secure_fs::write_private(&path, &bytes)?;
        Ok(path)
    }

    /// Lists every identity currently on disk (both storage formats — see this module's own
    /// `KEYCHAIN_EXTENSION`/`FILE_EXTENSION` doc). Each file's certificate is read for the summary the
    /// lists show, but no Keychain entry is fetched (review M5, UX-36; see [`StoredIdentity`]). A damaged
    /// identity therefore still shows up here, named by its file stem, and fails at [`Self::load`] time,
    /// with an error the connect flow reports.
    /// Sorted by path (= creation time), so the pickers show a stable order.
    pub fn list(&self) -> Result<Vec<StoredIdentity>, IdentityError> {
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let ext = path.extension().and_then(|ext| ext.to_str());
            if (ext == Some(FILE_EXTENSION) || ext == Some(KEYCHAIN_EXTENSION)) && path.is_file() {
                found.push(StoredIdentity::from_path(path));
            }
        }
        found.sort_by(|a, b| a.path.cmp(&b.path));
        Ok(found)
    }

    /// Loads a single identity from its file path — dispatches on the extension (`.p12` vs `.cert`),
    /// not on `use_keychain`: an identity's own file tells you unambiguously how it's stored,
    /// independent of what a *new* `save` would currently do. A path from before a migration works too
    /// ([`current_path`]).
    pub fn load(&self, path: &Path) -> Result<Identity, IdentityError> {
        let path = &current_path(path);
        let label = label_for(path);
        let (cert_der, mut key_der) = if is_keychain_backed(path) {
            (std::fs::read(path)?, self.secrets.get_secret(&label)?)
        } else {
            pkcs12::read(&Zeroizing::new(std::fs::read(path)?), pkcs12::EMPTY_PASSWORD)?
        };
        // `Identity` wipes the key itself.
        Ok(Identity { label, cert_der, key_der: std::mem::take(&mut *key_der) })
    }

    /// Writes a copy of the identity at `path` to `destination`, in the format the official client also imports. Like the
    /// copies of that client it has no password, so the file is readable only by the current user.
    pub fn export(&self, path: &Path, destination: &Path) -> Result<(), IdentityError> {
        let identity = self.load(path)?;
        let bytes = pkcs12::write(&identity.label, &identity.cert_der, &identity.key_der)?;
        Ok(crate::secure_fs::write_private(destination, &bytes)?)
    }

    /// Deletes an identity: its file, then its Keychain entry if it has one. In this order a failure never leaves an
    /// identity in the list whose key is gone. If only the key could not be deleted, the identity is gone and the error is
    /// [`IdentityError::KeyLeftInKeychain`].
    pub fn delete(&self, path: &Path) -> Result<(), IdentityError> {
        std::fs::remove_file(path)?;
        if is_keychain_backed(path) {
            self.secrets.delete_secret(&label_for(path)).map_err(IdentityError::KeyLeftInKeychain)?;
        }
        Ok(())
    }

    /// The identities that a migration to where `use_keychain` says moves.
    pub fn to_migrate(&self, use_keychain: bool, which: Migrate) -> Result<Vec<PathBuf>, IdentityError> {
        let mut candidates = Vec::new();
        for entry in std::fs::read_dir(&self.dir)? {
            let Ok(entry) = entry else { continue };
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            let included = which == Migrate::All || use_keychain || path.with_extension(FILE_EXTENSION).is_file();
            if ext == Some(if use_keychain { FILE_EXTENSION } else { KEYCHAIN_EXTENSION }) && included {
                candidates.push(path);
            }
        }
        Ok(candidates)
    }

    /// Copies the identities to the storage that `use_keychain` asks for, all or none, as the first step of a migration (see
    /// `crate::migration`). The next one is to save what moves, with the choice itself.
    pub fn stage_migration(&self, use_keychain: bool, which: Migrate) -> Result<Staged<StagedMigration>, MigrationOutcome> {
        let candidates = self.to_migrate(use_keychain, which).map_err(|e| MigrationOutcome { failures: vec![e], leftovers: Vec::new() })?;
        let stage_one = |path: &PathBuf| {
            let result = if use_keychain { self.stage_migrate_to_keychain(path) } else { self.stage_migrate_to_file(path) };
            if let Err(e) = &result {
                tracing::warn!("failed to stage identity migration for {}: {e}", path.display());
            }
            result
        };
        crate::migration::stage(candidates, stage_one, |s| self.delete_new_copy(s))
    }

    /// The last step of a migration to where `use_keychain` says, given whether the settings are saved.
    pub fn conclude_migration(&self, staged: Staged<StagedMigration>, use_keychain: bool, recorded: Result<(), NotSaved>) -> MigrationOutcome {
        let outcome = crate::migration::conclude(staged, recorded, IdentityError::Settings, |s| self.delete_old_copy(s), |s| self.delete_new_copy(s));
        if outcome.all_succeeded() {
            self.set_use_keychain(use_keychain);
        }
        outcome
    }

    /// The whole migration, with `record` for the step in the middle.
    #[cfg(test)]
    fn migrate(&self, use_keychain: bool, which: Migrate, record: impl FnOnce(&[MigratedIdentity]) -> std::io::Result<()>) -> MigrationOutcome {
        let staged = match self.stage_migration(use_keychain, which) {
            Ok(staged) => staged,
            Err(outcome) => return outcome,
        };
        let moved: Vec<MigratedIdentity> = staged.items().iter().map(StagedMigration::moved).collect();
        self.conclude_migration(staged, use_keychain, record(&moved).map_err(NotSaved::TakenBack))
    }

    #[cfg(test)]
    fn migrate_all(&self, use_keychain: bool, record: impl FnOnce(&[MigratedIdentity]) -> std::io::Result<()>) -> MigrationOutcome {
        self.migrate(use_keychain, Migrate::All, record)
    }

    #[cfg(test)]
    fn finish_migration(&self, use_keychain: bool, record: impl FnOnce(&[MigratedIdentity]) -> std::io::Result<()>) -> MigrationOutcome {
        self.migrate(use_keychain, Migrate::Unfinished, record)
    }

    /// Copies one identity's private key from its `.p12` file into the Keychain, checks that the Keychain returns the same
    /// bytes, then writes the `.cert` file. The `.p12` is not touched. On failure nothing of the new copy stays.
    fn stage_migrate_to_keychain(&self, path: &Path) -> Result<StagedMigration, IdentityError> {
        let (cert_der, key_der) = pkcs12::read(&Zeroizing::new(std::fs::read(path)?), pkcs12::EMPTY_PASSWORD)?;
        let staged = StagedMigration {
            old_path: path.to_path_buf(),
            new_path: path.with_extension(KEYCHAIN_EXTENSION),
            id: label_for(path),
            direction: MigrationDirection::ToKeychain,
        };
        let write = || {
            self.secrets.set_secret(&staged.id, &key_der)?;
            if self.secrets.get_secret(&staged.id)? != key_der {
                return Err(IdentityError::KeychainVerificationFailed);
            }
            Ok(crate::secure_fs::write_private(&staged.new_path, &cert_der)?)
        };
        match write() {
            Ok(()) => Ok(staged),
            Err(e) => {
                self.delete_new_copy(&staged);
                Err(e)
            }
        }
    }

    /// The reverse of [`Self::stage_migrate_to_keychain`]: writes a `.p12` with the certificate and the key from the Keychain,
    /// and checks what is on disk. The `.cert` file and the Keychain entry are not touched.
    fn stage_migrate_to_file(&self, path: &Path) -> Result<StagedMigration, IdentityError> {
        let id = label_for(path);
        let cert_der = std::fs::read(path)?;
        let key_der = self.secrets.get_secret(&id)?;
        let bytes = pkcs12::write(&id, &cert_der, &key_der)?;
        let new_path = path.with_extension(FILE_EXTENSION);
        write_checked(&new_path, &bytes, |written| {
            let (written_cert, written_key) = pkcs12::read(written, pkcs12::EMPTY_PASSWORD)?;
            if written_cert == cert_der && written_key == key_der { Ok(()) } else { Err(IdentityError::KeychainVerificationFailed) }
        })?;
        Ok(StagedMigration { old_path: path.to_path_buf(), new_path, id, direction: MigrationDirection::ToFile })
    }

    /// Deletes what the new copy replaces. The Keychain entry goes only after the `.cert` file, which would otherwise stay
    /// listed as an identity without its key.
    fn delete_old_copy(&self, staged: &StagedMigration) -> Result<(), IdentityError> {
        std::fs::remove_file(&staged.old_path).map_err(|e| IdentityError::OldCopyLeft(staged.old_path.clone(), e))?;
        match staged.direction {
            MigrationDirection::ToKeychain => Ok(()),
            MigrationDirection::ToFile => self.secrets.delete_secret(&staged.id).map_err(IdentityError::KeyLeftInKeychain),
        }
    }

    /// Deletes the new copy, to take a migration back. The old one is still there.
    fn delete_new_copy(&self, staged: &StagedMigration) {
        match std::fs::remove_file(&staged.new_path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                tracing::warn!("an unused copy of an identity stays at {}: {e}", staged.new_path.display());
            }
            _ => {}
        }
        if let MigrationDirection::ToKeychain = staged.direction {
            self.discard_secret(&staged.id);
        }
    }

    /// Deletes a Keychain entry that nothing refers to.
    fn discard_secret(&self, id: &str) {
        if let Err(e) = self.secrets.delete_secret(id) {
            tracing::warn!("an unused key stays in the Keychain as '{id}': {e}");
        }
    }
}

/// Writes `bytes` to `path` and runs `check` on what is then on disk. If anything fails, `path` does not stay.
fn write_checked(path: &Path, bytes: &[u8], check: impl FnOnce(&[u8]) -> Result<(), IdentityError>) -> Result<(), IdentityError> {
    crate::secure_fs::write_private(path, bytes)?;
    let checked = std::fs::read(path).map_err(IdentityError::from).and_then(|written| check(&Zeroizing::new(written)));
    if checked.is_err() {
        if let Err(e) = std::fs::remove_file(path) {
            tracing::warn!("a copy of an identity that failed its check stays at {}: {e}", path.display());
        }
    }
    checked
}

/// Tightens the identities directory to 0700 and every identity file in it to 0600 (Unix). Identity
/// files are written once and never rewritten, so files created by a version before review AR-06 (umask
/// default, often 0644) would otherwise stay readable by other local users. Best-effort: a failure is
/// logged and does not stop the store from opening.
fn restrict_existing(dir: &Path) {
    if let Err(e) = crate::secure_fs::restrict_dir(dir) {
        tracing::warn!("failed to restrict the permissions of {}: {e}", dir.display());
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let ext = path.extension().and_then(|ext| ext.to_str());
        if ext == Some(FILE_EXTENSION) || ext == Some(KEYCHAIN_EXTENSION) {
            if let Err(e) = crate::secure_fs::restrict_file(&path) {
                tracing::warn!("failed to restrict the permissions of {}: {e}", path.display());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::test_support::TestDir;

    /// Migrates with settings that can be saved. Returns also what they were told.
    fn migrate(store: &IdentityStore, use_keychain: bool) -> (MigrationOutcome, Vec<MigratedIdentity>) {
        let mut recorded = Vec::new();
        let outcome = store.migrate_all(use_keychain, |moved| {
            recorded = moved.to_vec();
            Ok(())
        });
        (outcome, recorded)
    }

    fn keychain_id(path: &Path) -> String {
        path.file_stem().unwrap().to_str().unwrap().to_string()
    }

    /// A store with one identity, stored as `use_keychain` says, and a handle on its Keychain.
    fn store_with_identity(use_keychain: bool) -> (IdentityStore, crate::secret_store::MockSecretStore, Identity, PathBuf, TestDir) {
        let dir = TestDir::new("identity-store-order");
        let mock = crate::secret_store::MockSecretStore::new();
        let store = IdentityStore::at_with_secrets(dir.path().to_path_buf(), Arc::new(mock.clone()));
        store.set_use_keychain(use_keychain);
        let path = store.generate("identity", CertificateSubject::default()).unwrap().path;
        let identity = store.load(&path).unwrap();
        (store, mock, identity, path, dir)
    }

    fn assert_same(loaded: Result<Identity, IdentityError>, original: &Identity) {
        let loaded = loaded.expect("the identity is still there");
        assert_eq!((&loaded.cert_der, &loaded.key_der), (&original.cert_der, &original.key_der));
    }

    /// Puts a folder with something in it where a file should be written or deleted: that fails for any user.
    fn block(path: &Path) {
        let _ = std::fs::remove_file(path);
        std::fs::create_dir(path).unwrap();
        std::fs::write(path.join("something"), b"").unwrap();
    }

    fn temp_store() -> (IdentityStore, TestDir) {
        let dir = TestDir::new("identity-store");
        (IdentityStore::at(dir.path().to_path_buf()), dir)
    }

    #[test]
    fn generate_then_list_finds_it() {
        let (store, _dir) = temp_store();
        let generated = store.generate("test-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].path, generated.path);
        assert_eq!(store.load(&listed[0].path).unwrap().cert_der, original.cert_der);
        assert_eq!(store.load(&listed[0].path).unwrap().key_der, original.key_der);
    }

    #[test]
    fn an_exported_copy_can_be_imported_and_is_private() {
        let (store, dir) = temp_store();
        let generated = store.generate("test-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();
        let copy = dir.path().join("copy.p12");
        store.export(&generated.path, &copy).unwrap();

        let (other_store, _other_dir) = temp_store();
        let imported = crate::identity::import_official_backup(&other_store, &copy, "", "imported").unwrap();
        assert_eq!((&imported.cert_der, &imported.key_der), (&original.cert_der, &original.key_der));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&copy).unwrap().permissions().mode() & 0o777, 0o600);
        }
        assert!(store.export(&dir.path().join("gone.p12"), &copy).is_err());
    }

    #[test]
    fn delete_removes_it_from_the_listing() {
        let (store, _dir) = temp_store();
        let generated = store.generate("test-identity", CertificateSubject::default()).unwrap();

        store.delete(&generated.path).unwrap();

        assert!(store.list().unwrap().is_empty());
    }

    #[test]
    fn two_identities_do_not_collide() {
        let (store, _dir) = temp_store();
        store.generate("first", CertificateSubject::default()).unwrap();
        store.generate("second", CertificateSubject::default()).unwrap();

        assert_eq!(store.list().unwrap().len(), 2);
    }

    #[test]
    fn saving_with_keychain_enabled_writes_a_cert_file_and_round_trips() {
        let (store, _dir) = temp_store();
        store.set_use_keychain(true);

        let generated = store.generate("keychain-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();
        assert_eq!(generated.path.extension().and_then(|e| e.to_str()), Some(KEYCHAIN_EXTENSION));

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(store.load(&listed[0].path).unwrap().cert_der, original.cert_der);
        assert_eq!(store.load(&listed[0].path).unwrap().key_der, original.key_der);
    }

    #[test]
    fn deleting_a_keychain_identity_removes_its_secret_too() {
        let (store, _dir) = temp_store();
        store.set_use_keychain(true);
        let generated = store.generate("keychain-identity", CertificateSubject::default()).unwrap();
        let id = generated.path.file_stem().and_then(|s| s.to_str()).unwrap().to_string();

        store.delete(&generated.path).unwrap();

        assert!(store.list().unwrap().is_empty());
        assert!(store.secrets.get_secret(&id).is_err(), "the Keychain entry should be gone too");
    }

    #[test]
    fn saving_falls_back_to_file_when_the_keychain_is_unreachable() {
        let dir = TestDir::new("identity-store-poisoned");
        let store = IdentityStore::at_with_poisoned_keychain(dir.path().to_path_buf());
        store.set_use_keychain(true);

        let generated = store.generate("test-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();

        assert_eq!(generated.path.extension().and_then(|e| e.to_str()), Some(FILE_EXTENSION));
        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(store.load(&listed[0].path).unwrap().key_der, original.key_der);
    }

    #[test]
    fn migrate_all_moves_legacy_p12_files_into_the_keychain() {
        let (store, _dir) = temp_store();
        let generated = store.generate("legacy-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();
        assert_eq!(generated.path.extension().and_then(|e| e.to_str()), Some(FILE_EXTENSION));

        let (outcome, moved) = migrate(&store, true);

        assert!(outcome.all_succeeded());
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].old_path, generated.path);
        assert_eq!(moved[0].new_path.extension().and_then(|e| e.to_str()), Some(KEYCHAIN_EXTENSION));
        assert!(!generated.path.exists(), "the old .p12 must be gone once the migration is verified");

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(store.load(&listed[0].path).unwrap().cert_der, original.cert_der);
        assert_eq!(store.load(&listed[0].path).unwrap().key_der, original.key_der);
    }

    #[test]
    fn migrate_all_moves_keychain_identities_back_to_file() {
        let (store, _dir) = temp_store();
        store.set_use_keychain(true);
        let generated = store.generate("keychain-identity", CertificateSubject::default()).unwrap();
        let original = store.load(&generated.path).unwrap();
        assert_eq!(generated.path.extension().and_then(|e| e.to_str()), Some(KEYCHAIN_EXTENSION));

        let (outcome, moved) = migrate(&store, false);

        assert!(outcome.all_succeeded());
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].old_path, generated.path);
        assert_eq!(moved[0].new_path.extension().and_then(|e| e.to_str()), Some(FILE_EXTENSION));
        assert!(!generated.path.exists(), "the old .cert must be gone once the migration is verified");
        assert!(store.secrets.get_secret(&keychain_id(&generated.path)).is_err(), "the Keychain entry should be cleaned up too");

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 1);
        assert_eq!(store.load(&listed[0].path).unwrap().cert_der, original.cert_der);
        assert_eq!(store.load(&listed[0].path).unwrap().key_der, original.key_der);
    }

    #[test]
    fn migrate_all_is_a_noop_when_nothing_needs_moving() {
        let (store, _dir) = temp_store();
        store.generate("already-file", CertificateSubject::default()).unwrap();

        // Requesting file mode again while already in file mode: nothing to migrate.
        let (outcome, moved) = migrate(&store, false);

        assert!(outcome.all_succeeded());
        assert!(moved.is_empty());
        assert_eq!(store.list().unwrap().len(), 1);
    }

    #[test]
    fn migrate_all_reports_a_failure_instead_of_hiding_it() {
        let dir = TestDir::new("identity-store-partial-migration");
        let store = IdentityStore::at_with_poisoned_keychain(dir.path().to_path_buf());
        let generated = store.generate("legacy-identity", CertificateSubject::default()).unwrap();

        let (outcome, moved) = migrate(&store, true);

        assert!(!outcome.all_succeeded(), "a failed migration must not be reported as fully successful");
        assert_eq!(outcome.failures.len(), 1);
        assert!(moved.is_empty());
        assert!(generated.path.exists(), "the original .p12 must be left untouched on a failed migration");
        assert_eq!(store.list().unwrap().len(), 1);
    }

    /// The core atomicity guarantee (`migrate_all`'s own doc): one identity out of several failing to
    /// migrate must roll back *every* identity in the same batch, not just the one that failed —
    /// otherwise a partially-migrated state (some identities in the Keychain, some not, `use_keychain`
    /// flipped either way) would be exactly the silent partial failure this design rules out.
    #[test]
    fn migrate_all_rolls_back_every_identity_if_even_one_fails() {
        let dir = TestDir::new("identity-store-atomic-migration");
        let (good_path, bad_path, bad_id) = {
            let store = IdentityStore::at(dir.path().to_path_buf());
            let good = store.generate("first", CertificateSubject::default()).unwrap();
            let bad = store.generate("second", CertificateSubject::default()).unwrap();
            let bad_id = bad.path.file_stem().and_then(|s| s.to_str()).unwrap().to_string();
            (good.path, bad.path, bad_id)
        };

        let store = IdentityStore::at_with_failing_keychain_for(dir.path().to_path_buf(), [bad_id]);
        let (outcome, moved) = migrate(&store, true);

        assert!(!outcome.all_succeeded());
        assert_eq!(outcome.failures.len(), 1);
        assert!(moved.is_empty(), "no identity should be reported as migrated when the batch as a whole failed");

        assert!(good_path.exists(), "the identity that staged cleanly must still be rolled back, not left half-migrated");
        assert!(bad_path.exists(), "the identity that failed to stage must be untouched");
        assert!(!good_path.with_extension(KEYCHAIN_EXTENSION).exists(), "no leftover .cert file from the rolled-back identity");
        assert!(!bad_path.with_extension(KEYCHAIN_EXTENSION).exists());

        let listed = store.list().unwrap();
        assert_eq!(listed.len(), 2, "both identities must still be present, as .p12 files, after the rollback");
        assert!(listed.iter().all(|s| s.path.extension().and_then(|e| e.to_str()) == Some(FILE_EXTENSION)));
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// Review AR-06: a private key file must never be readable by other local users.
    #[cfg(unix)]
    #[test]
    fn saved_identity_files_are_owner_only() {
        let (store, _dir) = temp_store();
        let p12 = store.generate("file-identity", CertificateSubject::default()).unwrap();
        assert_eq!(mode_of(&p12.path), 0o600);

        store.set_use_keychain(true);
        let cert = store.generate("keychain-identity", CertificateSubject::default()).unwrap();
        assert_eq!(mode_of(&cert.path), 0o600);

        let (outcome, moved) = migrate(&store, false);
        assert!(outcome.all_succeeded());
        assert_eq!(mode_of(&moved[0].new_path), 0o600, "a migrated .p12 is written privately too");
    }

    #[cfg(unix)]
    #[test]
    fn restrict_existing_tightens_identity_files_from_older_versions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new("identity-store-restrict");
        let old = dir.path().join("identity-1.p12");
        let unrelated = dir.path().join("notes.txt");
        std::fs::write(&old, b"key").unwrap();
        std::fs::write(&unrelated, b"x").unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&unrelated, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        restrict_existing(dir.path());

        assert_eq!(mode_of(&old), 0o600);
        assert_eq!(mode_of(dir.path()), 0o700);
        assert_eq!(mode_of(&unrelated), 0o644, "only identity files are touched");
    }

    /// Review M5: listing must not fetch any private key from the Keychain (one secret read, and possibly
    /// one authorisation prompt, per identity every time Settings opened). A Keychain that fails every
    /// read proves `list()` never asked it.
    #[test]
    fn list_reads_no_key_material() {
        let dir = TestDir::new("identity-store-list-metadata");
        let generated = {
            let store = IdentityStore::at(dir.path().to_path_buf());
            store.set_use_keychain(true);
            store.generate("keychain-identity", CertificateSubject::default()).unwrap()
        };
        assert_eq!(generated.path.extension().and_then(|e| e.to_str()), Some(KEYCHAIN_EXTENSION));

        let store = IdentityStore::at_with_poisoned_keychain(dir.path().to_path_buf());
        let listed = store.list().unwrap();
        assert_eq!(listed, vec![generated.clone()]);
        assert_eq!(listed[0].file_stem, generated.path.file_stem().unwrap().to_str().unwrap());
        assert!(store.load(&generated.path).is_err(), "the key itself is only read by load()");
    }

    fn alice() -> CertificateSubject {
        CertificateSubject {
            common_name: Some("Alice".into()),
            email: Some("alice@example.com".into()),
        }
    }

    /// UX-36: a file-backed identity is listed with its certificate's name, email, fingerprint and the
    /// time from its file stem.
    #[test]
    fn list_shows_the_certificate_of_a_p12_identity() {
        let (store, _dir) = temp_store();
        let generated = store.generate("label", alice()).unwrap();
        let cert_der = store.load(&generated.path).unwrap().cert_der.clone();

        let listed = store.list().unwrap();

        assert_eq!(listed[0].display_name(), "Alice");
        assert_eq!(listed[0].summary, CertificateSummary::from_der(&cert_der));
        assert_eq!(
            listed[0].summary.email.as_deref(),
            Some("alice@example.com")
        );
        let fingerprint = listed[0].summary.fingerprint_prefix.clone().unwrap();
        assert_eq!(listed[0].distinct_name(), format!("Alice ({fingerprint})"));
        assert!(
            listed[0].added.is_some(),
            "the file stem holds the time it was added"
        );
        assert!(listed[0]
            .added_local()
            .is_some_and(|date| date.len() == "2026-12-12 13:19".len()));
        assert!(listed[0].file_stem.starts_with("identity-"));
    }

    /// UX-36: a Keychain-backed identity is listed from its `.cert` file alone; the Keychain is not asked
    /// anything by `list()`.
    #[test]
    fn list_shows_the_certificate_of_a_keychain_identity_without_asking_the_keychain() {
        let dir = TestDir::new("identity-store-list-keychain");
        let mock = crate::secret_store::MockSecretStore::new();
        let store = IdentityStore::at_with_secrets(dir.path().to_path_buf(), Arc::new(mock.clone()));
        store.set_use_keychain(true);
        let generated = store.generate("label", alice()).unwrap();
        assert_eq!(
            generated.path.extension().and_then(|e| e.to_str()),
            Some(KEYCHAIN_EXTENSION)
        );
        let before = mock.calls();
        assert_eq!(before, 1, "generate wrote the key once");

        let listed = store.list().unwrap();

        assert_eq!(
            mock.calls(),
            before,
            "list() must not call the Keychain"
        );
        assert_eq!(listed[0].display_name(), "Alice");
        assert_eq!(
            listed[0].summary.email.as_deref(),
            Some("alice@example.com")
        );
        assert!(listed[0].summary.fingerprint_prefix.is_some());
    }

    /// UX-36: a file that is not an identity, or a `.p12` that needs a password, is still listed, by its
    /// file stem, without a prompt or a panic.
    #[test]
    fn list_falls_back_to_the_file_stem_when_the_certificate_cannot_be_read() {
        let (store, dir) = temp_store();
        std::fs::write(
            dir.path().join("identity-1797081588360110581.p12"),
            b"garbage",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("identity-1797081588360110582.cert"),
            b"garbage",
        )
        .unwrap();
        let identity = generate_identity("label", alice()).unwrap();
        let protected =
            {
                let key = p12_keystore::PrivateKey::from_der(&identity.key_der).unwrap();
                let cert = p12_keystore::Certificate::from_der(&identity.cert_der).unwrap();
                let mut keystore = p12_keystore::KeyStore::new();
                keystore.add_entry(
                    "a",
                    p12_keystore::KeyStoreEntry::PrivateKeyChain(
                        p12_keystore::PrivateKeyChain::new("a", key, [cert]),
                    ),
                );
                keystore.writer("secret").write().unwrap()
            };
        std::fs::write(
            dir.path().join("identity-1797081588360110583.p12"),
            protected,
        )
        .unwrap();
        std::fs::write(
            dir.path().join("identity-1797081588360110584.cert"),
            vec![0u8; MAX_IDENTITY_FILE_BYTES as usize + 1],
        )
        .unwrap();

        let listed = store.list().unwrap();

        assert_eq!(listed.len(), 4);
        for stored in &listed {
            assert_eq!(
                stored.summary,
                CertificateSummary::default(),
                "{}",
                stored.file_stem
            );
            assert_eq!(stored.display_name(), stored.file_stem);
            assert_eq!(stored.distinct_name(), stored.file_stem);
            assert!(stored.added.is_some());
        }
    }

    /// Whatever step of a move fails, the old copy is untouched and nothing of the new one stays in use.
    #[test]
    fn a_failure_before_the_settings_are_saved_changes_nothing() {
        use crate::secret_store::Operation;
        let refused = || std::io::Error::other("the disk is full");

        // Into the Keychain: it refuses to write, or to read back; the certificate file or the settings cannot be written.
        for case in ["set", "get", "certificate", "settings"] {
            let (store, mock, original, path, _dir) = store_with_identity(false);
            match case {
                "set" => mock.fail([Operation::Set]),
                "get" => mock.fail([Operation::Get]),
                "certificate" => block(&path.with_extension(KEYCHAIN_EXTENSION)),
                _ => {}
            }
            let outcome = store.migrate_all(true, |_| if case == "settings" { Err(refused()) } else { Ok(()) });
            mock.fail([]);

            assert!(!outcome.all_succeeded(), "{case}");
            assert_same(store.load(&path), &original);
            assert_eq!(mock.len(), 0, "{case}: the key does not stay in the Keychain");
            assert!(!path.with_extension(KEYCHAIN_EXTENSION).is_file(), "{case}");
            assert!(!store.use_keychain.load(Ordering::Relaxed), "{case}");
        }

        // Out of the Keychain: it does not give the key; the key file or the settings cannot be written.
        for case in ["get", "key file", "settings"] {
            let (store, mock, original, path, _dir) = store_with_identity(true);
            match case {
                "get" => mock.fail([Operation::Get]),
                "key file" => block(&path.with_extension(FILE_EXTENSION)),
                _ => {}
            }
            let outcome = store.migrate_all(false, |_| if case == "settings" { Err(refused()) } else { Ok(()) });
            mock.fail([]);

            assert!(!outcome.all_succeeded(), "{case}");
            assert_same(store.load(&path), &original);
            assert!(!path.with_extension(FILE_EXTENSION).is_file(), "{case}: no key stays in a file");
            assert!(store.use_keychain.load(Ordering::Relaxed), "{case}");
        }
    }

    /// The program may be killed at any moment: when the settings are being saved, both copies work.
    #[test]
    fn both_copies_are_there_while_the_settings_are_saved() {
        for to_keychain in [true, false] {
            let (store, _mock, original, path, _dir) = store_with_identity(!to_keychain);
            let outcome = store.migrate_all(to_keychain, |moved| {
                // `load` alone would go from a path that is gone to the other one.
                assert!(moved[0].old_path.is_file() && moved[0].new_path.is_file());
                assert_same(store.load(&moved[0].old_path), &original);
                assert_same(store.load(&moved[0].new_path), &original);
                Ok(())
            });
            assert!(outcome.all_succeeded());
            assert!(!path.exists());
            assert_same(store.load(&path), &original); // by its old path
        }
    }

    /// With the toggle off, only what has a copy in a file already leaves the Keychain by itself.
    #[test]
    fn finishing_a_migration_takes_no_key_out_of_the_keychain_that_has_no_file() {
        let (store, mock, original, path, _dir) = store_with_identity(true);
        assert!(store.finish_migration(false, |_| Ok(())).all_succeeded());
        assert!(path.is_file() && !path.with_extension(FILE_EXTENSION).exists());
        assert_eq!(mock.len(), 1);

        // Interrupted before the old copy was deleted.
        store.export(&path, &path.with_extension(FILE_EXTENSION)).unwrap();
        assert!(store.finish_migration(false, |_| Ok(())).all_succeeded());
        assert!(!path.exists());
        assert_eq!(mock.len(), 0);
        assert_same(store.load(&path), &original);
    }

    /// An old copy that cannot be deleted is reported, and goes the next time.
    #[test]
    fn an_old_copy_that_stays_is_reported() {
        let (store, mock, original, path, _dir) = store_with_identity(false);
        let bytes = std::fs::read(&path).unwrap();
        let outcome = store.migrate_all(true, |_| {
            block(&path);
            Ok(())
        });
        assert!(outcome.all_succeeded());
        assert!(matches!(outcome.leftovers[..], [IdentityError::OldCopyLeft(..)]));
        std::fs::remove_dir_all(&path).unwrap();
        std::fs::write(&path, bytes).unwrap();
        assert!(migrate(&store, true).0.leftovers.is_empty());
        assert!(!path.exists());
        assert_same(store.load(&path), &original);

        // Out of the Keychain: as long as the certificate file stays, so does its key.
        let path = path.with_extension(KEYCHAIN_EXTENSION);
        let outcome = store.migrate_all(false, |_| {
            block(&path);
            Ok(())
        });
        assert_eq!(outcome.leftovers.len(), 1);
        assert!(mock.peek(&keychain_id(&path)).is_some());
    }

    /// A failed check, also of a file that cannot be read back, leaves no key on disk.
    #[test]
    fn a_file_that_fails_its_check_does_not_stay() {
        let dir = TestDir::new("identity-store-check");
        let path = dir.path().join("identity-1.p12");
        let checked = write_checked(&path, b"key", |written| {
            assert_eq!(written, b"key");
            Err(IdentityError::NoPrivateKeyInKeystore)
        });
        assert!(checked.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn saving_leaves_no_key_behind_without_its_certificate() {
        let (store, mock, original, _, dir) = store_with_identity(true);
        std::fs::remove_dir_all(dir.path()).unwrap();
        std::fs::write(dir.path(), b"a file where the folder was").unwrap();
        let before = mock.len();

        assert!(store.save(&original).is_err());

        assert_eq!(mock.len(), before);
        std::fs::remove_file(dir.path()).unwrap();
    }

    #[test]
    fn an_identity_whose_file_cannot_be_deleted_keeps_its_key() {
        let (store, mock, original, path, _dir) = store_with_identity(true);
        block(&path);
        assert!(store.delete(&path).is_err());
        assert_eq!(mock.peek(&keychain_id(&path)), Some(original.key_der.clone()));
    }

    #[test]
    fn a_key_that_cannot_be_deleted_is_reported() {
        let (store, mock, _, path, _dir) = store_with_identity(true);
        mock.fail([crate::secret_store::Operation::Delete]);
        assert!(matches!(store.delete(&path), Err(IdentityError::KeyLeftInKeychain(_))));
        assert!(store.list().unwrap().is_empty());
    }
}
