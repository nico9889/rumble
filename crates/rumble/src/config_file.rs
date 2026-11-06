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
    let (qualifier, organization, application) = crate::app_identity::PROJECT_DIRS_IDENTIFIER;
    let project_dirs = directories::ProjectDirs::from(qualifier, organization, application)?;
    Some(project_dirs.config_dir().join(filename))
}

/// Best-effort save: creates the parent directory if needed, serializes `value` as pretty TOML, and
/// writes it — any failure (read-only filesystem, serialization error) is logged and swallowed, never
/// surfaced to the caller. `what` names the file for the warning message (e.g. `"settings"`, `"trust
/// store"`). A `None` path (home directory couldn't be resolved) is a silent no-op, matching the
/// "never block on a missing home directory" precedent shared by every per-user store in this crate.
pub fn save_pretty_toml<T: Serialize>(path: Option<&Path>, value: &T, what: &str) {
    let Some(path) = path else { return };
    if let Some(parent) = path.parent() {
        if let Err(e) = std::fs::create_dir_all(parent) {
            tracing::warn!("failed to create the {what} directory: {e}");
            return;
        }
    }
    match toml::to_string_pretty(value) {
        Ok(contents) => {
            if let Err(e) = std::fs::write(path, contents) {
                tracing::warn!("failed to save {what}: {e}");
            }
        }
        Err(e) => tracing::warn!("failed to serialize {what}: {e}"),
    }
}
