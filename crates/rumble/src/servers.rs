//! Saved server list (PLAN.md STEP 8): genuinely new territory, not a port — the original Qt client
//! keeps its favorites (`FavoriteServer`, `mumble/src/mumble/Database.h`) in a SQLite `servers` table,
//! password in plaintext, with no per-favorite identity concept at all (its identity/certificate choice
//! is global, in `QSettings`). `rumble` instead keeps the list itself in `state::settings::Settings::
//! favorites` (same TOML file, saved like every other setting), and — since STEP 7.7
//! already built exactly this machinery for identity private keys — routes each favorite's *password*
//! through the same OS Keychain (`crate::secret_store`), behind its own opt-in toggle
//! (`Settings::use_keychain_for_servers`, independent of `use_keychain_for_identities`).
//!
//! [`Favorite::password`]'s [`SavedSecret`] variant marks where a given favorite's password
//! currently lives — the struct-field equivalent of `identity::store`'s file-extension trick, since
//! there's no separate file per favorite to carry that information on. [`FavoritesStore`] holds only the
//! Keychain backend and the current toggle state; the favorites *list* itself is data the caller reads
//! from and writes back to `state::SettingsStore`.
//!
//! Every method of [`FavoritesStore`] may ask the Keychain and wait for the user, so they run in `crate::keychain`'s turns,
//! except for favorites of which [`Favorite::has_keychain_secret`] and the like say that no Keychain is needed.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use zeroize::Zeroizing;

use serde::{Deserialize, Serialize};

use crate::migration::Staged;
use crate::secret_store::{SecretStore, SecretStoreError};
use crate::state::NotSaved;

/// Where one of a [`Favorite`]'s secrets, its password or its access tokens, currently lives. Marks the format the
/// same way `identity::store`'s `.p12`/`.cert` file extension does, just as a struct field instead (there's no
/// per-favorite file to carry it on: every favorite lives inside the one `Settings::favorites` `Vec`).
///
/// `Debug` is hand-written and redacts the plaintext (CLAUDE.md rule, review M8), which also
/// keeps `Favorite`'s and `state::Settings`'s derived `Debug` free of it.
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub enum SavedSecret {
    /// Nothing saved. For a password: connects without one, and the server's refusal then asks for it.
    #[default]
    None,
    /// Stored in cleartext, right here in `settings.toml` — the default until the user opts into the
    /// Keychain (`Settings::use_keychain_for_servers`), matching the original client's own plaintext
    /// SQLite column.
    Plaintext(String),
    /// Stored in the OS Keychain, under [`Secret::keychain_id`].
    Keychain,
}

impl std::fmt::Debug for SavedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SavedSecret::None => f.write_str("None"),
            SavedSecret::Plaintext(_) => f.write_str("Plaintext(<redacted>)"),
            SavedSecret::Keychain => f.write_str("Keychain"),
        }
    }
}

/// One saved server. `id` is a creation-time UUID v4 — stable across a rename/edit, unlike `name`/
/// `host`, and the value both `FavoritesStore`'s Keychain entries and any future "currently connected
/// favorite" tracking key off. `url` mirrors the original client's own `FavoriteServer::qsUrl` (an
/// optional server-supplied redirect/info URL parsed out of a `mumble://` link's own `url` query
/// parameter) — kept even though nothing in this STEP populates it from anywhere but a pasted link,
/// for parity with the original's persisted shape.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Favorite {
    pub id: String,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: SavedSecret,
    pub url: Option<String>,
    /// The identity (`identity::StoredIdentity::path`) to present when connecting to this favorite,
    /// overriding the globally active one — `None` falls back to whichever identity is currently active
    /// (`state::Settings::active_identity_path`), same as the original client's own single global
    /// certificate (see [`NewFavorite::effective_identity_path`]'s own doc for why). A rumble-only addition:
    /// the original client has no per-server identity concept at all (see this module's own doc).
    pub identity_path: Option<PathBuf>,
    /// The favorite's [`AccessTokens`], one per line. Absent in files written before STEP 9.21.
    #[serde(default)]
    pub tokens: SavedSecret,
}

/// Which secret of a favorite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Secret {
    Password,
    Tokens,
}

impl Secret {
    const ALL: [Self; 2] = [Self::Password, Self::Tokens];

    fn keychain_id(self, favorite: &str) -> String {
        match self {
            Self::Password => format!("favorite-{favorite}"),
            Self::Tokens => format!("favorite-{favorite}-tokens"),
        }
    }

    fn of(self, favorite: &Favorite) -> &SavedSecret {
        match self {
            Self::Password => &favorite.password,
            Self::Tokens => &favorite.tokens,
        }
    }

    fn of_mut(self, favorite: &mut Favorite) -> &mut SavedSecret {
        match self {
            Self::Password => &mut favorite.password,
            Self::Tokens => &mut favorite.tokens,
        }
    }
}

/// The words that open the channels of a server whose rules name them. As secret as passwords.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct AccessTokens(Vec<Zeroizing<String>>);

impl AccessTokens {
    /// The tokens in `text`, one per line, without surrounding spaces, empty lines and repetitions.
    pub fn from_lines(text: &str) -> Self {
        let mut tokens: Vec<Zeroizing<String>> = Vec::new();
        for token in text.lines().map(str::trim).filter(|token| !token.is_empty()) {
            if !tokens.iter().any(|known| known.as_str() == token) {
                tokens.push(Zeroizing::new(token.to_string()));
            }
        }
        Self(tokens)
    }

    fn to_lines(&self) -> Zeroizing<String> {
        // Allocated once: a text that grows leaves copies behind that nothing wipes.
        let mut text = Zeroizing::new(String::with_capacity(self.0.iter().map(|token| token.len() + 1).sum()));
        for token in &self.0 {
            text.push_str(token);
            text.push('\n');
        }
        text
    }

    pub fn as_slice(&self) -> &[Zeroizing<String>] {
        &self.0
    }

    /// Puts `new` in place of `old`, or at the end. Like the server, it does not tell capital letters from small ones.
    pub fn replace(&mut self, old: Option<&str>, new: &str) {
        let position = |tokens: &[Zeroizing<String>], wanted: &str| tokens.iter().position(|token| token.to_lowercase() == wanted.to_lowercase());
        let old = old.and_then(|old| position(&self.0, old));
        match (old, position(&self.0, new)) {
            (Some(old), Some(same)) if old != same => {
                self.0.remove(old);
            }
            (Some(old), _) => self.0[old] = Zeroizing::new(new.to_string()),
            (None, Some(_)) => {}
            (None, None) => self.0.push(Zeroizing::new(new.to_string())),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Hand-written to redact the tokens (CLAUDE.md rule).
impl std::fmt::Debug for AccessTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "AccessTokens(<{} redacted>)", self.0.len())
    }
}

impl Favorite {
    /// Whether reading or deleting its secrets asks the Keychain.
    pub fn has_keychain_secret(&self) -> bool {
        Secret::ALL.iter().any(|which| *which.of(self) == SavedSecret::Keychain)
    }

    /// Whether a secret of it is in the other place than `use_keychain` asks for.
    pub fn has_secret_to_move(&self, use_keychain: bool) -> bool {
        Secret::ALL.iter().any(|which| moves(which.of(self), use_keychain))
    }

    /// Takes over where the secrets of `other`, the same favorite, are.
    pub fn take_secrets_of(&mut self, other: &Favorite) {
        for which in Secret::ALL {
            which.of_mut(self).clone_from(which.of(other));
        }
    }

    /// The favorite as a server to connect to or save, with `password`, which its own field may only point to.
    pub fn with_password(self, password: Option<Zeroizing<String>>) -> NewFavorite {
        NewFavorite {
            id: Some(self.id),
            name: self.name,
            host: self.host,
            port: self.port,
            username: self.username,
            password,
            url: self.url,
            identity_path: self.identity_path,
        }
    }
}

/// The fields [`FavoritesStore::stage`] needs — grouped into one struct rather than an 8-argument method
/// (clippy's `too_many_arguments`), since it's a plain data bundle with no behavior of its own.
///
/// Also a server to connect to, saved (`id` is its favorite's) or not.
#[derive(Clone, PartialEq, Eq)]
pub struct NewFavorite {
    pub id: Option<String>,
    pub name: String,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<Zeroizing<String>>,
    pub url: Option<String>,
    pub identity_path: Option<PathBuf>,
}

impl NewFavorite {
    /// The identity to present when connecting: this server's own if it has one, otherwise `active`, the globally
    /// active one. The original client has only the global one, so falling back to it, and not to an anonymous
    /// connection, does what its users expect.
    pub fn effective_identity_path(&self, active: Option<&std::path::Path>) -> Option<PathBuf> {
        self.identity_path.clone().or_else(|| active.map(std::path::Path::to_path_buf))
    }
}

/// Hand-written to redact the password (CLAUDE.md rule).
impl std::fmt::Debug for NewFavorite {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewFavorite")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("url", &self.url)
            .field("identity_path", &self.identity_path)
            .finish()
    }
}

/// What saving a favorite does with its password.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordChange {
    /// The saved one becomes [`NewFavorite::password`]; none removes it.
    Replace,
    /// The saved one stays where it is, for instance because the Keychain cannot show it now.
    Keep,
}

/// A change of a favorite whose secrets are already where [`Self::favorite`] says, while the saved list still has the old
/// one. It ends with [`FavoritesStore::commit`] once the list is on disk, or with [`FavoritesStore::undo`].
#[must_use]
pub struct StagedChange {
    pub favorite: Favorite,
    /// The Keychain entries that the change wrote, with what they held before, `None` for a new one.
    written: Vec<(String, Option<Zeroizing<Vec<u8>>>)>,
    /// The Keychain entries that the changed favorite no longer needs.
    obsolete: Vec<String>,
}

/// Errors from [`FavoritesStore`]'s Keychain operations. Deliberately narrower than `identity::
/// IdentityError`: unlike `IdentityStore`, this store does no file I/O of its own (the favorites list
/// lives in `Settings`, not on a filesystem this module touches directly), so there's no `Io`/`Pkcs12`
/// counterpart to carry.
#[derive(Debug)]
pub enum FavoritesError {
    Secret(SecretStoreError),
    /// A migration wrote a new Keychain entry but reading it back didn't match — see `identity::
    /// IdentityError::KeychainVerificationFailed`'s doc for the identical reasoning (the pre-migration
    /// copy is always left in place, so this is always recoverable on the next attempt).
    KeychainVerificationFailed,
    /// The list of servers could not be saved, so a migration was taken back.
    Settings(std::io::Error),
    /// The secrets moved to the list, and are also still in the Keychain.
    LeftInKeychain(SecretStoreError),
}

impl std::fmt::Display for FavoritesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FavoritesError::Secret(e) => write!(f, "secret store error: {e}"),
            FavoritesError::KeychainVerificationFailed => {
                write!(f, "the Keychain entry written during migration could not be read back correctly")
            }
            FavoritesError::Settings(e) => write!(f, "the settings could not be saved: {e}"),
            FavoritesError::LeftInKeychain(e) => write!(f, "a copy is still in the Keychain: {e}"),
        }
    }
}

impl std::error::Error for FavoritesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FavoritesError::Secret(e) | FavoritesError::LeftInKeychain(e) => Some(e),
            FavoritesError::Settings(e) => Some(e),
            FavoritesError::KeychainVerificationFailed => None,
        }
    }
}

impl From<SecretStoreError> for FavoritesError {
    fn from(e: SecretStoreError) -> Self {
        FavoritesError::Secret(e)
    }
}

/// The result of moving the secrets of all favorites, see `crate::migration`.
pub type MigrationOutcome = crate::migration::MigrationOutcome<FavoritesError>;

/// One favorite staged for a migration of its secrets — `original`/`migrated` are the full before/after
/// `Favorite` values (never touched in `Settings` until commit), mirroring `identity::store::
/// StagedMigration`'s "stage produces the new copy, doesn't touch the old one" shape, just as in-memory
/// values instead of files.
pub struct StagedFavoriteMigration {
    pub original: Favorite,
    pub migrated: Favorite,
}

/// Holds the Keychain backend and the current "new favorites' passwords go to the Keychain" toggle —
/// *not* the favorites list itself, which lives in `state::SettingsStore` (see this module's own doc for
/// why). Mirrors `identity::IdentityStore`'s `secrets`/`use_keychain` shape exactly, one level removed
/// from any actual list storage.
pub struct FavoritesStore {
    secrets: Arc<dyn SecretStore>,
    use_keychain: AtomicBool,
}

impl FavoritesStore {
    /// `secrets` is the one that `identity::IdentityStore` uses too: favorite ids and identity ids never collide
    /// (`favorite-<uuid>` vs `identity-<nanos>`). `use_keychain` is `Settings::use_keychain_for_servers`.
    pub fn new(secrets: Arc<dyn SecretStore>, use_keychain: bool) -> Self {
        Self { secrets, use_keychain: AtomicBool::new(use_keychain) }
    }

    #[cfg(test)]
    pub(crate) fn at_with_secrets(secrets: crate::secret_store::MockSecretStore) -> Self {
        Self::new(Arc::new(secrets), false)
    }

    #[cfg(test)]
    pub(crate) fn at_with_mock() -> Self {
        Self::at_with_secrets(crate::secret_store::MockSecretStore::new())
    }

    #[cfg(test)]
    pub(crate) fn at_with_poisoned_keychain() -> Self {
        Self::at_with_secrets(crate::secret_store::MockSecretStore::poisoned())
    }

    #[cfg(test)]
    pub(crate) fn at_with_failing_keychain_for(ids: impl IntoIterator<Item = String>) -> Self {
        Self::at_with_secrets(crate::secret_store::MockSecretStore::failing_for(ids))
    }

    pub fn set_use_keychain(&self, enabled: bool) {
        self.use_keychain.store(enabled, Ordering::Relaxed);
    }

    /// Whether [`Self::stage`] with the same arguments, or what ends it, asks the Keychain.
    pub fn stage_asks_keychain(&self, new: &NewFavorite, current: Option<&Favorite>, password: PasswordChange, tokens: Option<&AccessTokens>) -> bool {
        let asks = |which: Secret, is_empty: bool| {
            current.is_some_and(|favorite| *which.of(favorite) == SavedSecret::Keychain) || (!is_empty && self.use_keychain.load(Ordering::Relaxed))
        };
        (password == PasswordChange::Replace && asks(Secret::Password, new.password.is_none()))
            || tokens.is_some_and(|tokens| asks(Secret::Tokens, tokens.is_empty()))
    }

    /// Creates a favorite, or changes `current`, the saved one with the same id. A secret is stored according to whichever mode
    /// is currently active, and falls back to plaintext if the Keychain write fails, same "never let a save fail outright"
    /// precedent as `IdentityStore::save`.
    ///
    /// Without new `tokens` the access tokens of `current` stay.
    pub fn stage(&self, new: NewFavorite, current: Option<&Favorite>, password: PasswordChange, tokens: Option<&AccessTokens>) -> StagedChange {
        let id = new.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let favorite = Favorite {
            id,
            name: new.name,
            host: new.host,
            port: new.port,
            username: new.username,
            password: current.map(|favorite| favorite.password.clone()).unwrap_or_default(),
            url: new.url,
            identity_path: new.identity_path,
            tokens: current.map(|favorite| favorite.tokens.clone()).unwrap_or_default(),
        };
        let mut change = StagedChange { favorite, written: Vec::new(), obsolete: Vec::new() };
        if password == PasswordChange::Replace {
            self.replace(Secret::Password, &mut change, new.password);
        }
        if let Some(tokens) = tokens {
            self.replace(Secret::Tokens, &mut change, Some(tokens.to_lines()));
        }
        change
    }

    /// Stores `text` as this secret of the changed favorite. An entry that is no longer needed is only noted: the saved list
    /// still refers to it.
    fn replace(&self, which: Secret, change: &mut StagedChange, text: Option<Zeroizing<String>>) {
        let id = which.keychain_id(&change.favorite.id);
        let was_in_keychain = *which.of(&change.favorite) == SavedSecret::Keychain;
        let text = text.filter(|text| !text.is_empty());
        let secret = match text {
            None => SavedSecret::None,
            Some(text) if self.use_keychain.load(Ordering::Relaxed) => {
                let before = was_in_keychain.then(|| self.secrets.get_secret(&id));
                match self.secrets.set_secret(&id, text.as_bytes()) {
                    Ok(()) => {
                        match before.transpose() {
                            Ok(before) => change.written.push((id.clone(), before)),
                            Err(e) => tracing::warn!(?which, "the secret that was replaced could not be read: {e}"),
                        }
                        SavedSecret::Keychain
                    }
                    Err(e) => {
                        tracing::warn!(?which, "system Keychain unavailable ({e}), falling back to plaintext storage for this favorite");
                        SavedSecret::Plaintext(text.to_string())
                    }
                }
            }
            Some(text) => SavedSecret::Plaintext(text.to_string()),
        };
        if was_in_keychain && secret != SavedSecret::Keychain {
            change.obsolete.push(id);
        }
        *which.of_mut(&mut change.favorite) = secret;
    }

    /// The saved list has the changed favorite: deletes the Keychain entries it no longer needs.
    pub fn commit(&self, change: StagedChange) -> Favorite {
        for id in &change.obsolete {
            self.discard(id);
        }
        change.favorite
    }

    /// The saved list still has the old favorite: gives its secrets back to it.
    pub fn undo(&self, change: StagedChange) {
        for (id, before) in &change.written {
            match before {
                Some(before) => {
                    if let Err(e) = self.secrets.set_secret(id, before) {
                        tracing::warn!("the previous secret of a server could not be put back in the Keychain: {e}");
                    }
                }
                None => self.discard(id),
            }
        }
    }

    /// Deletes the Keychain entries of a favorite, if it has any. Called once the saved list no longer has it.
    pub fn remove(&self, favorite: &Favorite) {
        for which in Secret::ALL {
            if matches!(which.of(favorite), SavedSecret::Keychain) {
                self.discard(&which.keychain_id(&favorite.id));
            }
        }
    }

    /// Deletes a Keychain entry that nothing refers to.
    fn discard(&self, id: &str) {
        if let Err(e) = self.secrets.delete_secret(id) {
            tracing::warn!("an unused secret of a server stays in the Keychain: {e}");
        }
    }

    /// Resolves a favorite's actual password (for connecting, or for prefilling an edit form) —
    /// transparent for `None`/`Plaintext`, reads the Keychain for `Keychain`.
    pub fn resolve_password(&self, favorite: &Favorite) -> Result<Option<Zeroizing<String>>, FavoritesError> {
        self.resolve(Secret::Password, favorite)
    }

    /// The favorite's access tokens, wherever they are stored.
    pub fn resolve_tokens(&self, favorite: &Favorite) -> Result<AccessTokens, FavoritesError> {
        Ok(self.resolve(Secret::Tokens, favorite)?.map(|text| AccessTokens::from_lines(&text)).unwrap_or_default())
    }

    fn resolve(&self, which: Secret, favorite: &Favorite) -> Result<Option<Zeroizing<String>>, FavoritesError> {
        match which.of(favorite) {
            SavedSecret::None => Ok(None),
            SavedSecret::Plaintext(text) => Ok(Some(Zeroizing::new(text.clone()))),
            SavedSecret::Keychain => {
                let bytes = self.secrets.get_secret(&which.keychain_id(&favorite.id))?;
                Ok(Some(Zeroizing::new(String::from_utf8_lossy(&bytes).into_owned())))
            }
        }
    }

    /// Copies every secret in `favorites` to the storage that `use_keychain` asks for, all or none, as the first step of a
    /// migration (see `crate::migration`). The next one is to save the migrated favorites in the list, with the choice itself.
    pub fn stage_migration(&self, favorites: &[Favorite], use_keychain: bool) -> Result<Staged<StagedFavoriteMigration>, MigrationOutcome> {
        let stage_one = |favorite: &&Favorite| {
            let result = self.stage_migrate(favorite, use_keychain);
            if let Err(e) = &result {
                tracing::warn!("failed to stage the migration of the secrets of favorite '{}': {e}", favorite.name);
            }
            result
        };
        let candidates = favorites.iter().filter(|favorite| favorite.has_secret_to_move(use_keychain));
        crate::migration::stage(candidates, stage_one, |staged| self.rollback_staged(staged))
    }

    /// The last step of a migration to where `use_keychain` says, given whether the list is saved.
    pub fn conclude_migration(&self, staged: Staged<StagedFavoriteMigration>, use_keychain: bool, recorded: Result<(), NotSaved>) -> MigrationOutcome {
        let delete_old = |s: &StagedFavoriteMigration| self.delete_keychain_entries_only_in(&s.original, &s.migrated).map_err(FavoritesError::LeftInKeychain);
        let outcome = crate::migration::conclude(staged, recorded, FavoritesError::Settings, delete_old, |s| self.rollback_staged(s));
        if outcome.all_succeeded() {
            self.set_use_keychain(use_keychain);
        }
        outcome
    }

    /// The whole migration, with `record` for the step in the middle.
    #[cfg(test)]
    fn migrate_all(&self, favorites: &[Favorite], use_keychain: bool, record: impl FnOnce(&[Favorite]) -> std::io::Result<()>) -> MigrationOutcome {
        let staged = match self.stage_migration(favorites, use_keychain) {
            Ok(staged) => staged,
            Err(outcome) => return outcome,
        };
        let moved: Vec<Favorite> = staged.items().iter().map(|s| s.migrated.clone()).collect();
        self.conclude_migration(staged, use_keychain, record(&moved).map_err(NotSaved::TakenBack))
    }

    /// Stages the move of one favorite's secrets: reads each plaintext (from the favorite itself, or from the
    /// Keychain if moving *out* of it), and — only when moving *into* the Keychain — writes and verifies
    /// the new entry. Never touches the favorite's existing storage: its Keychain entry, if any, is only read here.
    fn stage_migrate(&self, favorite: &Favorite, use_keychain: bool) -> Result<StagedFavoriteMigration, FavoritesError> {
        let mut staged = StagedFavoriteMigration { original: favorite.clone(), migrated: favorite.clone() };
        for which in Secret::ALL {
            match self.stage_secret(which, favorite, use_keychain) {
                Ok(Some(moved)) => *which.of_mut(&mut staged.migrated) = moved,
                Ok(None) => {}
                Err(e) => {
                    self.rollback_staged(&staged);
                    return Err(e);
                }
            }
        }
        Ok(staged)
    }

    /// The new place of one secret, `None` if it is already where it should be.
    fn stage_secret(&self, which: Secret, favorite: &Favorite, use_keychain: bool) -> Result<Option<SavedSecret>, FavoritesError> {
        if !moves(which.of(favorite), use_keychain) {
            return Ok(None);
        }
        let Some(text) = self.resolve(which, favorite)? else { return Ok(None) };
        if !use_keychain {
            return Ok(Some(SavedSecret::Plaintext(text.to_string())));
        }
        let id = which.keychain_id(&favorite.id);
        let write = || {
            self.secrets.set_secret(&id, text.as_bytes())?;
            let written = self.secrets.get_secret(&id)?;
            if written.as_slice() == text.as_bytes() { Ok(Some(SavedSecret::Keychain)) } else { Err(FavoritesError::KeychainVerificationFailed) }
        };
        write().inspect_err(|_| self.discard(&id))
    }

    /// Deletes the Keychain entries that staging this favorite wrote. Moving out of the Keychain writes none.
    fn rollback_staged(&self, staged: &StagedFavoriteMigration) {
        if let Err(e) = self.delete_keychain_entries_only_in(&staged.migrated, &staged.original) {
            tracing::warn!("an unused secret of a server stays in the Keychain: {e}");
        }
    }

    /// Tries all of them, and returns the first failure.
    fn delete_keychain_entries_only_in(&self, favorite: &Favorite, other: &Favorite) -> Result<(), SecretStoreError> {
        let only_here = Secret::ALL.into_iter().filter(|which| *which.of(favorite) == SavedSecret::Keychain && *which.of(other) != SavedSecret::Keychain);
        only_here.map(|which| self.secrets.delete_secret(&which.keychain_id(&favorite.id))).fold(Ok(()), Result::and)
    }
}

/// Whether a secret is in the other place than `use_keychain` asks for.
fn moves(secret: &SavedSecret, use_keychain: bool) -> bool {
    match secret {
        SavedSecret::None => false,
        SavedSecret::Plaintext(_) => use_keychain,
        SavedSecret::Keychain => !use_keychain,
    }
}

/// Fields recovered from a `mumble://` link — `ui::server_list`'s add-favorite dialog checks the
/// clipboard for one of these when it opens, mirroring the original client's own `ConnectDialogEdit::
/// updateFromClipboard`/`ServerItem::fromUrl` (`mumble/src/mumble/ConnectDialog.cpp`). Fields the link
/// doesn't carry are `None`, left for the form's own defaults/placeholders.
///
/// `Debug` is hand-written and redacts `password` (CLAUDE.md rule): a `mumble://user:pass@host` link
/// carries one in clear.
#[derive(Clone, PartialEq)]
pub struct ParsedFavoriteUrl {
    pub name: Option<String>,
    pub host: String,
    pub port: u16,
    pub username: Option<String>,
    pub password: Option<Zeroizing<String>>,
    /// The link's own `url` query parameter (a server-supplied redirect/info page), if present — see
    /// `Favorite::url`'s own doc.
    pub url: Option<String>,
}

impl std::fmt::Debug for ParsedFavoriteUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ParsedFavoriteUrl")
            .field("name", &self.name)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("url", &self.url)
            .finish()
    }
}

/// Parses a `mumble://[user[:password]@]host[:port][/channel][?title=...&url=...]` link — the format
/// `ServerItem::fromUrl` accepts, minus its `title` query fallback to the host (left to the caller,
/// same as every other missing field here) and its Windows `.url`-shortcut/HTTP-typo handling (both
/// clipboard-content *discovery* concerns `ServerItem::fromMimeData` handles before ever calling
/// `fromUrl`, not URL *parsing* — out of scope for this function). `None` for anything that isn't a
/// well-formed `mumble://` link with a non-empty host.
pub fn parse_mumble_url(input: &str) -> Option<ParsedFavoriteUrl> {
    let rest = input.trim().strip_prefix("mumble://")?;
    let (authority_and_path, query) = match rest.split_once('?') {
        Some((a, q)) => (a, Some(q)),
        None => (rest, None),
    };
    let authority = authority_and_path.split('/').next().unwrap_or(authority_and_path);
    if authority.is_empty() {
        return None;
    }

    let (userinfo, hostport) = match authority.rsplit_once('@') {
        Some((u, h)) => (Some(u), h),
        None => (None, authority),
    };
    if hostport.is_empty() {
        return None;
    }
    let (host, port) = split_host_port(hostport)?;
    if host.is_empty() {
        return None;
    }

    let (username, password) = match userinfo {
        Some(u) => match u.split_once(':') {
            Some((user, pass)) => (Some(percent_decode(user)), Some(Zeroizing::new(percent_decode(pass)))),
            None => (Some(percent_decode(u)), None),
        },
        None => (None, None),
    };

    let mut name = None;
    let mut url = None;
    for pair in query.into_iter().flat_map(|q| q.split('&')) {
        let Some((key, value)) = pair.split_once('=') else { continue };
        match key {
            "title" => name = Some(percent_decode(value)),
            "url" => url = Some(percent_decode(value)),
            _ => {}
        }
    }

    Some(ParsedFavoriteUrl { name, host: host.to_string(), port, username, password, url })
}

/// Splits `host[:port]` (default port 64738), where `host` may be a bracketed IPv6 literal (RFC 3986
/// `IP-literal`): `[::1]` and `[::1]:1234` yield host `::1` without the brackets, which is what
/// `TcpStream::connect`/`ServerName` need. A plain `rsplit_once(':')` used to keep the brackets in the
/// host (unresolvable) and rejected `[::1]` with no port outright. An unbracketed host with more than
/// one `:` is ambiguous (where does the address end?) and rejected, as RFC 3986 requires brackets.
fn split_host_port(hostport: &str) -> Option<(&str, u16)> {
    const DEFAULT_PORT: u16 = 64738;
    if let Some(rest) = hostport.strip_prefix('[') {
        let (host, after) = rest.split_once(']')?;
        host.parse::<std::net::Ipv6Addr>().ok()?;
        let port = match after {
            "" => DEFAULT_PORT,
            _ => after.strip_prefix(':')?.parse().ok()?,
        };
        return Some((host, port));
    }
    match hostport.split_once(':') {
        Some((_, p)) if p.contains(':') => None,
        Some((h, p)) => Some((h, p.parse().ok()?)),
        None => Some((hostport, DEFAULT_PORT)),
    }
}

fn percent_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s).decode_utf8_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn new_favorite(id: Option<String>, password: Option<String>) -> NewFavorite {
        NewFavorite { id, name: "Home".into(), host: "h.example".into(), port: 64738, username: "me".into(), password: password.map(Zeroizing::new), url: None, identity_path: None }
    }

    /// Saves like `ui::connecting`, with a list that can be saved.
    fn save(store: &FavoritesStore, new: NewFavorite, current: Option<&Favorite>) -> Favorite {
        store.commit(store.stage(new, current, PasswordChange::Replace, None))
    }

    fn save_tokens(store: &FavoritesStore, favorite: Favorite, tokens: &AccessTokens) -> Favorite {
        store.commit(store.stage(favorite.clone().with_password(None), Some(&favorite), PasswordChange::Keep, Some(tokens)))
    }

    /// Migrates with a list that can be saved. Returns also what it was told.
    fn migrate(store: &FavoritesStore, favorites: &[Favorite], use_keychain: bool) -> (MigrationOutcome, Vec<Favorite>) {
        let mut recorded = Vec::new();
        let outcome = store.migrate_all(favorites, use_keychain, |moved| {
            recorded = moved.to_vec();
            Ok(())
        });
        (outcome, recorded)
    }

    fn favorite_named(name: &str) -> Favorite {
        Favorite {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            host: "example.org".to_string(),
            port: 64738,
            username: "tester".to_string(),
            password: SavedSecret::None,
            url: None,
            identity_path: None,
            tokens: SavedSecret::None,
        }
    }

    fn saved_text(text: &str) -> Option<Zeroizing<String>> {
        Some(Zeroizing::new(text.to_string()))
    }

    #[test]
    fn save_with_no_password_stores_none() {
        let store = FavoritesStore::at_with_mock();
        let saved = save(&store, new_favorite(None, None), None);
        assert_eq!(saved.password, SavedSecret::None);
    }

    #[test]
    fn save_with_keychain_disabled_stores_plaintext() {
        let store = FavoritesStore::at_with_mock();
        let saved = save(&store, new_favorite(None, Some("hunter2".into())), None);
        assert_eq!(saved.password, SavedSecret::Plaintext("hunter2".into()));
    }

    #[test]
    fn save_with_keychain_enabled_round_trips_through_the_keychain() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("hunter2".into())), None);
        assert_eq!(saved.password, SavedSecret::Keychain);
        assert_eq!(store.resolve_password(&saved).unwrap(), saved_text("hunter2"));
    }

    #[test]
    fn save_falls_back_to_plaintext_when_the_keychain_is_unreachable() {
        let store = FavoritesStore::at_with_poisoned_keychain();
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("hunter2".into())), None);
        assert_eq!(saved.password, SavedSecret::Plaintext("hunter2".into()));
    }

    #[test]
    fn editing_a_favorite_replaces_its_previous_keychain_entry() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("old".into())), None);

        let edited = save(&store, new_favorite(Some(saved.id.clone()), Some("new".into())), Some(&saved));

        assert_eq!(edited.id, saved.id);
        assert_eq!(store.resolve_password(&edited).unwrap(), saved_text("new"));
    }

    #[test]
    fn remove_deletes_the_keychain_entry() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("hunter2".into())), None);

        store.remove(&saved);

        assert!(store.resolve_password(&saved).is_err(), "the Keychain entry should be gone");
    }

    #[test]
    fn migrate_all_moves_plaintext_passwords_into_the_keychain() {
        let store = FavoritesStore::at_with_mock();
        let mut favorite = favorite_named("Home");
        favorite.password = SavedSecret::Plaintext("hunter2".into());

        let (outcome, moved) = migrate(&store, &[favorite.clone()], true);

        assert!(outcome.all_succeeded());
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].password, SavedSecret::Keychain);
        assert_eq!(store.resolve_password(&moved[0]).unwrap(), saved_text("hunter2"));
    }

    #[test]
    fn migrate_all_moves_keychain_passwords_back_to_plaintext() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let favorite = save(&store, new_favorite(None, Some("hunter2".into())), None);
        assert_eq!(favorite.password, SavedSecret::Keychain);

        let (outcome, moved) = migrate(&store, &[favorite], false);

        assert!(outcome.all_succeeded());
        assert_eq!(moved.len(), 1);
        assert_eq!(moved[0].password, SavedSecret::Plaintext("hunter2".into()));
    }

    #[test]
    fn migrate_all_is_a_noop_when_nothing_needs_moving() {
        let store = FavoritesStore::at_with_mock();
        let mut favorite = favorite_named("Home");
        favorite.password = SavedSecret::None;

        let (outcome, moved) = migrate(&store, &[favorite], true);

        assert!(outcome.all_succeeded());
        assert!(moved.is_empty());
    }

    #[test]
    fn migrate_all_reports_a_failure_instead_of_hiding_it() {
        let store = FavoritesStore::at_with_poisoned_keychain();
        let mut favorite = favorite_named("Home");
        favorite.password = SavedSecret::Plaintext("hunter2".into());

        let (outcome, moved) = migrate(&store, &[favorite], true);

        assert!(!outcome.all_succeeded());
        assert_eq!(outcome.failures.len(), 1);
        assert!(moved.is_empty());
    }

    /// Same atomicity guarantee as `identity::store`'s own test of the same name: one favorite failing
    /// to migrate must roll back every favorite in the same batch, not just the one that failed.
    #[test]
    fn migrate_all_rolls_back_every_favorite_if_even_one_fails() {
        let mut good = favorite_named("Good");
        good.password = SavedSecret::Plaintext("good-pw".into());
        let mut bad = favorite_named("Bad");
        bad.password = SavedSecret::Plaintext("bad-pw".into());
        let bad_id = bad.id.clone();

        let store = FavoritesStore::at_with_failing_keychain_for([format!("favorite-{bad_id}")]);
        let (outcome, moved) = migrate(&store, &[good.clone(), bad.clone()], true);

        assert!(!outcome.all_succeeded());
        assert_eq!(outcome.failures.len(), 1);
        assert!(moved.is_empty(), "no favorite should be reported as migrated when the batch as a whole failed");
        // `good`'s own `Favorite` value is untouched either way (`migrate_all` never mutates its
        // input) — the real thing rollback must undo is the Keychain entry its staging wrote. Checking
        // that directly (as if `good` had already been switched to `Keychain`) proves the rollback
        // actually deleted it, not just that the original in-memory plaintext value still round-trips.
        let good_as_keychain = Favorite { password: SavedSecret::Keychain, ..good };
        assert!(store.resolve_password(&good_as_keychain).is_err(), "the rolled-back favorite's staged Keychain entry must be gone");
    }

    #[test]
    fn tokens_are_cleaned_and_never_shown() {
        let tokens = AccessTokens::from_lines(" staff-word \n\nmusic\r\nstaff-word\n");
        assert_eq!(tokens.as_slice().iter().map(|token| token.as_str()).collect::<Vec<_>>(), ["staff-word", "music"]);
        assert_eq!(AccessTokens::from_lines(&tokens.to_lines()), tokens);
        assert_eq!(format!("{tokens:?}"), "AccessTokens(<2 redacted>)");
    }

    #[test]
    fn a_changed_token_takes_the_place_of_the_old() {
        let after = |old, new| {
            let mut tokens = AccessTokens::from_lines("staff\nmusic");
            tokens.replace(old, new);
            tokens.to_lines().trim_end().to_string()
        };
        assert_eq!(after(None, "new"), "staff\nmusic\nnew");
        assert_eq!(after(Some("STAFF"), "new"), "new\nmusic");
        assert_eq!(after(Some("gone"), "new"), "staff\nmusic\nnew");
        assert_eq!(after(None, "Music"), "staff\nmusic");
        assert_eq!(after(Some("staff"), "music"), "music");
        assert_eq!(after(Some("staff"), "Staff"), "Staff\nmusic");
    }

    #[test]
    fn tokens_are_stored_where_the_password_is() {
        let store = FavoritesStore::at_with_mock();
        let tokens = AccessTokens::from_lines("staff\nmusic");
        let favorite = save_tokens(&store, save(&store, new_favorite(None, Some("pw".into())), None), &tokens);
        assert_eq!(favorite.tokens, SavedSecret::Plaintext("staff\nmusic\n".into()));

        let moved = migrate(&store, &[favorite], true).1.remove(0);
        assert_eq!((&moved.password, &moved.tokens), (&SavedSecret::Keychain, &SavedSecret::Keychain));
        assert_eq!(store.resolve_tokens(&moved).unwrap(), tokens);
        assert_eq!(store.resolve_password(&moved).unwrap(), saved_text("pw"));

        // Editing the favorite keeps them, removing the last one leaves nothing behind.
        let edited = save(&store, new_favorite(Some(moved.id.clone()), None), Some(&moved));
        assert_eq!(store.resolve_tokens(&edited).unwrap(), tokens);
        assert_eq!(save_tokens(&store, edited, &AccessTokens::default()).tokens, SavedSecret::None);
        assert!(store.resolve_tokens(&moved).is_err(), "the Keychain entry is gone");
    }

    #[test]
    fn a_password_does_not_move_when_the_tokens_cannot() {
        let mut favorite = favorite_named("Home");
        favorite.password = SavedSecret::Plaintext("pw".into());
        favorite.tokens = SavedSecret::Plaintext("staff\n".into());
        let store = FavoritesStore::at_with_failing_keychain_for([format!("favorite-{}-tokens", favorite.id)]);
        let (outcome, moved) = migrate(&store, std::slice::from_ref(&favorite), true);
        assert!(!outcome.all_succeeded() && moved.is_empty());
        let as_if_moved = Favorite { password: SavedSecret::Keychain, ..favorite };
        assert!(store.resolve_password(&as_if_moved).is_err(), "the password's staged entry must be gone");
    }

    /// The Keychain keeps what the saved list refers to until the new list is on disk.
    #[test]
    fn migrating_out_of_the_keychain_deletes_only_after_the_list_is_saved() {
        let mock = crate::secret_store::MockSecretStore::new();
        let store = FavoritesStore::at_with_secrets(mock.clone());
        store.set_use_keychain(true);
        let favorite = save(&store, new_favorite(None, Some("hunter2".into())), None);

        let outcome = store.migrate_all(std::slice::from_ref(&favorite), false, |_| Err(std::io::Error::other("the disk is full")));
        assert!(matches!(outcome.failures[..], [FavoritesError::Settings(_)]));
        assert_eq!(store.resolve_password(&favorite).unwrap(), saved_text("hunter2"));
        assert!(store.use_keychain.load(Ordering::Relaxed));

        let outcome = store.migrate_all(std::slice::from_ref(&favorite), false, |_| {
            assert_eq!(mock.len(), 1, "still there while the list is saved");
            mock.fail([crate::secret_store::Operation::Delete]);
            Ok(())
        });
        assert!(outcome.all_succeeded());
        assert!(matches!(outcome.leftovers[..], [FavoritesError::LeftInKeychain(_)]), "a copy that stays is reported");
    }

    #[test]
    fn migrating_into_the_keychain_is_taken_back_when_the_list_cannot_be_saved() {
        use crate::secret_store::Operation;
        let mock = crate::secret_store::MockSecretStore::new();
        let store = FavoritesStore::at_with_secrets(mock.clone());
        let favorite = save(&store, new_favorite(None, Some("hunter2".into())), None);

        let outcome = store.migrate_all(std::slice::from_ref(&favorite), true, |_| Err(std::io::Error::other("the disk is full")));
        assert!(!outcome.all_succeeded());
        assert_eq!(mock.len(), 0);

        mock.fail([Operation::Get]);
        assert!(!migrate(&store, std::slice::from_ref(&favorite), true).0.all_succeeded());
        assert_eq!(mock.len(), 0, "an entry that cannot be read back does not stay");
    }

    #[test]
    fn a_change_that_is_not_saved_gives_the_old_secret_back() {
        let mock = crate::secret_store::MockSecretStore::new();
        let store = FavoritesStore::at_with_secrets(mock.clone());
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("old".into())), None);

        // Another password, no password, and one that goes to the list because the switch is off.
        for (password, in_keychain) in [(Some("new"), true), (None, true), (Some("new"), false)] {
            store.set_use_keychain(in_keychain);
            let change = store.stage(new_favorite(Some(saved.id.clone()), password.map(str::to_string)), Some(&saved), PasswordChange::Replace, None);
            store.undo(change);
            assert_eq!(store.resolve_password(&saved).unwrap(), saved_text("old"), "{password:?} {in_keychain}");
        }

        store.set_use_keychain(true);
        let other = store.stage(new_favorite(None, Some("other".into())), None, PasswordChange::Replace, None);
        assert_eq!(mock.len(), 2);
        store.undo(other);
        assert_eq!(mock.len(), 1, "nothing refers to the entry of a favorite that was not added");
    }

    #[test]
    fn a_password_that_cannot_be_read_can_be_kept() {
        let mock = crate::secret_store::MockSecretStore::new();
        let store = FavoritesStore::at_with_secrets(mock.clone());
        store.set_use_keychain(true);
        let saved = save(&store, new_favorite(None, Some("hunter2".into())), None);

        mock.fail(crate::secret_store::Operation::ALL);
        let renamed = NewFavorite { name: "Renamed".into(), ..new_favorite(Some(saved.id.clone()), None) };
        let renamed = store.commit(store.stage(renamed, Some(&saved), PasswordChange::Keep, None));
        mock.fail([]);

        assert_eq!(renamed.name, "Renamed");
        assert_eq!(store.resolve_password(&renamed).unwrap(), saved_text("hunter2"));
    }

    #[test]
    fn parses_a_minimal_mumble_url() {
        let parsed = parse_mumble_url("mumble://example.org").unwrap();
        assert_eq!(parsed.host, "example.org");
        assert_eq!(parsed.port, 64738);
        assert_eq!(parsed.username, None);
        assert_eq!(parsed.password, None);
        assert_eq!(parsed.name, None);
        assert_eq!(parsed.url, None);
    }

    #[test]
    fn parses_a_full_mumble_url_with_credentials_port_and_query() {
        let parsed = parse_mumble_url("mumble://alice:hunter2@example.org:12345/Root?title=Home&url=https%3A%2F%2Fexample.org").unwrap();
        assert_eq!(parsed.host, "example.org");
        assert_eq!(parsed.port, 12345);
        assert_eq!(parsed.username.as_deref(), Some("alice"));
        assert_eq!(parsed.password.as_ref().map(|password| password.as_str()), Some("hunter2"));
        assert_eq!(parsed.name.as_deref(), Some("Home"));
        assert_eq!(parsed.url.as_deref(), Some("https://example.org"));
    }

    #[test]
    fn username_without_password_has_no_password() {
        let parsed = parse_mumble_url("mumble://alice@example.org").unwrap();
        assert_eq!(parsed.username.as_deref(), Some("alice"));
        assert_eq!(parsed.password, None);
    }

    #[test]
    fn parses_a_bracketed_ipv6_host_with_a_port_and_strips_the_brackets() {
        let parsed = parse_mumble_url("mumble://[::1]:1234").unwrap();
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 1234);
    }

    #[test]
    fn parses_a_bracketed_ipv6_host_without_a_port() {
        let parsed = parse_mumble_url("mumble://[::1]").unwrap();
        assert_eq!(parsed.host, "::1");
        assert_eq!(parsed.port, 64738);
    }

    #[test]
    fn parses_a_bracketed_ipv6_host_with_credentials_path_and_query() {
        let parsed = parse_mumble_url("mumble://alice:pw@[2001:db8::1]:64739/Root/Sub?title=Six").unwrap();
        assert_eq!(parsed.host, "2001:db8::1");
        assert_eq!(parsed.port, 64739);
        assert_eq!(parsed.username.as_deref(), Some("alice"));
        assert_eq!(parsed.password.as_ref().map(|password| password.as_str()), Some("pw"));
        assert_eq!(parsed.name.as_deref(), Some("Six"));

        let parsed = parse_mumble_url("mumble://bob@[2001:db8::1]/chan").unwrap();
        assert_eq!((parsed.host.as_str(), parsed.port), ("2001:db8::1", 64738));
        assert_eq!(parsed.username.as_deref(), Some("bob"));
    }

    #[test]
    fn rejects_malformed_ipv6_hosts() {
        assert_eq!(parse_mumble_url("mumble://[::1"), None, "unclosed bracket");
        assert_eq!(parse_mumble_url("mumble://[::1]1234"), None, "port without a colon");
        assert_eq!(parse_mumble_url("mumble://[::1]:"), None, "empty port");
        assert_eq!(parse_mumble_url("mumble://[not-an-ip]:1"), None, "brackets only hold an IPv6 literal");
        assert_eq!(parse_mumble_url("mumble://::1"), None, "unbracketed IPv6 is ambiguous");
    }

    #[test]
    fn plain_host_with_port_still_parses() {
        let parsed = parse_mumble_url("mumble://192.0.2.7:4000").unwrap();
        assert_eq!((parsed.host.as_str(), parsed.port), ("192.0.2.7", 4000));
    }

    #[test]
    fn rejects_a_non_mumble_scheme() {
        assert_eq!(parse_mumble_url("https://example.org"), None);
    }

    #[test]
    fn rejects_a_url_with_no_host() {
        assert_eq!(parse_mumble_url("mumble://"), None);
    }

    #[test]
    fn rejects_plain_text_with_no_scheme() {
        assert_eq!(parse_mumble_url("just some plain text"), None);
    }

    /// CLAUDE.md rule / review M8: no `Debug` output of a type that carries a saved password may
    /// contain it (`state::settings`'s tests cover the whole `Settings` that embeds the favorites list).
    #[test]
    fn debug_output_never_contains_a_plaintext_password() {
        let secret = "hunter2-very-secret";
        let favorite = Favorite {
            id: "id".into(),
            name: "name".into(),
            host: "example.org".into(),
            port: 64738,
            username: "user".into(),
            password: SavedSecret::Plaintext(secret.into()),
            url: None,
            identity_path: None,
            tokens: SavedSecret::None,
        };
        let parsed = parse_mumble_url(&format!("mumble://user:{secret}@example.org")).unwrap();
        assert_eq!(parsed.password.as_ref().map(|password| password.as_str()), Some(secret));

        for output in [format!("{favorite:?}"), format!("{parsed:?}"), format!("{:#?}", favorite.password)] {
            assert!(!output.contains(secret), "password leaked into Debug output: {output}");
            assert!(output.contains("<redacted>"), "the redaction should be visible: {output}");
        }
    }
}
