//! Shared per-user TOML config file helpers — `state::settings::SettingsStore` and
//! `net::trust_store::TrustStore` used to each hand-roll an identical copy of "resolve a path under
//! `directories::ProjectDirs`" and "best-effort serialize-and-write, warn and give up on any error"
//! (found duplicated verbatim during a `/simplify` pass). Neither store shares an on-disk *format*
//! (`Settings` vs a plain `BTreeMap<String, String>`) or lifecycle with the other — only this
//! resolve-path/save-best-effort shape is common, so that's all this module holds.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Resolves `filename` under this app's per-user config directory (same `directories::ProjectDirs`
/// identifier every per-user rumble file already uses), or `None` if the home directory can't be
/// resolved at all — callers degrade to defaults/in-memory-only in that case, same as every existing
/// caller already did before this was factored out.
pub fn default_path(filename: &str) -> Option<PathBuf> {
    Some(default_dir()?.join(filename))
}

/// Serializes `value` as pretty TOML and writes it through [`crate::secure_fs::write_private`]
/// (atomic, 0600 file, missing directories 0700). When `path` lies directly in rumble's own config
/// directory, that directory is also tightened to 0700 (older versions created it with the umask
/// default). Errors are returned, for callers that must not lose data silently (the TLS pin store).
pub fn write_pretty_toml<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    let contents = toml::to_string_pretty(value).map_err(std::io::Error::other)?;
    crate::secure_fs::write_private(path, contents.as_bytes())?;
    if let Some(parent) = path.parent() {
        if default_dir().as_deref() == Some(parent) {
            if let Err(e) = crate::secure_fs::restrict_dir(parent) {
                tracing::warn!("failed to restrict the permissions of {}: {e}", parent.display());
            }
        }
    }
    Ok(())
}

/// Best-effort save over [`write_pretty_toml`]: any failure (read-only filesystem, serialization
/// error) is logged and swallowed, never surfaced to the caller. `what` names the file for the warning
/// message (e.g. `"settings"`). A `None` path (home directory couldn't be resolved) is a silent no-op,
/// matching the "never block on a missing home directory" precedent shared by every per-user store.
pub fn save_pretty_toml<T: Serialize>(path: Option<&Path>, value: &T, what: &str) {
    let Some(path) = path else { return };
    if let Err(e) = write_pretty_toml(path, value) {
        tracing::warn!("failed to save {what}: {e}");
    }
}

/// rumble's own per-user config directory, if a home directory can be resolved.
fn default_dir() -> Option<PathBuf> {
    let (qualifier, organization, application) = crate::app_identity::PROJECT_DIRS_IDENTIFIER;
    Some(directories::ProjectDirs::from(qualifier, organization, application)?.config_dir().to_path_buf())
}
