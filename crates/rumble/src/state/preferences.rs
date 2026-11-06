//! In-memory UI preferences (STEP 5.2) — no persisted settings system exists yet (PLAN.md STEP 9 owns
//! config persistence); these reset to their defaults every run. Kept as a `gpui::Global` so any view can
//! read/write it without threading a value through every constructor, the same pattern `gpui_component`
//! itself uses for `Theme`/`ThemeRegistry`.

use gpui::Global;

/// Whether clicking an external link in chat shows a confirmation dialog first. Defaults to `true`
/// (warn) — a user can turn it off from the dialog's own "don't ask me again" checkbox for the rest of
/// this session; STEP 9's future settings dialog is expected to expose (and persist) the same flag.
pub struct LinkWarningPreference {
    pub warn_on_external_link: bool,
}

impl Default for LinkWarningPreference {
    fn default() -> Self {
        Self { warn_on_external_link: true }
    }
}

impl Global for LinkWarningPreference {}
