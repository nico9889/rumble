//! What rumble offers to the desktop as shortcuts that work in every program, and what the desktop's reports of the keys mean.
//! `crate::global_shortcuts` carries it out.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use super::{KeyCombo, Settings, ShortcutAction, TargetAction, TriggerKind};

/// An action that a key can start in every program.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub enum GlobalAction {
    Shortcut(ShortcutAction),
    /// The [`TargetKey`](super::TargetKey) with this id.
    Target(String),
}

/// The start of the names of the keys for users and channels.
const TARGET: &str = "target-";

/// The actions that make sense without looking at rumble, with their names for the desktop. It remembers the keys by these
/// names, so they must stay as they are.
const EVERYWHERE: [(ShortcutAction, &str); 9] = [
    (ShortcutAction::PushToTalk, "push-to-talk"),
    (ShortcutAction::PushToMute, "push-to-mute"),
    (ShortcutAction::MuteSelf, "mute"),
    (ShortcutAction::DeafenSelf, "deafen"),
    (ShortcutAction::VolumeUp, "volume-up"),
    (ShortcutAction::VolumeDown, "volume-down"),
    (ShortcutAction::ToggleTalkingUi, "talking-ui"),
    (ShortcutAction::CycleTransmitMode, "transmit-mode"),
    (ShortcutAction::ServerDisconnect, "disconnect"),
];

impl GlobalAction {
    /// The action that has this name in an [`Offer`].
    pub fn from_name(name: &str) -> Option<Self> {
        let shortcut = EVERYWHERE.iter().find(|(_, known)| *known == name).map(|(action, _)| Self::Shortcut(*action));
        shortcut.or_else(|| name.strip_prefix(TARGET).map(|id| Self::Target(id.to_string())))
    }

    /// Whether the action lasts as long as its key is held.
    pub fn is_held(&self, settings: &Settings) -> bool {
        match self {
            Self::Shortcut(action) => action.trigger_kind() == TriggerKind::Hold,
            Self::Target(id) => settings.target_keys.iter().any(|key| key.id == *id && matches!(key.action, TargetAction::Speak(_))),
        }
    }
}

/// One line of the list that the desktop shows to the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub name: String,
    pub description: String,
    /// The key that rumble would like, as the desktop writes it.
    pub wish: Option<String>,
}

/// Everything that rumble offers with these settings, except for what the user has declined.
pub fn offers(settings: &Settings) -> Vec<Offer> {
    let shortcuts = EVERYWHERE.iter().map(|(action, name)| Offer {
        name: (*name).to_string(),
        description: action.label().to_string(),
        wish: settings.shortcuts.get(action).and_then(wish),
    });
    let targets = settings.target_keys.iter().map(|key| Offer {
        name: format!("{TARGET}{}", key.id),
        description: key.action.label(),
        wish: wish(&key.combo),
    });
    shortcuts.chain(targets).filter(|offer| !settings.declined_global_shortcuts.contains(&offer.name)).collect()
}

/// `combo` in the words of the freedesktop.org specification for shortcuts. `None` for a key that types when pressed alone: no
/// program could write it any more.
fn wish(combo: &KeyCombo) -> Option<String> {
    let modifiers = combo.modifiers;
    let key = combo.key.to_ascii_lowercase();
    let is_function_key = key.strip_prefix('f').and_then(|number| number.parse::<u8>().ok()).is_some_and(|number| (1..=24).contains(&number));
    if !is_function_key && !(modifiers.control || modifiers.alt || modifiers.platform) {
        return None;
    }
    let key = match key.as_str() {
        _ if is_function_key => key.to_ascii_uppercase(),
        "enter" => "Return".to_string(),
        "tab" => "Tab".to_string(),
        "backspace" => "BackSpace".to_string(),
        "pageup" => "Page_Up".to_string(),
        "pagedown" => "Page_Down".to_string(),
        "left" | "right" | "up" | "down" | "home" | "end" | "insert" | "delete" | "escape" => key[..1].to_ascii_uppercase() + &key[1..],
        "space" => key,
        _ if key.len() == 1 && key.bytes().all(|byte| byte.is_ascii_alphanumeric()) => key,
        // The names of the other keys depend on the layout. The user sets them in the desktop's dialog.
        _ => return None,
    };
    let held = [(modifiers.control, "CTRL"), (modifiers.alt, "ALT"), (modifiers.shift, "SHIFT"), (modifiers.platform, "LOGO")];
    let parts: Vec<&str> = held.into_iter().filter(|(on, _)| *on).map(|(_, name)| name).chain([key.as_str()]).collect();
    Some(parts.join("+"))
}

/// The desktop's text for a key. GNOME hands over the names of its settings, as in "Press <Control>F8".
pub fn readable_key(text: &str) -> String {
    let names = [("<Control>", "Ctrl+"), ("<Primary>", "Ctrl+"), ("<Ctrl>", "Ctrl+"), ("<Shift>", "Shift+"), ("<Alt>", "Alt+"), ("<Super>", "Super+")];
    names.iter().fold(text.trim().to_string(), |text, (from, to)| text.replace(from, to))
}

/// Longer than the time between two reports of a key that stays down, also before the first repetition.
const REPETITION: Duration = Duration::from_secs(1);

/// Tells presses from the repetitions of a held key, which GNOME reports too.
#[derive(Debug, Default)]
pub struct Presses {
    /// The keys that are down, and when the desktop last said so.
    down: BTreeMap<GlobalAction, Instant>,
}

impl Presses {
    /// Whether this report starts something. `lasts` is whether the action ends with its key.
    pub fn down(&mut self, action: GlobalAction, lasts: bool, now: Instant) -> bool {
        match self.down.insert(action, now) {
            None => true,
            // Letting go of Ctrl before F8 may lose the end of "Ctrl+F8". What the key switches must work the next time all the
            // same. What it holds goes on, and ends with this second press.
            Some(before) => !lasts && now.duration_since(before) > REPETITION,
        }
    }

    /// Whether the key was down.
    pub fn up(&mut self, action: &GlobalAction) -> bool {
        self.down.remove(action).is_some()
    }

    /// Lets go of all keys.
    pub fn clear(&mut self) {
        self.down.clear();
    }
}

#[cfg(test)]
mod tests {
    use gpui::Modifiers;

    use super::*;
    use crate::state::{ChannelChoice, SpeechTarget, TargetKey};

    #[test]
    fn a_wish_is_written_as_the_specification_says_and_never_types() {
        let combo = |key: &str, control, alt, shift, platform| KeyCombo { key: key.into(), modifiers: Modifiers { control, alt, shift, platform, function: false } };
        let bare = |key| wish(&KeyCombo::bare(key));
        assert_eq!(bare("f8").as_deref(), Some("F8"));
        assert_eq!(wish(&combo("F8", false, false, true, false)).as_deref(), Some("SHIFT+F8"));
        assert_eq!(wish(&combo("m", true, false, true, false)).as_deref(), Some("CTRL+SHIFT+m"));
        assert_eq!(wish(&combo("pageup", false, true, false, true)).as_deref(), Some("ALT+LOGO+Page_Up"));
        assert_eq!(wish(&combo("delete", true, false, false, false)).as_deref(), Some("CTRL+Delete"));
        assert_eq!((bare("m"), bare("space"), bare("f"), bare("")), (None, None, None, None));
        assert_eq!(wish(&combo("m", false, false, true, false)), None, "a capital letter types too");
        assert_eq!(wish(&combo("ò", true, false, false, false)), None);
    }

    #[test]
    fn names_lead_back_to_their_actions() {
        let key = TargetKey::new(KeyCombo::default(), TargetAction::Speak(SpeechTarget::Selected));
        let target = GlobalAction::Target(key.id.clone());
        let offered = offers(&Settings { target_keys: vec![key], ..Default::default() });
        let actions: Vec<_> = offered.iter().filter_map(|offer| GlobalAction::from_name(&offer.name)).collect();
        let expected = EVERYWHERE.iter().map(|(action, _)| GlobalAction::Shortcut(*action)).chain([target]);
        assert_eq!(actions, expected.collect::<Vec<_>>());
        assert_eq!(GlobalAction::from_name("something"), None);
    }

    #[test]
    fn everything_but_the_declined_is_offered() {
        let join = TargetKey::new(KeyCombo::bare("f7"), TargetAction::Join(ChannelChoice::Root));
        let whisper = TargetKey::new(KeyCombo::default(), TargetAction::Speak(SpeechTarget::Selected));
        let (join_id, whisper_id) = (GlobalAction::Target(join.id.clone()), GlobalAction::Target(whisper.id.clone()));
        let mut settings = Settings { target_keys: vec![join, whisper], ..Default::default() };
        let offered = offers(&settings);
        assert_eq!(offered.len(), EVERYWHERE.len() + 2);
        assert_eq!(offered[0], Offer { name: "push-to-talk".into(), description: "Push-to-talk".into(), wish: Some("F8".into()) });
        assert_eq!(offered[EVERYWHERE.len()].wish.as_deref(), Some("F7"));
        assert!(whisper_id.is_held(&settings) && !join_id.is_held(&settings));

        settings.declined_global_shortcuts.insert(offered[EVERYWHERE.len()].name.clone());
        assert_eq!(offers(&settings).len(), EVERYWHERE.len() + 1);
    }

    #[test]
    fn a_held_key_is_one_press() {
        let (talk, mute) = (GlobalAction::Shortcut(ShortcutAction::PushToTalk), GlobalAction::Shortcut(ShortcutAction::MuteSelf));
        let start = Instant::now();
        let at = |millis| start + Duration::from_millis(millis);
        let mut presses = Presses::default();
        for (action, lasts) in [(&talk, true), (&mute, false)] {
            assert!(presses.down(action.clone(), lasts, at(0)));
            assert!(!presses.down(action.clone(), lasts, at(600)));
            assert!(!presses.down(action.clone(), lasts, at(630)));
            assert!(presses.up(action));
            assert!(!presses.up(action), "it is up already");
            assert!(presses.down(action.clone(), lasts, at(700)));
        }
        // Their ends got lost.
        assert!(!presses.down(talk.clone(), true, at(5000)));
        assert!(presses.down(mute.clone(), false, at(5000)));
        presses.clear();
        assert!(!presses.up(&talk) && !presses.up(&mute));
    }

    #[test]
    fn keys_read_as_everywhere_else() {
        assert_eq!(readable_key("Press <Control><Shift>F8"), "Press Ctrl+Shift+F8");
        assert_eq!(readable_key(" F8 "), "F8");
    }
}
