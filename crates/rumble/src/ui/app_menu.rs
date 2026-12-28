//! Application menu bar (PLAN.md STEP 7's own trigger: the user asked for the Talking UI to be
//! toggled from a menu, mirroring the original client's own "Settings" menu, screenshot-driven).
//! `rumble` had no menu bar at all before STEP 7 — deliberately minimal scope at the time: that STEP
//! built only the one menu item it actually needed (`ToggleTalkingUi`). STEP 7.1 added `OpenSettings`;
//! STEP 7.2 added `OpenAudioWizard` (re-runs `ui::audio_wizard` on demand, matching the original's own
//! re-launchable "Audio Wizard" menu item — see that action's own doc for why there's no "Certificate
//! Wizard" counterpart). Still missing from the original's own "Settings" menu, deliberately: Minimal
//! interface, Channel filter, Text-to-speech — those belong to STEPs that don't exist yet (post-v1) and
//! adding disabled placeholder entries for them now would be exactly the kind of half-finished,
//! speculative UI this project's conventions avoid. Extending `build_menus` with more `Menu`/`MenuItem`
//! entries as those STEPs land is the intended growth path — no structural rework needed.
//!
//! STEP 8 adds a whole second top-level menu, "Server" (`OpenServerList`/`Disconnect`), mirroring the
//! original client's own `menuServer` and its position (first, before "Settings") — `ui::server_list`'s
//! window itself was the natural place for "Connect...", but the user asked for the Disconnect action to
//! live here specifically, matching upstream's own placement, not just inside that window.
//!
//! **Rendering surface**: `gpui`'s own OS-native menu bar (`App::set_menus`) only actually renders on
//! macOS — verified in `gpui_linux::linux::platform::LinuxPlatform::set_menus`, which just stores the
//! menu data with no visible UI on Linux (no GNOME global-menu/AppMenu integration wired up), and there
//! is no Windows native menu bar either. `gpui_component::menu::AppMenuBar` (`crates/ui/src/menu/
//! app_menu_bar.rs`) is the library's own in-window fallback for exactly this gap ("for Windows and
//! Linux", its own doc comment) — an `Entity` rendered as a normal child of the main window's
//! `TitleBar`, reading the same menu data back out of `gpui_component::GlobalState`. Both are kept in
//! sync from `update_menu` below (mirrors `gpui-component`'s own `story` crate's `app_menus.rs`
//! example, the only real-world usage reference found for this API — not part of the published crate,
//! re-derived here for `rumble`'s own single menu item).
//!
//! **Shortcut, matched to the original on purpose**: the original's own "Talking UI" menu item
//! (`qaTalkingUIToggle` in `mumble/src/mumble/MainWindow.ui`) carries no local `QAction` shortcut at
//! all — only a *global* shortcut slot (`gsToggleTalkingUI`, `GlobalShortcutType::ToggleTalkingUI`)
//! that ships with no default key sequence (a user has to bind one themselves in Settings > Shortcuts).
//! So "copy the same shortcuts as Mumble" (the user's explicit request) resolves here to: no keyboard
//! shortcut on this item, matching upstream exactly. Global shortcuts are PLAN.md's STEP 12, deferred
//! regardless (Wayland has no client-side global-hotkey mechanism either, see `crate::net::bridge`'s
//! own PTT-key notes for the identical limitation already documented for STEP 6b).

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{actions, Action, App, Entity, Global, Menu, MenuItem};
use gpui_component::{menu::AppMenuBar, GlobalState};
use mumble_client::permissions::Permissions;

use crate::audio::AudioController;
use crate::net::NetworkBridge;
use crate::state::SettingsStore;
use crate::ui::connecting;
use crate::ui::connection_status::{self, ConnectionStatus};
use crate::ui::recording::RecordingStatus;
use crate::ui::roster::PermissionsChanged;
use crate::ui::roster_menu::{may_administer, user_menu, ModerationEntry, UserEntry, ROOT_CHANNEL};
use crate::ui::{audio_wizard, recording, server_list, settings, talking_ui, RosterView};

actions!(rumble, [ShowAbout, ToggleTalkingUi, OpenSettings, OpenAudioWizard, OpenServerList, Disconnect, AddThisServer, EditAccessTokens, ShowServerInformation, ShowBanList, ShowRegisteredUsers, ToggleHiddenChannels, ToggleEmptyChannels, FindInTree, Record, StopRecording]);

/// An entry of the "User" menu. The main window does it, because some open a dialog there.
#[derive(Debug, Clone, PartialEq, Action)]
#[action(namespace = rumble, no_json)]
pub(crate) struct ActOnMyself(pub(crate) UserEntry);

/// What the "User" menu depends on.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Myself {
    /// The entries that can be used now.
    offered: Vec<UserEntry>,
    mute: bool,
    deaf: bool,
    priority_speaker: bool,
}

impl Myself {
    fn new(view: &RosterView) -> Self {
        let (mute, deaf, roster) = (view.self_mute(), view.self_deaf(), view.roster());
        // These two are kept for the next server.
        let mut offered = vec![UserEntry::MuteMyself, UserEntry::DeafenMyself];
        let me = roster.my_session.filter(|session| roster.users.contains_key(session));
        offered.extend(me.into_iter().flat_map(|session| user_menu(roster, session).groups).flatten());
        let priority_speaker = me.is_some_and(|session| roster.users[&session].priority_speaker);
        Self { offered, mute, deaf, priority_speaker }
    }

    /// Entries that can't be used now stay in the menu, as in the "Server" menu.
    fn menu(&self) -> Menu {
        const PRIORITY_SPEAKER: UserEntry = UserEntry::Moderate(ModerationEntry::PrioritySpeaker);
        let item = |label: &'static str, entry| MenuItem::action(label, ActOnMyself(entry)).disabled(!self.offered.contains(&entry));
        Menu {
            name: "User".into(),
            items: vec![
                item("Mute", UserEntry::MuteMyself).checked(self.mute),
                item("Deafen", UserEntry::DeafenMyself).checked(self.deaf),
                item("Priority speaker", PRIORITY_SPEAKER).checked(self.priority_speaker),
                MenuItem::separator(),
                item("Comment…", UserEntry::Comment),
                item("Choose avatar…", UserEntry::ChooseAvatar),
                item("Remove avatar", UserEntry::RemoveAvatar),
                MenuItem::separator(),
                item("Register…", UserEntry::Register),
                item("Information", UserEntry::Information),
            ],
            disabled: false,
        }
    }
}

/// Builds the menu bar and wires the actions it dispatches. Returns the `Entity` to place in
/// `RumbleWindow`'s `TitleBar`. Deliberately does **not** apply the persisted Talking UI visibility —
/// call [`show_talking_ui_if_wanted`] for that, separately, once the main window actually exists (see
/// its own doc for why the ordering matters).
///
/// `audio_controller` is `None` when no audio device was available at startup (see `main.rs`) — STEP
/// 7.1's settings window still opens in that case, it just shows the "Audio Devices" page as
/// unavailable instead of hiding the whole menu item.
pub fn init(
    roster: Entity<RosterView>,
    net_bridge: Rc<NetworkBridge>,
    audio_controller: Option<Rc<RefCell<AudioController>>>,
    cx: &mut App,
) -> Entity<AppMenuBar> {
    let app_menu_bar = AppMenuBar::new(cx);
    update_menu(&app_menu_bar, &roster, cx);
    cx.set_global(MenuState { roster: roster.clone(), net_bridge: net_bridge.clone(), app_menu_bar: app_menu_bar.clone() });
    cx.observe_global::<ConnectionStatus>({
        let (app_menu_bar, roster) = (app_menu_bar.clone(), roster.clone());
        move |cx| update_menu(&app_menu_bar, &roster, cx)
    })
    .detach();
    cx.observe_global::<RecordingStatus>({
        let (app_menu_bar, roster) = (app_menu_bar.clone(), roster.clone());
        move |cx| update_menu(&app_menu_bar, &roster, cx)
    })
    .detach();
    cx.subscribe(&roster, {
        let app_menu_bar = app_menu_bar.clone();
        move |roster, _: &PermissionsChanged, cx| update_menu(&app_menu_bar, &roster, cx)
    })
    .detach();

    cx.observe(&roster, {
        let app_menu_bar = app_menu_bar.clone();
        let mut shown = (Myself::default(), None);
        // The roster changes many times a second while people talk, and a new menu closes the open one.
        move |roster, cx| {
            let present = (Myself::new(roster.read(cx)), roster.read(cx).roster().limits.recording);
            if shown != present {
                shown = present;
                update_menu(&app_menu_bar, &roster, cx);
            }
        }
    })
    .detach();

    cx.on_action({
        let app_menu_bar = app_menu_bar.clone();
        let roster = roster.clone();
        move |_: &ToggleHiddenChannels, cx: &mut App| {
            roster.update(cx, |view, cx| view.toggle_hidden_channels(cx));
            update_menu(&app_menu_bar, &roster, cx);
        }
    });

    cx.on_action({
        let (app_menu_bar, roster) = (app_menu_bar.clone(), roster.clone());
        move |_: &ToggleEmptyChannels, cx: &mut App| {
            roster.update(cx, |view, cx| view.toggle_empty_channels(cx));
            update_menu(&app_menu_bar, &roster, cx);
        }
    });

    cx.on_action(|_: &ToggleTalkingUi, cx: &mut App| toggle_talking_ui(cx));

    cx.on_action({
        let net_bridge = net_bridge.clone();
        let audio_controller = audio_controller.clone();
        move |_: &OpenAudioWizard, cx: &mut App| {
            audio_wizard::open(net_bridge.clone(), audio_controller.clone(), |_| {}, cx);
        }
    });

    cx.on_action({
        let net_bridge = net_bridge.clone();
        move |_: &OpenSettings, cx: &mut App| {
            settings::open(net_bridge.clone(), audio_controller.clone(), roster.clone(), cx);
        }
    });

    cx.on_action({
        let net_bridge = net_bridge.clone();
        move |_: &OpenServerList, cx: &mut App| {
            server_list::open(net_bridge.clone(), cx);
        }
    });

    cx.on_action(|_: &Disconnect, cx: &mut App| disconnect(cx));
    cx.on_action(|_: &Record, cx: &mut App| record(cx));
    cx.on_action(|_: &StopRecording, cx: &mut App| stop_recording(cx));

    app_menu_bar
}

/// Opens the Talking UI if it was open the last time, or before rumble went to the background. **Must be called after the
/// main window is open** (not from [`init`], which typically runs before it) — `ui::talking_ui` now
/// opens with `WindowKind::Floating`, which `gpui`'s Wayland backend parents to whichever window
/// currently holds keyboard focus (see `ui::talking_ui`'s module doc); calling this before the main
/// window exists at all would leave the restored Talking UI window with no parent to attach to.
pub fn show_talking_ui_if_wanted(cx: &mut App) {
    let Some(MenuState { roster, app_menu_bar, .. }) = cx.try_global::<MenuState>().cloned() else { return };
    if cx.global::<SettingsStore>().settings().show_talking_ui {
        talking_ui::set_visible(true, roster.clone(), build_on_close(app_menu_bar, roster), cx);
    }
}

/// What the commands of the menu work on, for the menu of the tray too.
#[derive(Clone)]
struct MenuState {
    roster: Entity<RosterView>,
    net_bridge: Rc<NetworkBridge>,
    app_menu_bar: Entity<AppMenuBar>,
}

impl Global for MenuState {}

pub(crate) fn toggle_talking_ui(cx: &mut App) {
    let Some(MenuState { roster, app_menu_bar, .. }) = cx.try_global::<MenuState>().cloned() else { return };
    // Not the setting alone: in the background the window is closed, and stays wanted.
    let show = !talking_ui::is_open(cx);
    cx.global_mut::<SettingsStore>().set_show_talking_ui(show);
    talking_ui::set_visible(show, roster.clone(), build_on_close(app_menu_bar.clone(), roster.clone()), cx);
    update_menu(&app_menu_bar, &roster, cx);
}

pub(crate) fn disconnect(cx: &mut App) {
    if let Some(net_bridge) = cx.try_global::<MenuState>().map(|state| state.net_bridge.clone()) {
        connecting::disconnect(&net_bridge, cx);
    }
}

fn record(cx: &mut App) {
    if let Some(MenuState { roster, net_bridge, .. }) = cx.try_global::<MenuState>().cloned() {
        recording::open(roster, net_bridge, cx);
    }
}

pub(crate) fn stop_recording(cx: &mut App) {
    if let Some(state) = cx.try_global::<MenuState>() {
        state.net_bridge.stop_recording();
    }
}

/// Shared by both ways the Talking UI window can be dismissed — the menu's own `ToggleTalkingUi`
/// action (built separately in [`init`], never calls this) and the window's own close button
/// (`ui::talking_ui::TalkingUiWindow`, which has no other way to reach `SettingsStore`/the menu's
/// checkmark) — so clicking either one leaves the persisted setting and the menu in sync.
fn build_on_close(app_menu_bar: Entity<AppMenuBar>, roster: Entity<RosterView>) -> Rc<dyn Fn(&mut App)> {
    Rc::new(move |cx: &mut App| {
        cx.global_mut::<SettingsStore>().set_show_talking_ui(false);
        update_menu(&app_menu_bar, &roster, cx);
    })
}

/// Rebuilds the menu from current state and pushes it to both surfaces (native `set_menus` +
/// `AppMenuBar`'s own `GlobalState` copy), then asks the bar to `reload()` — needed every time
/// an item's checked state should flip, not just once at startup.
fn update_menu(app_menu_bar: &Entity<AppMenuBar>, roster: &Entity<RosterView>, cx: &mut App) {
    let menus = build_menus(roster.read(cx), cx);
    cx.set_menus(menus);
    let owned = build_menus(roster.read(cx), cx).into_iter().map(Menu::owned).collect();
    GlobalState::global_mut(cx).set_app_menus(owned);
    app_menu_bar.update(cx, |bar, cx| bar.reload(cx));
}

fn build_menus(roster: &RosterView, cx: &App) -> Vec<Menu> {
    let show_hidden_channels = roster.shows_hidden_channels();
    let in_root = roster.roster().permissions_in(ROOT_CHANNEL);
    let may = |needed| may_administer(in_root, needed);
    let show_talking_ui = cx.global::<SettingsStore>().settings().show_talking_ui;
    let status = connection_status::current(cx);
    let connected = status.connected_target().is_some();
    let recording = recording::can_start(roster, cx);
    vec![
        // STEP 8: mirrors the original client's own "Server" menu (`MainWindow.ui`'s `menuServer`) —
        // placed first, same position as upstream.
        Menu {
            name: "Server".into(),
            items: vec![
                MenuItem::action("Connect...", OpenServerList),
                MenuItem::action("Disconnect", Disconnect),
                // This and the others with a dialog are handled by the main window, which the dialogs open in.
                MenuItem::action("Add this server…", AddThisServer).disabled(status.unsaved_server().is_none()),
                MenuItem::separator(),
                MenuItem::action("Access tokens…", EditAccessTokens).disabled(!connected),
                MenuItem::action("Server information", ShowServerInformation).disabled(!connected),
                MenuItem::separator(),
                MenuItem::action(recording.err().unwrap_or("Record…"), Record).disabled(recording.is_err()),
                MenuItem::action("Stop recording", StopRecording).disabled(!recording::is_running(cx)),
                MenuItem::separator(),
                MenuItem::action("Registered users", ShowRegisteredUsers).disabled(!(connected && may(Permissions::REGISTER))),
                MenuItem::action("Ban list", ShowBanList).disabled(!(connected && may(Permissions::BAN))),
                MenuItem::separator(),
                MenuItem::action("Find…", FindInTree).disabled(!connected),
                MenuItem::action("Show hidden channels", ToggleHiddenChannels).checked(show_hidden_channels),
                MenuItem::action("Hide empty channels", ToggleEmptyChannels).checked(roster.hides_empty_channels()),
            ],
            disabled: false,
        },
        // As upstream's "Self" menu.
        Myself::new(roster).menu(),
        Menu {
            name: "Settings".into(),
            items: vec![
                // STEP 7.1: opens `ui::settings`'s identity/audio-device/voice-DSP window — placed above
                // the pre-existing Talking UI toggle since it's the more general entry point.
                MenuItem::action("Settings...", OpenSettings),
                // Re-runs `ui::audio_wizard` on demand, matching the original client's own re-launchable
                // "Audio Wizard" menu item (`qaAudioWizard`, `MainWindow.ui`) — no "Certificate Wizard"
                // counterpart here, see `ui::audio_wizard::open`'s doc for why that one stays silent/
                // automatic on purpose (STEP 7.1's own decision, not an oversight).
                MenuItem::action("Audio Setup Wizard...", OpenAudioWizard),
                MenuItem::action("Talking UI", ToggleTalkingUi).checked(show_talking_ui),
                MenuItem::separator(),
                MenuItem::action("About Rumble", ShowAbout),
            ],
            disabled: false,
        },
    ]
}

#[cfg(test)]
mod tests {
    use gpui::AppContext;
    use mumble_client::mumble_proto::tcp::UserState;

    use super::*;
    use crate::net::VoiceOptions;

    /// The labels of the entries of the "User" menu that can be used, and of those with a check mark.
    fn usable_and_checked(view: &RosterView) -> (Vec<String>, Vec<String>) {
        let (mut usable, mut checked) = (Vec::new(), Vec::new());
        for item in Myself::new(view).menu().items {
            if let MenuItem::Action { name, checked: is_checked, disabled, .. } = item {
                if is_checked {
                    checked.push(name.to_string());
                }
                if !disabled {
                    usable.push(name.to_string());
                }
            }
        }
        (usable, checked)
    }

    #[gpui::test]
    async fn the_user_menu_offers_what_the_server_lets_me_do(cx: &mut gpui::TestAppContext) {
        let options = VoiceOptions { aec_enabled: false, ..Default::default() };
        let net = Rc::new(NetworkBridge::spawn(None, options, None).0);
        let view = cx.new(|cx| RosterView::new(net, Rc::new(None), true, false, cx));
        view.update(cx, |view, cx| {
            assert_eq!(usable_and_checked(view), (vec!["Mute".to_string(), "Deafen".into()], vec!["Mute".into()]), "not connected");

            view.roster_mut().my_session = Some(1);
            let me = UserState { session: Some(1), channel_id: Some(0), name: Some("me".into()), hash: Some("aa".into()), ..Default::default() };
            view.roster_mut().apply_user_state(&me);
            let (usable, _) = usable_and_checked(view);
            assert_eq!(usable, ["Mute", "Deafen", "Comment…", "Choose avatar…", "Information"]);

            view.apply_permissions(0, Permissions::WRITE, cx);
            view.roster_mut().apply_user_state(&UserState { session: Some(1), priority_speaker: Some(true), ..Default::default() });
            let (usable, checked) = usable_and_checked(view);
            assert!(usable.contains(&"Priority speaker".to_string()) && usable.contains(&"Register…".to_string()), "{usable:?}");
            assert_eq!(checked, ["Mute", "Priority speaker"]);
        });
    }
}
