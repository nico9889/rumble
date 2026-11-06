//! Storage representation for a single key + modifiers combination captured from a real keypress
//! (`ui::keystroke_capture::KeystrokeCapture`). Introduced to replace `Settings::ptt_key`'s former
//! plain `String` (STEP 7.1's own hold-to-talk key, no modifier support, no validation that the typed
//! text was even a real key name) — kept as its own small module rather than folded into
//! `state::settings` since the Shortcuts settings page (next STEP) will store more than one of these.

use gpui::Modifiers;
use serde::{Deserialize, Serialize};

/// A key name (lowercased, matching `gpui::Keystroke.key`) plus the modifier keys held down at the
/// same time. `gpui::Modifiers` is reused as-is rather than re-declared: it already derives
/// `Serialize`/`Deserialize` with `#[serde(default)]` on every field, so it round-trips through TOML
/// and tolerates an older file missing individual modifier fields, same rationale as `Settings`'s own
/// container-level `#[serde(default)]`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct KeyCombo {
    pub key: String,
    #[serde(default)]
    pub modifiers: Modifiers,
}

impl KeyCombo {
    /// A combo with no modifiers held — the STEP 7.1 default shape (a bare key like `"f8"`), kept
    /// working identically now that modifiers exist: an empty `Modifiers` matches an unmodified
    /// keypress exactly as the old plain-string comparison did.
    pub fn bare(key: impl Into<String>) -> Self {
        Self { key: key.into(), modifiers: Modifiers::default() }
    }

    /// Whether a real `gpui::Keystroke` (from a key-down/up event) matches this combo — the key name
    /// case-insensitively (same convention the STEP 7.1 plain-string matching used) and every modifier
    /// exactly.
    pub fn matches(&self, keystroke: &gpui::Keystroke) -> bool {
        self.key.eq_ignore_ascii_case(&keystroke.key) && self.modifiers == keystroke.modifiers
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keystroke(key: &str, modifiers: Modifiers) -> gpui::Keystroke {
        gpui::Keystroke { modifiers, key: key.to_string(), key_char: None }
    }

    #[test]
    fn bare_combo_has_no_modifiers() {
        let combo = KeyCombo::bare("f8");
        assert_eq!(combo.key, "f8");
        assert_eq!(combo.modifiers, Modifiers::default());
    }

    #[test]
    fn matches_is_case_insensitive_on_the_key() {
        let combo = KeyCombo::bare("f8");
        assert!(combo.matches(&keystroke("F8", Modifiers::default())));
    }

    #[test]
    fn matches_requires_identical_modifiers() {
        let combo = KeyCombo { key: "a".to_string(), modifiers: Modifiers { control: true, ..Default::default() } };
        assert!(!combo.matches(&keystroke("a", Modifiers::default())));
        assert!(combo.matches(&keystroke("a", Modifiers { control: true, ..Default::default() })));
    }

    #[test]
    fn matches_rejects_an_unrecorded_extra_modifier() {
        let combo = KeyCombo::bare("f8");
        assert!(!combo.matches(&keystroke("f8", Modifiers { shift: true, ..Default::default() })));
    }

    #[test]
    fn a_combo_round_trips_through_toml() {
        let combo = KeyCombo { key: "f8".to_string(), modifiers: Modifiers { control: true, shift: true, ..Default::default() } };
        let toml = toml::to_string(&combo).unwrap();
        let parsed: KeyCombo = toml::from_str(&toml).unwrap();
        assert_eq!(parsed, combo);
    }
}
