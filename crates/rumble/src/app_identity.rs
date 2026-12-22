//! `rumble`'s own reverse-domain identifier for `directories::ProjectDirs` — a single source of truth
//! shared by every module that resolves an OS-standard per-user directory (`identity::store`,
//! `state::settings`, and STEP 7.7's Keychain storage), so a future domain change only needs updating
//! here. Uses `nico9889.me`, a domain the project's owner actually controls — a prior version used
//! `info.mumble` (the upstream Mumble project's domain), which this project has no claim to.

/// `(qualifier, organization, application)` for `directories::ProjectDirs::from`. Split so macOS's
/// joined `qualifier.organization.application` bundle-style id reads as `me.nico9889.rumble` (no
/// duplicated `rumble` segment) and Windows's `organization\application` path reads as
/// `nico9889\rumble` — see `directories::ProjectDirs::from`'s own doc comment for how each field maps
/// per platform (Linux uses only `application`, Windows ignores `qualifier` entirely).
pub const PROJECT_DIRS_IDENTIFIER: (&str, &str, &str) = ("me", "nico9889", "rumble");

/// The same as one reverse-domain string, `me.nico9889.rumble`. Every window carries it, and the files in `packaging/` have it as
/// their name: a Linux desktop finds the name and the icon of a window through it.
pub fn identifier() -> String {
    let (qualifier, organization, application) = PROJECT_DIRS_IDENTIFIER;
    format!("{qualifier}.{organization}.{application}")
}

/// The reverse-domain string (`me.nico9889.rumble`) used as `secret_store::KeyringSecretStore`'s
/// Keychain "service" name (STEP 7.7, shared with STEP 8's `servers::FavoritesStore`) — built from the
/// same [`PROJECT_DIRS_IDENTIFIER`] tuple so the two identifiers can never drift apart.
pub fn keychain_service_name() -> String {
    identifier()
}
