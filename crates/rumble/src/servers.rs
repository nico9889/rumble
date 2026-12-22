//! Saved server list (PLAN.md STEP 8): genuinely new territory, not a port — the original Qt client
//! keeps its favorites (`FavoriteServer`, `mumble/src/mumble/Database.h`) in a SQLite `servers` table,
//! password in plaintext, with no per-favorite identity concept at all (its identity/certificate choice
//! is global, in `QSettings`). `rumble` instead keeps the list itself in `state::settings::Settings::
//! favorites` (same TOML file, same save-on-change pattern as every other setting), and — since STEP 7.7
//! already built exactly this machinery for identity private keys — routes each favorite's *password*
//! through the same OS Keychain (`crate::secret_store`), behind its own opt-in toggle
//! (`Settings::use_keychain_for_servers`, independent of `use_keychain_for_identities`).
//!
//! [`Favorite::password`]'s [`FavoritePassword`] variant marks where a given favorite's password
//! currently lives — the struct-field equivalent of `identity::store`'s file-extension trick, since
//! there's no separate file per favorite to carry that information on. [`FavoritesStore`] holds only the
//! Keychain backend and the current toggle state; the favorites *list* itself is data the caller reads
//! from and writes back to `state::SettingsStore` — see [`FavoritesStore::migrate_all`]'s own doc for why
//! it takes and returns plain `Favorite` values instead of owning the list itself.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};

use zeroize::Zeroizing;

use serde::{Deserialize, Serialize};

use crate::secret_store::{KeyringSecretStore, SecretStore, SecretStoreError};

/// Where a [`Favorite`]'s password currently lives — marks the format the same way `identity::store`'s
/// `.p12`/`.cert` file extension does, just as a struct field instead (there's no per-favorite file to
/// carry it on: every favorite lives inside the one `Settings::favorites` `Vec`).
///
/// `Debug` is hand-written and redacts the plaintext password (CLAUDE.md rule, review M8), which also
/// keeps `Favorite`'s and `state::Settings`'s derived `Debug` free of it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub enum FavoritePassword {
    /// No password saved — the connect flow prompts for one, or connects without one, same as leaving
    /// the field blank in the original client's own `ConnectDialogEdit`.
    None,
    /// Stored in cleartext, right here in `settings.toml` — the default until the user opts into the
    /// Keychain (`Settings::use_keychain_for_servers`), matching the original client's own plaintext
    /// SQLite column.
    Plaintext(String),
    /// Stored in the OS Keychain, under `FavoritesStore::keychain_id(&favorite.id)`.
    Keychain,
}

impl std::fmt::Debug for FavoritePassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FavoritePassword::None => f.write_str("None"),
            FavoritePassword::Plaintext(_) => f.write_str("Plaintext(<redacted>)"),
            FavoritePassword::Keychain => f.write_str("Keychain"),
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
    pub password: FavoritePassword,
    pub url: Option<String>,
    /// The identity (`identity::StoredIdentity::path`) to present when connecting to this favorite,
    /// overriding the globally active one — `None` falls back to whichever identity is currently active
    /// (`state::Settings::active_identity_path`), same as the original client's own single global
    /// certificate (see [`NewFavorite::effective_identity_path`]'s own doc for why). A rumble-only addition:
    /// the original client has no per-server identity concept at all (see this module's own doc).
    pub identity_path: Option<PathBuf>,
}

impl Favorite {
    /// The favorite as a server to connect to or save, with `password`, which its own field may only point to.
    pub fn with_password(self, password: Option<String>) -> NewFavorite {
        NewFavorite {
            id: Some(self.id),
            name: self.name,
            host: self.host,
            port: self.port,
            username: self.username,
            password: password.map(Zeroizing::new),
            url: self.url,
            identity_path: self.identity_path,
        }
    }
}

/// The fields [`FavoritesStore::save`] needs — grouped into one struct rather than an 8-argument method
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
}

impl std::fmt::Display for FavoritesError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FavoritesError::Secret(e) => write!(f, "secret store error: {e}"),
            FavoritesError::KeychainVerificationFailed => {
                write!(f, "the Keychain entry written during migration could not be read back correctly")
            }
        }
    }
}

impl std::error::Error for FavoritesError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            FavoritesError::Secret(e) => Some(e),
            FavoritesError::KeychainVerificationFailed => None,
        }
    }
}

impl From<SecretStoreError> for FavoritesError {
    fn from(e: SecretStoreError) -> Self {
        FavoritesError::Secret(e)
    }
}

/// The result of a whole [`FavoritesStore::migrate_all`] pass — a type alias over the same generic
/// driver `identity::MigrationOutcome` uses, see `crate::migration`'s doc.
pub type MigrationOutcome = crate::migration::MigrationOutcome<Favorite, FavoritesError>;

/// One favorite staged for a password migration — `original`/`migrated` are the full before/after
/// `Favorite` values (never touched in `Settings` until commit), mirroring `identity::store::
/// StagedMigration`'s "stage produces the new copy, doesn't touch the old one" shape, just as in-memory
/// values instead of files.
struct StagedFavoriteMigration {
    id: String,
    original: Favorite,
    migrated: Favorite,
}

/// Holds the Keychain backend and the current "new favorites' passwords go to the Keychain" toggle —
/// *not* the favorites list itself, which lives in `state::SettingsStore` (see this module's own doc for
/// why). Mirrors `identity::IdentityStore`'s `secrets`/`use_keychain` shape exactly, one level removed
/// from any actual list storage.
pub struct FavoritesStore {
    secrets: Box<dyn SecretStore>,
    use_keychain: AtomicBool,
}

impl FavoritesStore {
    /// The real Keychain backend, sharing the same "service" name `identity::IdentityStore` uses —
    /// favorite ids and identity ids never collide (`favorite-<uuid>` vs `identity-<nanos>`), so one
    /// shared service is fine, same as two unrelated apps sharing one Keychain "service" grouping would
    /// be. `use_keychain` starts `false`, same as `IdentityStore::open` — callers must seed it from
    /// `Settings::use_keychain_for_servers` explicitly (see that field's own doc).
    pub fn open() -> Self {
        let secrets = KeyringSecretStore::new(crate::app_identity::keychain_service_name());
        Self { secrets: Box::new(secrets), use_keychain: AtomicBool::new(false) }
    }

    #[cfg(test)]
    pub(crate) fn at_with_mock() -> Self {
        Self { secrets: Box::new(crate::secret_store::MockSecretStore::new()), use_keychain: AtomicBool::new(false) }
    }

    #[cfg(test)]
    pub(crate) fn at_with_poisoned_keychain() -> Self {
        Self { secrets: Box::new(crate::secret_store::MockSecretStore::poisoned()), use_keychain: AtomicBool::new(false) }
    }

    #[cfg(test)]
    pub(crate) fn at_with_failing_keychain_for(ids: impl IntoIterator<Item = String>) -> Self {
        Self { secrets: Box::new(crate::secret_store::MockSecretStore::failing_for(ids)), use_keychain: AtomicBool::new(false) }
    }

    pub fn set_use_keychain(&self, enabled: bool) {
        self.use_keychain.store(enabled, Ordering::Relaxed);
    }

    fn keychain_id(id: &str) -> String {
        format!("favorite-{id}")
    }

    /// Creates or updates a favorite: `id` is `None` for a new favorite (a fresh UUID v4 is minted) or
    /// `Some(existing.id)` to edit one in place. `password` is whatever the form's password field
    /// currently holds (blank means "no password"), stored according to whichever mode is currently
    /// active — falls back to plaintext if the Keychain write fails, same "never let a save fail
    /// outright" precedent as `IdentityStore::save`. Any previous Keychain entry for this id is deleted
    /// first (best-effort), so switching a favorite from a Keychain-stored password to none or to
    /// plaintext never leaves an orphaned Keychain entry behind.
    pub fn save(&self, new: NewFavorite) -> Favorite {
        let id = new.id.unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
        let _ = self.secrets.delete_secret(&Self::keychain_id(&id));
        let password = self.store_password(&id, new.password);
        Favorite { id, name: new.name, host: new.host, port: new.port, username: new.username, password, url: new.url, identity_path: new.identity_path }
    }

    fn store_password(&self, id: &str, password: Option<Zeroizing<String>>) -> FavoritePassword {
        let Some(password) = password.filter(|p| !p.is_empty()) else { return FavoritePassword::None };
        if self.use_keychain.load(Ordering::Relaxed) {
            match self.secrets.set_secret(&Self::keychain_id(id), password.as_bytes()) {
                Ok(()) => return FavoritePassword::Keychain,
                Err(e) => {
                    tracing::warn!("system Keychain unavailable ({e}), falling back to plaintext storage for this favorite's password");
                }
            }
        }
        FavoritePassword::Plaintext(password.to_string())
    }

    /// Deletes a favorite's Keychain entry, if it has one — best-effort, same "the primary record lives
    /// elsewhere" reasoning as `IdentityStore::delete`'s own Keychain cleanup (the primary record here is
    /// `Settings::favorites` itself, which the caller removes this entry from separately).
    pub fn remove(&self, favorite: &Favorite) {
        if matches!(favorite.password, FavoritePassword::Keychain) {
            let _ = self.secrets.delete_secret(&Self::keychain_id(&favorite.id));
        }
    }

    /// Resolves a favorite's actual password (for connecting, or for prefilling an edit form) —
    /// transparent for `None`/`Plaintext`, reads the Keychain for `Keychain`.
    pub fn resolve_password(&self, favorite: &Favorite) -> Result<Option<String>, FavoritesError> {
        match &favorite.password {
            FavoritePassword::None => Ok(None),
            FavoritePassword::Plaintext(password) => Ok(Some(password.clone())),
            FavoritePassword::Keychain => {
                let bytes = self.secrets.get_secret(&Self::keychain_id(&favorite.id))?;
                Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
            }
        }
    }

    /// Bulk-migrates every favorite in `favorites` whose password doesn't already match `use_keychain`,
    /// atomically — same all-or-nothing guarantee as `identity::IdentityStore::migrate_all` (see that
    /// method's own doc for the full reasoning; `crate::migration::run` is the shared driver both now
    /// use). Returns the updated `Favorite` values that moved (`MigrationOutcome::migrated`) — **the
    /// caller is responsible for splicing these back into the full `Settings::favorites` list (matching
    /// by `id`) and persisting it**, only once `all_succeeded()` is true, and for calling
    /// [`Self::set_use_keychain`] to match. This store never holds the list itself (see this module's own
    /// doc), so unlike `IdentityStore` there's no directory to re-scan afterward.
    pub fn migrate_all(&self, favorites: &[Favorite], use_keychain: bool) -> MigrationOutcome {
        let candidates: Vec<Favorite> = favorites
            .iter()
            .filter(|f| {
                matches!(
                    (use_keychain, &f.password),
                    (true, FavoritePassword::Plaintext(_)) | (false, FavoritePassword::Keychain)
                )
            })
            .cloned()
            .collect();

        let outcome = crate::migration::run(
            candidates,
            |f: &Favorite| {
                let result = self.stage_migrate(f, use_keychain);
                if let Err(e) = &result {
                    tracing::warn!("failed to stage password migration for favorite '{}': {e}", f.name);
                }
                result
            },
            |s: &StagedFavoriteMigration| self.commit_staged(s),
            |s: &StagedFavoriteMigration| self.rollback_staged(s),
        );

        if outcome.all_succeeded() {
            self.set_use_keychain(use_keychain);
        }
        outcome
    }

    /// Stages one favorite's password move: reads the plaintext (from the favorite itself, or from the
    /// Keychain if moving *out* of it), and — only when moving *into* the Keychain — writes and verifies
    /// the new entry. Never touches the favorite's existing storage (its `Settings` entry is untouched
    /// until commit; its existing Keychain entry, if any, is only ever read here, never deleted) — see
    /// [`Self::migrate_all`]'s doc for why.
    fn stage_migrate(&self, favorite: &Favorite, use_keychain: bool) -> Result<StagedFavoriteMigration, FavoritesError> {
        let id = &favorite.id;
        let plaintext = match &favorite.password {
            FavoritePassword::Plaintext(p) if use_keychain => p.clone(),
            FavoritePassword::Keychain if !use_keychain => {
                String::from_utf8_lossy(&self.secrets.get_secret(&Self::keychain_id(id))?).into_owned()
            }
            _ => unreachable!("migrate_all only stages favorites whose password doesn't already match the target mode"),
        };

        let mut migrated = favorite.clone();
        if use_keychain {
            self.secrets.set_secret(&Self::keychain_id(id), plaintext.as_bytes())?;
            if self.secrets.get_secret(&Self::keychain_id(id))? != plaintext.as_bytes() {
                let _ = self.secrets.delete_secret(&Self::keychain_id(id));
                return Err(FavoritesError::KeychainVerificationFailed);
            }
            migrated.password = FavoritePassword::Keychain;
        } else {
            migrated.password = FavoritePassword::Plaintext(plaintext);
        }
        Ok(StagedFavoriteMigration { id: id.clone(), original: favorite.clone(), migrated })
    }

    /// Finishes a successfully staged migration: deletes the now-redundant Keychain entry if the
    /// favorite used to have one (moving out of the Keychain) — best-effort, same reasoning as
    /// `identity::store::IdentityStore::commit_staged`. Moving *into* the Keychain needs no extra cleanup
    /// here: the favorite's old plaintext value only ever lived in `Settings`, and the caller overwrites
    /// that field when it persists the returned `Favorite` — there's no separate "old copy" to delete
    /// the way `identity::store` must `remove_file` an old `.p12`.
    fn commit_staged(&self, staged: &StagedFavoriteMigration) -> Favorite {
        if matches!(staged.original.password, FavoritePassword::Keychain) {
            let _ = self.secrets.delete_secret(&Self::keychain_id(&staged.id));
        }
        staged.migrated.clone()
    }

    /// Undoes a staged migration that must not be committed: deletes the Keychain entry this favorite's
    /// own staging just wrote, if moving into the Keychain wrote one at all. Moving *out* of the Keychain
    /// only ever read a secret during staging (never wrote or deleted anything), so there's nothing to
    /// roll back in that direction — mirrors `identity::store::IdentityStore::rollback_staged`.
    fn rollback_staged(&self, staged: &StagedFavoriteMigration) {
        if matches!(staged.migrated.password, FavoritePassword::Keychain) {
            let _ = self.secrets.delete_secret(&Self::keychain_id(&staged.id));
        }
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
    pub password: Option<String>,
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
            Some((user, pass)) => (Some(percent_decode(user)), Some(percent_decode(pass))),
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

    fn favorite_named(name: &str) -> Favorite {
        Favorite {
            id: uuid::Uuid::new_v4().to_string(),
            name: name.to_string(),
            host: "example.org".to_string(),
            port: 64738,
            username: "tester".to_string(),
            password: FavoritePassword::None,
            url: None,
            identity_path: None,
        }
    }

    #[test]
    fn save_with_no_password_stores_none() {
        let store = FavoritesStore::at_with_mock();
        let saved = store.save(new_favorite(None, None));
        assert_eq!(saved.password, FavoritePassword::None);
    }

    #[test]
    fn save_with_keychain_disabled_stores_plaintext() {
        let store = FavoritesStore::at_with_mock();
        let saved = store.save(new_favorite(None, Some("hunter2".into())));
        assert_eq!(saved.password, FavoritePassword::Plaintext("hunter2".into()));
    }

    #[test]
    fn save_with_keychain_enabled_round_trips_through_the_keychain() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = store.save(new_favorite(None, Some("hunter2".into())));
        assert_eq!(saved.password, FavoritePassword::Keychain);
        assert_eq!(store.resolve_password(&saved).unwrap(), Some("hunter2".into()));
    }

    #[test]
    fn save_falls_back_to_plaintext_when_the_keychain_is_unreachable() {
        let store = FavoritesStore::at_with_poisoned_keychain();
        store.set_use_keychain(true);
        let saved = store.save(new_favorite(None, Some("hunter2".into())));
        assert_eq!(saved.password, FavoritePassword::Plaintext("hunter2".into()));
    }

    #[test]
    fn editing_a_favorite_replaces_its_previous_keychain_entry() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = store.save(new_favorite(None, Some("old".into())));

        let edited = store.save(new_favorite(Some(saved.id.clone()), Some("new".into())));

        assert_eq!(edited.id, saved.id);
        assert_eq!(store.resolve_password(&edited).unwrap(), Some("new".into()));
    }

    #[test]
    fn remove_deletes_the_keychain_entry() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let saved = store.save(new_favorite(None, Some("hunter2".into())));

        store.remove(&saved);

        assert!(store.resolve_password(&saved).is_err(), "the Keychain entry should be gone");
    }

    #[test]
    fn migrate_all_moves_plaintext_passwords_into_the_keychain() {
        let store = FavoritesStore::at_with_mock();
        let mut favorite = favorite_named("Home");
        favorite.password = FavoritePassword::Plaintext("hunter2".into());

        let outcome = store.migrate_all(&[favorite.clone()], true);

        assert!(outcome.all_succeeded());
        assert_eq!(outcome.migrated.len(), 1);
        assert_eq!(outcome.migrated[0].password, FavoritePassword::Keychain);
        assert_eq!(store.resolve_password(&outcome.migrated[0]).unwrap(), Some("hunter2".into()));
    }

    #[test]
    fn migrate_all_moves_keychain_passwords_back_to_plaintext() {
        let store = FavoritesStore::at_with_mock();
        store.set_use_keychain(true);
        let favorite = store.save(new_favorite(None, Some("hunter2".into())));
        assert_eq!(favorite.password, FavoritePassword::Keychain);

        let outcome = store.migrate_all(&[favorite], false);

        assert!(outcome.all_succeeded());
        assert_eq!(outcome.migrated.len(), 1);
        assert_eq!(outcome.migrated[0].password, FavoritePassword::Plaintext("hunter2".into()));
    }

    #[test]
    fn migrate_all_is_a_noop_when_nothing_needs_moving() {
        let store = FavoritesStore::at_with_mock();
        let mut favorite = favorite_named("Home");
        favorite.password = FavoritePassword::None;

        let outcome = store.migrate_all(&[favorite], true);

        assert!(outcome.all_succeeded());
        assert!(outcome.migrated.is_empty());
    }

    #[test]
    fn migrate_all_reports_a_failure_instead_of_hiding_it() {
        let store = FavoritesStore::at_with_poisoned_keychain();
        let mut favorite = favorite_named("Home");
        favorite.password = FavoritePassword::Plaintext("hunter2".into());

        let outcome = store.migrate_all(&[favorite], true);

        assert!(!outcome.all_succeeded());
        assert_eq!(outcome.failures.len(), 1);
        assert!(outcome.migrated.is_empty());
    }

    /// Same atomicity guarantee as `identity::store`'s own test of the same name: one favorite failing
    /// to migrate must roll back every favorite in the same batch, not just the one that failed.
    #[test]
    fn migrate_all_rolls_back_every_favorite_if_even_one_fails() {
        let mut good = favorite_named("Good");
        good.password = FavoritePassword::Plaintext("good-pw".into());
        let mut bad = favorite_named("Bad");
        bad.password = FavoritePassword::Plaintext("bad-pw".into());
        let bad_id = bad.id.clone();

        let store = FavoritesStore::at_with_failing_keychain_for([format!("favorite-{bad_id}")]);
        let outcome = store.migrate_all(&[good.clone(), bad.clone()], true);

        assert!(!outcome.all_succeeded());
        assert_eq!(outcome.failures.len(), 1);
        assert!(outcome.migrated.is_empty(), "no favorite should be reported as migrated when the batch as a whole failed");
        // `good`'s own `Favorite` value is untouched either way (`migrate_all` never mutates its
        // input) — the real thing rollback must undo is the Keychain entry its staging wrote. Checking
        // that directly (as if `good` had already been switched to `Keychain`) proves the rollback
        // actually deleted it, not just that the original in-memory plaintext value still round-trips.
        let good_as_keychain = Favorite { password: FavoritePassword::Keychain, ..good };
        assert!(store.resolve_password(&good_as_keychain).is_err(), "the rolled-back favorite's staged Keychain entry must be gone");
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
        assert_eq!(parsed.password.as_deref(), Some("hunter2"));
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
        assert_eq!(parsed.password.as_deref(), Some("pw"));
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
            password: FavoritePassword::Plaintext(secret.into()),
            url: None,
            identity_path: None,
        };
        let parsed = parse_mumble_url(&format!("mumble://user:{secret}@example.org")).unwrap();
        assert_eq!(parsed.password.as_deref(), Some(secret));

        for output in [format!("{favorite:?}"), format!("{parsed:?}"), format!("{:#?}", favorite.password)] {
            assert!(!output.contains(secret), "password leaked into Debug output: {output}");
            assert!(output.contains("<redacted>"), "the redaction should be visible: {output}");
        }
    }
}
