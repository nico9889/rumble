//! Shortcuts that work while another program has the keyboard, and without a window of rumble (STEP 12).
//!
//! On Linux the desktop owns the keys: rumble offers it actions, the user accepts them or changes the keys in the desktop's
//! dialog, and the desktop reports the presses. On Windows the keys are those of rumble's settings ([`KeyOwner`]). An action that
//! has a key there ignores rumble's own key, so that nothing happens twice.

use std::collections::BTreeMap;

use gpui::{App, Entity, Global};

use crate::desktop::{self, KeyOwner, ShortcutOrder, ShortcutReport};
use crate::state::{GlobalAction, KeyCombo, Offer, SettingsStore, ShortcutAction, offers, readable_key};
use crate::ui::background;
use crate::ui::main_window::RumbleWindow;

/// Where the shortcuts stand.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum Status {
    /// The desktop has no such shortcuts, or has not said yet.
    #[default]
    Unavailable,
    Off,
    /// The desktop is asking the user, or about to answer by itself.
    Asking,
    On,
    /// The user has not allowed them, or closed the desktop's dialog.
    Refused,
    /// The desktop could not do it.
    Failed,
}

struct GlobalShortcuts {
    root: Entity<RumbleWindow>,
    orders: async_channel::Sender<ShortcutOrder>,
    status: Status,
    owner: KeyOwner,
    offered: Vec<Offer>,
    /// The names that the desktop has taken.
    taken: Vec<String>,
    /// The desktop's text for each key.
    keys: BTreeMap<GlobalAction, String>,
}

impl Global for GlobalShortcuts {}

/// Begins to talk to the desktop. `root` carries out the actions.
pub(crate) fn init(root: Entity<RumbleWindow>, cx: &mut App) {
    let (told, reports) = async_channel::unbounded();
    desktop::serve_shortcuts(install(root, cx), told, cx);
    cx.spawn(async move |cx| {
        while let Ok(report) = reports.recv().await {
            cx.update(|cx| hear(report, cx));
        }
    })
    .detach();
}

/// Follows the settings from now on, and returns what the desktop is to do.
fn install(root: Entity<RumbleWindow>, cx: &mut App) -> async_channel::Receiver<ShortcutOrder> {
    let (orders, given) = async_channel::unbounded();
    cx.set_global(GlobalShortcuts {
        root,
        orders,
        status: Status::default(),
        owner: KeyOwner::Desktop { can_configure: false },
        offered: Vec::new(),
        taken: Vec::new(),
        keys: BTreeMap::new(),
    });
    cx.observe_global::<SettingsStore>(follow_settings).detach();
    given
}

pub(crate) fn status(cx: &App) -> Status {
    cx.try_global::<GlobalShortcuts>().map(|shortcuts| shortcuts.status).unwrap_or_default()
}

/// The desktop's text for the key of `action`, if it has one there. Then no other key starts it.
pub(crate) fn key_of<'a>(action: &GlobalAction, cx: &'a App) -> Option<&'a str> {
    cx.try_global::<GlobalShortcuts>()?.keys.get(action).map(String::as_str)
}

/// The key of push to talk that counts now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TalkKey<'a> {
    None,
    /// rumble's own, in the window.
    Own(&'a KeyCombo),
    /// The desktop's, everywhere, in the desktop's words.
    Desktop(&'a str),
}

pub(crate) fn talk_key(cx: &App) -> TalkKey<'_> {
    let action = ShortcutAction::PushToTalk;
    if let Some(key) = key_of(&GlobalAction::Shortcut(action), cx) {
        return TalkKey::Desktop(key);
    }
    // Some tests draw the window without the settings.
    let own = cx.try_global::<SettingsStore>().and_then(|store| store.settings().shortcuts.get(&action));
    own.filter(|combo| !combo.key.is_empty()).map_or(TalkKey::None, TalkKey::Own)
}

/// Whether [`configure`] can work.
pub(crate) fn can_configure(cx: &App) -> bool {
    cx.try_global::<GlobalShortcuts>().is_some_and(|shortcuts| shortcuts.owner == KeyOwner::Desktop { can_configure: true } && shortcuts.status == Status::On)
}

/// Whether the keys are those of rumble's settings, and no dialog of the desktop asks about them.
pub(crate) fn follow_rumble(cx: &App) -> bool {
    cx.try_global::<GlobalShortcuts>().is_some_and(|shortcuts| shortcuts.owner == KeyOwner::Rumble)
}

/// The actions whose key in rumble's settings another program has already, as the user knows them.
pub(crate) fn missed(cx: &App) -> Vec<&str> {
    let Some(shortcuts) = cx.try_global::<GlobalShortcuts>() else { return Vec::new() };
    if shortcuts.owner != KeyOwner::Rumble || shortcuts.status != Status::On {
        return Vec::new();
    }
    let has_none = |offer: &&Offer| GlobalAction::from_name(&offer.name).is_some_and(|action| !shortcuts.keys.contains_key(&action));
    shortcuts.offered.iter().filter(|offer| offer.wish.is_some()).filter(has_none).map(|offer| offer.description.as_str()).collect()
}

/// While this is there, the window gets all keys, so that it can record them.
pub(crate) struct Pause(async_channel::Sender<ShortcutOrder>);

impl Drop for Pause {
    fn drop(&mut self) {
        // It fails only while rumble ends.
        let _ = self.0.try_send(ShortcutOrder::Resume);
    }
}

/// `None` where the window gets them anyway, or never.
pub(crate) fn pause(cx: &App) -> Option<Pause> {
    let shortcuts = cx.try_global::<GlobalShortcuts>().filter(|shortcuts| shortcuts.owner == KeyOwner::Rumble)?;
    shortcuts.order(ShortcutOrder::Pause);
    Some(Pause(shortcuts.orders.clone()))
}

/// Shows the desktop's page for the keys.
pub(crate) fn configure(cx: &App) {
    if let Some(shortcuts) = cx.try_global::<GlobalShortcuts>() {
        shortcuts.order(ShortcutOrder::Configure);
    }
}

impl GlobalShortcuts {
    fn order(&self, order: ShortcutOrder) {
        // It fails only on a desktop without them.
        let _ = self.orders.try_send(order);
    }

    fn offer(&mut self, offers: Vec<Offer>) {
        self.offered.clone_from(&offers);
        self.status = Status::Asking;
        // The keys of the last offer end with it. Meanwhile rumble's own work in the window.
        self.keys.clear();
        self.order(ShortcutOrder::Offer(offers));
    }

    /// Whether `offers` says the same as the last one, for who has the keys.
    fn has_offered(&self, offers: &[Offer]) -> bool {
        match self.owner {
            KeyOwner::Desktop { .. } => self.offered.iter().map(|offer| &offer.name).eq(offers.iter().map(|offer| &offer.name)),
            KeyOwner::Rumble => self.offered == offers,
        }
    }

    /// The desktop has none of them any more.
    fn forget(&mut self, status: Status) {
        self.status = status;
        self.offered.clear();
        self.taken.clear();
        self.keys.clear();
    }
}

/// Offers what the settings say, if that has changed.
fn follow_settings(cx: &mut App) {
    let settings = cx.global::<SettingsStore>().settings();
    let (wanted, offers) = (settings.global_shortcuts, offers(settings));
    let shortcuts = cx.global_mut::<GlobalShortcuts>();
    let is_off = matches!(shortcuts.status, Status::Off | Status::Refused | Status::Failed);
    match (wanted, shortcuts.status) {
        (_, Status::Unavailable) => {}
        (false, status) if is_off => {
            // Turning them on again asks again. Until then nothing does, also when the desktop's service starts anew.
            if !std::mem::take(&mut shortcuts.offered).is_empty() {
                shortcuts.order(ShortcutOrder::Withdraw);
            }
            // Only a refusal still explains why they are off.
            if status == Status::Failed {
                shortcuts.status = Status::Off;
            }
        }
        (false, _) => {
            shortcuts.forget(Status::Off);
            shortcuts.order(ShortcutOrder::Withdraw);
            let_go(cx);
        }
        (true, _) if shortcuts.has_offered(&offers) => {}
        (true, _) => {
            shortcuts.offer(offers);
            let_go(cx);
        }
    }
    // The settings page and the row under the toolbar say it.
    cx.refresh_windows();
}

fn hear(report: ShortcutReport, cx: &mut App) {
    let shortcuts = cx.global_mut::<GlobalShortcuts>();
    match report {
        ShortcutReport::Down(name) => press(&name, true, cx),
        ShortcutReport::Up(name) => press(&name, false, cx),
        ShortcutReport::Available(owner) => {
            shortcuts.status = Status::Off;
            shortcuts.owner = owner;
            follow_settings(cx);
        }
        ShortcutReport::Gone => {
            shortcuts.forget(Status::Unavailable);
            let_go(cx);
        }
        ShortcutReport::Keys(keys) => {
            // An answer that comes after the user has turned them off.
            if !matches!(shortcuts.status, Status::Asking | Status::On) {
                return;
            }
            shortcuts.status = Status::On;
            shortcuts.taken = keys.iter().map(|(name, _)| name.clone()).collect();
            shortcuts.keys = keys
                .into_iter()
                .filter(|(_, key)| !key.is_empty())
                .filter_map(|(name, key)| Some((GlobalAction::from_name(&name)?, readable_key(&key))))
                .collect();
            // A key that is another one now never comes up.
            let_go(cx);
        }
        ShortcutReport::Refused => refused(cx),
        // The setting stays on: the next start tries again, and so does another offer.
        ShortcutReport::Failed => {
            let offered = std::mem::take(&mut shortcuts.offered);
            shortcuts.forget(Status::Failed);
            shortcuts.offered = offered;
            let_go(cx);
        }
        // Turned off just before.
        ShortcutReport::Interrupted if matches!(shortcuts.status, Status::Off | Status::Refused) => {}
        ShortcutReport::Interrupted => {
            shortcuts.status = Status::Asking;
            shortcuts.keys.clear();
            let_go(cx);
        }
        ShortcutReport::CannotConfigure => shortcuts.owner = KeyOwner::Desktop { can_configure: false },
    }
    cx.refresh_windows();
}

/// The user said no: to everything, or only to what is new.
fn refused(cx: &mut App) {
    let shortcuts = cx.global_mut::<GlobalShortcuts>();
    let taken = std::mem::take(&mut shortcuts.taken);
    let new: Vec<String> = shortcuts.offered.iter().map(|offer| &offer.name).filter(|name| !taken.contains(name)).cloned().collect();
    shortcuts.forget(Status::Refused);
    let_go(cx);
    let store = cx.global_mut::<SettingsStore>();
    if taken.is_empty() || new.is_empty() {
        store.set_global_shortcuts(false);
    } else {
        // Observing the settings offers the rest again, which the desktop knows.
        store.decline_global_shortcuts(new);
    }
}

fn press(name: &str, down: bool, cx: &mut App) {
    let Some(action) = GlobalAction::from_name(name) else { return };
    let root = cx.global::<GlobalShortcuts>().root.clone();
    background::with_window(
        move |window, cx| root.update(cx, |root, cx| if down { root.pressed_elsewhere(action, window, cx) } else { root.released_elsewhere(&action, cx) }),
        cx,
    );
}

/// Nobody will say any more that a key is up.
fn let_go(cx: &mut App) {
    let root = cx.global::<GlobalShortcuts>().root.clone();
    root.update(cx, |root, cx| root.release_elsewhere(cx));
}

// The windows of these tests are those of `ui::background::tests`, which need Linux.
#[cfg(all(test, target_os = "linux"))]
mod tests {
    use async_channel::Receiver;
    use gpui::{Keystroke, TestAppContext, VisualTestContext};

    use super::*;
    use crate::net::TransmitMode;
    use crate::state::{ChannelChoice, SpeechTarget, TargetAction, TargetKey};
    use crate::ui::background::tests::opened;
    use crate::ui::main_window::test_support::TestSettingsDir;

    const TALK: GlobalAction = GlobalAction::Shortcut(ShortcutAction::PushToTalk);

    /// rumble on a desktop that has these shortcuts.
    fn started(cx: &mut TestAppContext) -> (Entity<RumbleWindow>, Receiver<ShortcutOrder>, TestSettingsDir) {
        let (root, dir) = opened(cx);
        let orders = cx.update(|cx| install(root.clone(), cx));
        says(ShortcutReport::Available(KeyOwner::Desktop { can_configure: false }), cx);
        assert_eq!(cx.update(|cx| status(cx)), Status::Off);
        (root, orders, dir)
    }

    fn says(report: ShortcutReport, cx: &mut TestAppContext) {
        cx.update(|cx| hear(report, cx));
        cx.run_until_parked();
    }

    fn change(change: impl FnOnce(&mut SettingsStore), cx: &mut TestAppContext) {
        cx.update(|cx| change(cx.global_mut::<SettingsStore>()));
        cx.run_until_parked();
    }

    /// The names in the only order since the last look, which is an offer.
    fn offered(orders: &Receiver<ShortcutOrder>) -> Vec<String> {
        let order = orders.try_recv();
        let Ok(ShortcutOrder::Offer(offers)) = order else { panic!("not an offer: {order:?}") };
        assert!(orders.is_empty(), "one offer is enough");
        offers.into_iter().map(|offer| offer.name).collect()
    }

    /// Turns the shortcuts on, and gives a key to each of them.
    fn turn_on(orders: &Receiver<ShortcutOrder>, cx: &mut TestAppContext) {
        change(|store| store.set_global_shortcuts(true), cx);
        assert_eq!(cx.update(|cx| status(cx)), Status::Asking);
        take_all(offered(orders), cx);
    }

    fn take_all(names: Vec<String>, cx: &mut TestAppContext) {
        says(ShortcutReport::Keys(names.into_iter().map(|name| (name, "Press <Control>F9".to_string())).collect()), cx);
        assert_eq!(cx.update(|cx| status(cx)), Status::On);
    }

    fn down(name: &str, cx: &mut TestAppContext) {
        says(ShortcutReport::Down(name.into()), cx);
    }

    #[gpui::test]
    async fn the_desktop_is_asked_only_about_what_is_new(cx: &mut TestAppContext) {
        let (_root, orders, _dir) = started(cx);
        change(|store| store.set_show_tray_icon(false), cx);
        assert!(orders.is_empty(), "off at first");
        turn_on(&orders, cx);
        assert_eq!(cx.update(|cx| key_of(&TALK, cx).map(str::to_string)).as_deref(), Some("Press Ctrl+F9"));

        change(|store| store.bind_shortcut(ShortcutAction::PushToTalk, KeyCombo::bare("f5")), cx);
        assert!(orders.is_empty(), "the desktop keeps its own key");

        let join = TargetKey::new(KeyCombo::bare("f7"), TargetAction::Join(ChannelChoice::Root));
        change(|store| store.save_target_key(None, join), cx);
        let names = offered(&orders);
        assert!(names.last().is_some_and(|name| name.starts_with("target-")), "{names:?}");
        says(ShortcutReport::Refused, cx);
        let without = offered(&orders);
        assert_eq!(without[..], names[..names.len() - 1], "only the new one was refused");
        take_all(without, cx);
        assert!(cx.read(|cx| cx.global::<SettingsStore>().settings().global_shortcuts));

        change(|store| store.set_global_shortcuts(false), cx);
        assert_eq!(orders.try_recv(), Ok(ShortcutOrder::Withdraw));
        assert_eq!(cx.update(|cx| (status(cx), key_of(&TALK, cx).is_none())), (Status::Off, true));
        change(|store| store.set_global_shortcuts(true), cx);
        assert_eq!(offered(&orders), names, "turning them on asks about everything again");
    }

    #[gpui::test]
    async fn keys_of_the_settings_are_offered_again_when_they_change(cx: &mut TestAppContext) {
        let (_root, orders, _dir) = started(cx);
        assert!(cx.update(|cx| pause(cx)).is_none(), "the desktop has the keys");
        says(ShortcutReport::Available(KeyOwner::Rumble), cx);
        change(|store| store.set_global_shortcuts(true), cx);
        let names = offered(&orders);
        change(|store| store.set_show_tray_icon(false), cx);
        assert!(orders.is_empty());
        change(|store| store.bind_shortcut(ShortcutAction::PushToTalk, KeyCombo::bare("f5")), cx);
        let Ok(ShortcutOrder::Offer(offers)) = orders.try_recv() else { panic!("another key is another offer") };
        assert_eq!((offers[0].wish.as_deref(), orders.is_empty()), (Some("F5"), true));

        says(ShortcutReport::Keys(names.iter().map(|name| (name.clone(), String::new())).collect()), cx);
        assert_eq!(cx.update(|cx| missed(cx).first().map(ToString::to_string)).as_deref(), Some("Push-to-talk"));
        assert!(cx.update(|cx| follow_rumble(cx) && !can_configure(cx)));
        says(ShortcutReport::Keys(names.iter().map(|name| (name.clone(), "F5".into())).collect()), cx);
        assert!(cx.update(|cx| missed(cx).is_empty()));

        let pause = cx.update(|cx| pause(cx)).expect("else the window would not see the keys");
        assert_eq!((orders.try_recv(), orders.is_empty()), (Ok(ShortcutOrder::Pause), true));
        drop(pause);
        assert_eq!(orders.try_recv(), Ok(ShortcutOrder::Resume));
    }

    #[gpui::test]
    async fn a_refusal_turns_them_off_and_a_failure_does_not_repeat(cx: &mut TestAppContext) {
        let (_root, orders, _dir) = started(cx);
        change(|store| store.set_global_shortcuts(true), cx);
        offered(&orders);
        says(ShortcutReport::Refused, cx);
        assert_eq!(cx.update(|cx| (status(cx), cx.global::<SettingsStore>().settings().global_shortcuts)), (Status::Refused, false));
        assert!(orders.is_empty());

        change(|store| store.set_global_shortcuts(true), cx);
        offered(&orders);
        says(ShortcutReport::Failed, cx);
        change(|store| store.set_show_tray_icon(false), cx);
        assert!(orders.is_empty(), "another setting is no reason to try again");
        assert_eq!(cx.update(|cx| status(cx)), Status::Failed);
        change(|store| store.set_global_shortcuts(false), cx);
        assert_eq!(orders.try_recv(), Ok(ShortcutOrder::Withdraw));
        says(ShortcutReport::Interrupted, cx);
        assert_eq!(cx.update(|cx| status(cx)), Status::Off);
        change(|store| store.set_global_shortcuts(true), cx);
        offered(&orders);
    }

    #[gpui::test]
    async fn a_key_of_the_desktop_lasts_longer_than_the_window(cx: &mut TestAppContext) {
        let (root, orders, _dir) = started(cx);
        turn_on(&orders, cx);
        let talks = |cx: &mut TestAppContext| root.read_with(cx, |root, _| root.holds(ShortcutAction::PushToTalk));
        says(ShortcutReport::Up("push-to-talk".into()), cx);
        down("push-to-talk", cx);
        down("push-to-talk", cx);
        assert!(talks(cx));

        let [window] = cx.windows()[..] else { panic!("one window is open") };
        VisualTestContext::from_window(window, cx).deactivate_window();
        assert!(talks(cx), "the desktop still says when it ends");
        cx.update(background::hide);
        cx.run_until_parked();
        assert!(cx.windows().is_empty());
        assert!(talks(cx));
        says(ShortcutReport::Up("push-to-talk".into()), cx);
        assert!(!talks(cx));

        for end in [ShortcutReport::Interrupted, ShortcutReport::Failed, ShortcutReport::Gone] {
            down("push-to-talk", cx);
            assert!(talks(cx));
            says(end.clone(), cx);
            assert!(!talks(cx), "nobody says after {end:?} that the key is up");
        }
    }

    #[gpui::test]
    async fn each_action_works_without_a_window(cx: &mut TestAppContext) {
        let (root, orders, _dir) = started(cx);
        change(|store| store.save_target_key(None, TargetKey::new(KeyCombo::default(), TargetAction::Speak(SpeechTarget::Selected))), cx);
        change(|store| store.save_target_key(None, TargetKey::new(KeyCombo::default(), TargetAction::Join(ChannelChoice::Root))), cx);
        change(|store| store.set_global_shortcuts(true), cx);
        let names = offered(&orders);
        take_all(names.clone(), cx);
        cx.update(background::hide);
        cx.run_until_parked();
        let before = cx.read(|cx| cx.global::<SettingsStore>().settings().clone());
        // The Talking UI is a window of its own.
        for name in names.iter().filter(|name| *name != "volume-down") {
            down(name, cx);
        }
        let after = cx.read(|cx| cx.global::<SettingsStore>().settings().clone());
        assert_eq!((before.voice_options.transmit_mode, after.voice_options.transmit_mode), (TransmitMode::Ptt, TransmitMode::Voice));
        assert!(after.output_volume > before.output_volume);
        assert!(after.show_talking_ui && !before.show_talking_ui);
        root.read_with(cx, |root, cx| {
            assert!(root.roster.read(cx).self_mute() && root.roster.read(cx).self_deaf());
            assert!(root.holds(ShortcutAction::PushToTalk) && root.holds(ShortcutAction::PushToMute));
            assert!(root.roster.read(cx).reach().is_some());
        });
        for name in &names {
            says(ShortcutReport::Up(name.clone()), cx);
        }
        root.read_with(cx, |root, cx| {
            assert!(!root.holds(ShortcutAction::PushToTalk) && !root.holds(ShortcutAction::PushToMute));
            assert!(root.roster.read(cx).reach().is_none());
        });
    }

    #[gpui::test]
    async fn an_action_has_one_key(cx: &mut TestAppContext) {
        let (root, orders, _dir) = started(cx);
        let press_f8 = |cx: &mut TestAppContext| {
            let [window] = cx.windows()[..] else { panic!("one window is open") };
            let mut window = VisualTestContext::from_window(window, cx);
            let keystroke = Keystroke::parse("f8").unwrap();
            window.simulate_event(gpui::KeyDownEvent { keystroke: keystroke.clone(), is_held: false, prefer_character_input: false });
            let talks = root.read_with(&window, |root, _| root.holds(ShortcutAction::PushToTalk));
            window.simulate_event(gpui::KeyUpEvent { keystroke });
            talks
        };
        assert!(press_f8(cx));
        turn_on(&orders, cx);
        assert!(!press_f8(cx), "the desktop's key counts");
        assert!(cx.read(|cx| talk_key(cx) == TalkKey::Desktop("Press Ctrl+F9")));
        says(ShortcutReport::Keys(vec![("push-to-talk".into(), String::new())]), cx);
        assert!(press_f8(cx), "the desktop has none for it");
    }
}
