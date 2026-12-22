//! STEP 9: the general, unified local-keybinding framework — replaces STEP 7.1/7.2's dedicated
//! `Settings::ptt_key` field with a single `Settings::shortcuts: BTreeMap<ShortcutAction, KeyCombo>`
//! covering every bindable action, PTT included. See PLAN.md's STEP 9 entry for the full design
//! record (unification decision, focus-suppression, conflict handling).

use serde::{Deserialize, Serialize};

/// How an action's binding is triggered. Fixed per [`ShortcutAction`] variant (see
/// [`ShortcutAction::trigger_kind`]) — not user-configurable, since it reflects what the action
/// actually *does*, not a preference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TriggerKind {
    /// Fires once on key-down (the true press edge, not OS auto-repeat) and again on key-up —
    /// `PushToTalk`'s own semantics, unchanged from STEP 6b/7.1: engage on down, release on up.
    Hold,
    /// Fires once on key-down (the true press edge) and does nothing on key-up — every other action.
    Press,
}

/// Every locally-bindable action (PLAN.md STEP 9). Deliberately scoped to actions that already have a
/// real feature behind them in `rumble` today — see PLAN.md's STEP 9 entry and `MISSING_FEATURES.md`
/// for the actions from the original client's `GlobalShortcutType` left out because the underlying
/// feature doesn't exist (quick-send presets, tray). The keys to whisper, shout, listen and join are
/// [`TargetKey`](crate::state::TargetKey)s.
///
/// `Ord`/`PartialOrd` (derived from declaration order) only matter for `BTreeMap` iteration order on
/// the Shortcuts settings page — not a meaningful ranking otherwise.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ShortcutAction {
    PushToTalk,
    MuteSelf,
    DeafenSelf,
    ToggleTalkingUi,
    ServerDisconnect,
    OpenSettings,
    CycleTransmitMode,
    /// STEP 9.8: the chat log's "Clear" (its context menu item, STEP 8.1) as a bindable action. Unbound by
    /// default, like every action but push-to-talk. Declared last so existing settings keep their order.
    ClearLog,
    /// Silences the microphone while held.
    PushToMute,
    VolumeUp,
    VolumeDown,
}

impl ShortcutAction {
    /// Every action, in the order they should list on the Shortcuts settings page.
    pub const ALL: [ShortcutAction; 11] = [
        ShortcutAction::PushToTalk,
        ShortcutAction::MuteSelf,
        ShortcutAction::DeafenSelf,
        ShortcutAction::ToggleTalkingUi,
        ShortcutAction::ServerDisconnect,
        ShortcutAction::OpenSettings,
        ShortcutAction::CycleTransmitMode,
        ShortcutAction::ClearLog,
        ShortcutAction::PushToMute,
        ShortcutAction::VolumeUp,
        ShortcutAction::VolumeDown,
    ];

    pub fn trigger_kind(self) -> TriggerKind {
        match self {
            ShortcutAction::PushToTalk | ShortcutAction::PushToMute => TriggerKind::Hold,
            ShortcutAction::MuteSelf
            | ShortcutAction::DeafenSelf
            | ShortcutAction::ToggleTalkingUi
            | ShortcutAction::ServerDisconnect
            | ShortcutAction::OpenSettings
            | ShortcutAction::CycleTransmitMode
            | ShortcutAction::ClearLog
            | ShortcutAction::VolumeUp
            | ShortcutAction::VolumeDown => TriggerKind::Press,
        }
    }

    /// Label shown on the Shortcuts settings page.
    pub fn label(self) -> &'static str {
        match self {
            ShortcutAction::PushToTalk => "Push-to-talk",
            ShortcutAction::MuteSelf => "Mute self",
            ShortcutAction::DeafenSelf => "Deafen self",
            ShortcutAction::ToggleTalkingUi => "Toggle Talking UI",
            ShortcutAction::ServerDisconnect => "Disconnect",
            ShortcutAction::OpenSettings => "Open Settings",
            ShortcutAction::CycleTransmitMode => "Cycle transmit mode",
            ShortcutAction::ClearLog => "Clear chat log",
            ShortcutAction::PushToMute => "Push-to-mute",
            ShortcutAction::VolumeUp => "Volume up",
            ShortcutAction::VolumeDown => "Volume down",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_talking_and_muting_act_while_held() {
        for action in ShortcutAction::ALL {
            let expected = if matches!(action, ShortcutAction::PushToTalk | ShortcutAction::PushToMute) { TriggerKind::Hold } else { TriggerKind::Press };
            assert_eq!(action.trigger_kind(), expected, "{action:?}");
        }
    }

    #[test]
    fn every_action_has_a_distinct_label() {
        let labels: std::collections::BTreeSet<_> = ShortcutAction::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(labels.len(), ShortcutAction::ALL.len());
    }

    #[test]
    fn a_shortcut_action_round_trips_through_toml_as_a_map_key() {
        use std::collections::BTreeMap;
        let mut map = BTreeMap::new();
        map.insert(ShortcutAction::MuteSelf, crate::state::KeyCombo::bare("m"));
        map.insert(ShortcutAction::ClearLog, crate::state::KeyCombo::bare("f12"));
        let toml = toml::to_string(&map).unwrap();
        let parsed: BTreeMap<ShortcutAction, crate::state::KeyCombo> = toml::from_str(&toml).unwrap();
        assert_eq!(parsed, map);
    }
}
