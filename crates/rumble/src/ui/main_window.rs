//! The main window: the title bar with the connection's status, the channel tree, the chat and the details panel, and the
//! shortcuts that work while it has the focus.

use std::collections::BTreeSet;
use std::rc::Rc;
use std::time::Instant;

use gpui::{App, Context, Entity, FontWeight, Subscription, Window, div, prelude::*, px};
use gpui_component::menu::AppMenuBar;
use gpui_component::notification::Notification;
use gpui_component::resizable::{ResizableState, h_resizable, resizable_panel};
use gpui_component::{Theme, TitleBar, WindowExt, h_flex, v_flex};

use crate::net::{NetworkBridge, TransmitMode};
use crate::sound::{SoundEngine, SoundEvent};
use crate::state::{ChannelChoice, ConnectionState, GlobalAction, NoticeKind, Presses, ShortcutAction, SpeechTarget, TargetAction, TriggerKind};
use crate::ui::{ChatView, RosterView};
use crate::{global_shortcuts, state, ui};

/// STEP 9: `ShortcutAction::CycleTransmitMode` walks this fixed order, matching the top-to-bottom order
/// `ui::settings::transmit_mode_options` already lists on the Voice page's dropdown.
fn next_transmit_mode(mode: TransmitMode) -> TransmitMode {
    match mode {
        TransmitMode::Ptt => TransmitMode::Voice,
        TransmitMode::Voice => TransmitMode::Continuous,
        TransmitMode::Continuous => TransmitMode::Ptt,
    }
}

/// Whether a text field of the window has the focus: the message box, the search above the tree or any other. All of them
/// have the key context of `gpui-component`'s inputs.
fn is_writing(window: &Window) -> bool {
    window.context_stack().iter().any(|context| context.contains("Input"))
}

/// UX-04 (STEP 9.5): whether a shortcut bound to `combo` may fire while a text field has the focus. Only
/// function keys (F1-F24, with or without modifiers): they neither type text nor drive the text field's own
/// editing (Ctrl+A/C/V/Z, Alt+arrows, ...), so a match can't steal a keystroke meant for the message. A
/// bare letter, digit, Space, or a Ctrl/Alt combination stays suppressed while writing (STEP 9:
/// "does this key produce text" can't be decided for every layout and IME). The default push-to-talk key,
/// F8, is a function key, so push-to-talk keeps working right after chatting.
fn fires_while_writing(combo: &state::KeyCombo) -> bool {
    let key = combo.key.to_ascii_lowercase();
    key.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=24).contains(&n))
}

/// What ends a held action.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Holder {
    /// This key, let go of in the window, or whatever takes the keyboard away from the window.
    Key(String),
    /// The desktop, which reports the key wherever the keyboard is.
    Desktop(GlobalAction),
}

impl Holder {
    fn is_key(&self) -> bool {
        matches!(self, Self::Key(_))
    }
}

pub(crate) struct RumbleWindow {
    pub(crate) connection: ConnectionState,
    pub(crate) roster: Entity<RosterView>,
    pub(crate) chat: Entity<ChatView>,
    pub(crate) details: Entity<ui::DetailsPanel>,
    pub(crate) net_bridge: Rc<NetworkBridge>,
    /// STEP 7: the "Settings" menu (currently just the "Talking UI" toggle) — see
    /// `ui::app_menu`'s doc for why this is rendered here rather than relying on `gpui`'s native
    /// OS menu bar (only macOS actually shows one).
    app_menu_bar: Entity<AppMenuBar>,
    /// Best-effort, same `Rc<Option<_>>` share as `RosterView`'s — plays `PttOn`/`PttOff`
    /// optimistically from the key edge itself (see `sound::SoundEvent::PttOn`'s doc: no server echo
    /// exists for either, same reasoning as `SelfMute`/`SelfDeaf`).
    pub(crate) sound_engine: Rc<Option<SoundEngine>>,
    /// The `Hold` shortcuts engaged now, with the key that ends each.
    held: Vec<(Holder, ShortcutAction)>,
    /// The whisper and shout keys held now, and whom each is for.
    held_speech: Vec<(Holder, SpeechTarget)>,
    /// The presses that the desktop reports.
    presses: Presses,
    /// Has the focus while nothing else in the window does. Without any, gpui gives the keys to nobody, and no shortcut
    /// would work until the first click.
    idle_focus: gpui::FocusHandle,
    /// The widths of the tree and of the details, for the next window too.
    split: Entity<ResizableState>,
    /// UX-03 (STEP 9.5): the OS window title last set, so `render` only calls `set_window_title` on change.
    window_title: String,
    recording_mark: Entity<ui::recording::RecordingMark>,
    /// What it hears of the window it is in.
    _window_subscriptions: [Subscription; 3],
    _subscriptions: [Subscription; 4],
}

/// What a press of the volume shortcuts adds or takes away, as in the official client.
const VOLUME_STEP: f32 = 0.1;

impl RumbleWindow {
    pub(crate) fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        roster: Entity<RosterView>,
        net_bridge: Rc<NetworkBridge>,
        sound_engine: Rc<Option<SoundEngine>>,
        app_menu_bar: Entity<AppMenuBar>,
    ) -> Self {
        let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster.clone()));
        // STEP 8.1: wires `RosterView` up to the just-constructed `ChatView` for local echo of a
        // private/arbitrary-channel message sent via the roster context menu — see `RosterView::
        // set_chat`'s doc for why this can't just be a constructor parameter.
        roster.update(cx, |view, _cx| view.set_chat(chat.clone()));
        let idle_focus = cx.focus_handle();
        let window_subscriptions = Self::settle(&idle_focus, window, cx);
        // UX-03 (STEP 9.5): the title bar shows `ui::connection_status`, which other windows also change.
        let status_subscription = ui::connection_status::observe(cx);
        let details = cx.new(|cx| ui::DetailsPanel::new(roster.clone(), net_bridge.clone(), cx));
        let details_subscription = cx.observe(&details, |_, _, cx| cx.notify());
        // The roster tells the title which channel the local user is in.
        let roster_subscription = cx.observe(&roster, |_, _, cx| cx.notify());
        // UX-04 (STEP 9.5): the roster's transmit indicator shows the transmit mode and PTT key, both
        // settings that the Settings window, the audio wizard and the CycleTransmitMode shortcut change.
        let settings_subscription = cx.observe_global::<state::SettingsStore>({
            let roster = roster.clone();
            move |_, cx| roster.update(cx, |_, cx| cx.notify())
        });
        let recording_mark = cx.new(|cx| ui::recording::RecordingMark::new(net_bridge.clone(), cx));
        Self {
            connection: ConnectionState::default(),
            roster,
            chat,
            details,
            net_bridge,
            sound_engine,
            app_menu_bar,
            held: Vec::new(),
            held_speech: Vec::new(),
            presses: Presses::default(),
            idle_focus,
            split: cx.new(|_| ResizableState::default()),
            window_title: String::new(),
            recording_mark,
            _window_subscriptions: window_subscriptions,
            _subscriptions: [status_subscription, roster_subscription, settings_subscription, details_subscription],
        }
    }

    /// Takes the keyboard of `window`, and listens to the window.
    fn settle(idle_focus: &gpui::FocusHandle, window: &mut Window, cx: &mut Context<Self>) -> [Subscription; 3] {
        idle_focus.focus(window, cx);
        [
            // `gpui_component::init` looks at light or dark only once, at the start (STEP 5.1).
            window.observe_window_appearance(|window, cx| Theme::sync_system_appearance(Some(window), cx)),
            cx.on_focus_lost(window, |this, window, cx| this.idle_focus.focus(window, cx)),
            // A key let go of in another window never says so here: without this, the user would keep talking, or stay
            // muted, without knowing.
            cx.observe_window_activation(window, |this, window, cx| {
                if !window.is_window_active() {
                    this.release(Holder::is_key, cx);
                }
            }),
        ]
    }

    /// Moves to `window`, after [`leave_window`](Self::leave_window) and the end of the one before.
    pub(crate) fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self._window_subscriptions = Self::settle(&self.idle_focus, window, cx);
        self.window_title.clear();
        self.chat.update(cx, |chat, cx| chat.rehost(window, cx));
        // An open menu belongs to the window too.
        self.app_menu_bar.update(cx, |bar, cx| bar.reload(cx));
        // The system may have changed between light and dark meanwhile.
        Theme::sync_system_appearance(Some(window), cx);
    }

    /// Ends what cannot outlive its window.
    pub(crate) fn leave_window(&mut self, cx: &mut Context<Self>) {
        self.release(Holder::is_key, cx);
        self.roster.update(cx, |view, _| view.leave_window());
    }

    /// STEP 9: the key-down edge of `action` — `Hold` actions (`PushToTalk`) engage here, `release_shortcut`
    /// handles their key-up; every `Press` action does its whole job here and has no release counterpart.
    /// There may be no window: the desktop reports its keys in the background too.
    fn fire_shortcut(&mut self, action: ShortcutAction, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match action {
            ShortcutAction::PushToTalk => {
                self.net_bridge.set_push_to_talk(true);
                self.play(SoundEvent::PttOn, cx);
            }
            ShortcutAction::MuteSelf => {
                self.roster.update(cx, |view, cx| view.toggle_self_mute(cx));
            }
            ShortcutAction::DeafenSelf => {
                self.roster.update(cx, |view, cx| view.toggle_self_deaf(cx));
            }
            // Not at once: both may come back to this view.
            ShortcutAction::ToggleTalkingUi => cx.defer(ui::app_menu::toggle_talking_ui),
            ShortcutAction::ServerDisconnect => cx.defer(ui::app_menu::disconnect),
            ShortcutAction::OpenSettings => {
                if let Some(window) = window {
                    window.dispatch_action(Box::new(ui::app_menu::OpenSettings), cx);
                }
            }
            ShortcutAction::CycleTransmitMode => {
                let net_bridge = self.net_bridge.clone();
                ui::settings::update_voice_options(&net_bridge, cx, |o| o.transmit_mode = next_transmit_mode(o.transmit_mode));
            }
            ShortcutAction::ClearLog => {
                self.chat.update(cx, |view, cx| view.clear_log(cx));
            }
            ShortcutAction::PushToMute => self.set_push_to_mute(true, cx),
            ShortcutAction::VolumeUp => self.change_output_volume(VOLUME_STEP, window, cx),
            ShortcutAction::VolumeDown => self.change_output_volume(-VOLUME_STEP, window, cx),
        }
    }

    /// The key-down edge of a key for users and channels.
    fn fire_target_key(&mut self, holder: Holder, action: TargetAction, window: Option<&mut Window>, cx: &mut Context<Self>) {
        match action {
            TargetAction::Speak(target) => {
                self.held_speech.push((holder, target));
                self.play(SoundEvent::PttOn, cx);
                self.tell_speech_targets(cx);
            }
            TargetAction::Listen(channel) => {
                if let Some(channel_id) = self.channel_of(&channel, window, cx) {
                    let listening = self.roster.read(cx).roster().is_listening_to(channel_id);
                    self.net_bridge.toggle_channel_listening(channel_id, !listening);
                }
            }
            TargetAction::Join(channel) => {
                if let Some(channel_id) = self.channel_of(&channel, window, cx) {
                    self.net_bridge.move_to_channel(channel_id);
                }
            }
        }
    }

    /// The channel of a key on the present connection. Says so if this server does not have it; without a connection it is
    /// plain why nothing happens.
    fn channel_of(&self, channel: &ChannelChoice, window: Option<&mut Window>, cx: &mut Context<Self>) -> Option<u32> {
        let server = ui::connection_status::connected_server_key(cx)?;
        let found = channel.resolve(self.roster.read(cx).roster(), &server);
        if let Some(window) = window.filter(|_| found.is_none()) {
            window.push_notification(Notification::new().message("This server does not have the channel of this key."), cx);
        }
        found
    }

    /// A shortcut goes down. One that lasts starts only with its first holder.
    fn engage(&mut self, holder: Holder, action: ShortcutAction, window: Option<&mut Window>, cx: &mut Context<Self>) {
        if action.trigger_kind() == TriggerKind::Hold {
            let is_on = self.held.iter().any(|(_, held)| *held == action);
            self.held.push((holder, action));
            if is_on {
                return;
            }
        }
        self.fire_shortcut(action, window, cx);
    }

    /// The desktop reports that the key of `action` is down.
    pub(crate) fn pressed_elsewhere(&mut self, action: GlobalAction, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let settings = cx.global::<state::SettingsStore>().settings();
        let lasts = action.is_held(settings);
        let target = match &action {
            GlobalAction::Target(id) => settings.target_keys.iter().find(|key| key.id == *id).map(|key| key.action.clone()),
            GlobalAction::Shortcut(_) => None,
        };
        if !self.presses.down(action.clone(), lasts, Instant::now()) {
            return;
        }
        let holder = Holder::Desktop(action.clone());
        match (action, target) {
            (GlobalAction::Shortcut(action), _) => self.engage(holder, action, window, cx),
            (GlobalAction::Target(_), Some(target)) => self.fire_target_key(holder, target, window, cx),
            // Removed a moment ago.
            (GlobalAction::Target(_), None) => {}
        }
    }

    /// The desktop reports that the key of `action` is up.
    pub(crate) fn released_elsewhere(&mut self, action: &GlobalAction, cx: &mut Context<Self>) {
        if self.presses.up(action) {
            self.release(|holder| matches!(holder, Holder::Desktop(held) if held == action), cx);
        }
    }

    /// Lets go of all keys that the desktop reports.
    pub(crate) fn release_elsewhere(&mut self, cx: &mut Context<Self>) {
        self.presses.clear();
        self.release(|holder| !holder.is_key(), cx);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn holds(&self, action: ShortcutAction) -> bool {
        self.held.iter().any(|(_, held)| *held == action)
    }

    fn holders(&self) -> impl Iterator<Item = &Holder> {
        self.held.iter().map(|(holder, _)| holder).chain(self.held_speech.iter().map(|(holder, _)| holder))
    }

    /// Ends what the holders that have `ended` held, unless another one holds it too.
    fn release(&mut self, ended: impl Fn(&Holder) -> bool, cx: &mut Context<Self>) {
        let released: BTreeSet<ShortcutAction> = self.held.extract_if(.., |(holder, _)| ended(holder)).map(|(_, action)| action).collect();
        for action in released {
            if !self.held.iter().any(|(_, held)| *held == action) {
                self.release_shortcut(action, cx);
            }
        }
        let held = self.held_speech.len();
        self.held_speech.retain(|(holder, _)| !ended(holder));
        if self.held_speech.len() < held {
            self.play(SoundEvent::PttOff, cx);
            self.tell_speech_targets(cx);
        }
    }

    fn tell_speech_targets(&self, cx: &mut Context<Self>) {
        let targets = self.held_speech.iter().map(|(_, target)| target.clone()).collect();
        self.roster.update(cx, |view, cx| view.speak_to(targets, cx));
    }

    /// The sound of push to talk, which a muted user does not get: nothing is sent.
    fn play(&self, sound: SoundEvent, cx: &App) {
        if self.roster.read(cx).self_mute() {
            return;
        }
        let notices = &cx.global::<state::SettingsStore>().settings().notices;
        if let Some(engine) = self.sound_engine.as_ref().as_ref().filter(|_| notices.ways(NoticeKind::PushToTalk).sound) {
            engine.play(sound, notices.volume);
        }
    }

    fn set_push_to_mute(&mut self, held: bool, cx: &mut Context<Self>) {
        self.net_bridge.set_push_to_mute(held);
        self.roster.update(cx, |view, cx| view.set_push_to_mute(held, cx));
    }

    /// Changes the output volume and shows the new one, which nothing else in this window does.
    fn change_output_volume(&mut self, step: f32, window: Option<&mut Window>, cx: &mut Context<Self>) {
        struct OutputVolumeNotice;
        let output = self.net_bridge.output_volume();
        output.set(((output.value() + step) / VOLUME_STEP).round() * VOLUME_STEP);
        let volume = output.value();
        cx.global_mut::<state::SettingsStore>().set_output_volume(volume);
        if let Some(window) = window {
            let notice = Notification::new().id::<OutputVolumeNotice>().message(format!("Output volume {}", ui::percent_text(volume)));
            window.push_notification(notice, cx);
        }
    }

    /// STEP 9: the key-up edge — only ever called for the `Hold` actions in `held`.
    fn release_shortcut(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        match action {
            ShortcutAction::PushToTalk => {
                self.net_bridge.set_push_to_talk(false);
                self.play(SoundEvent::PttOff, cx);
            }
            ShortcutAction::PushToMute => self.set_push_to_mute(false, cx),
            ShortcutAction::MuteSelf
            | ShortcutAction::DeafenSelf
            | ShortcutAction::ToggleTalkingUi
            | ShortcutAction::ServerDisconnect
            | ShortcutAction::OpenSettings
            | ShortcutAction::CycleTransmitMode
            | ShortcutAction::ClearLog
            | ShortcutAction::VolumeUp
            | ShortcutAction::VolumeDown => {
                debug_assert!(false, "{action:?} is not a Hold action, release_shortcut should never be called for it");
            }
        }
    }
}

impl Render for RumbleWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // UX-03 (STEP 9.5, review F03): the connection state used to be invisible (the title always said
        // "Rumble"). The OS title names channel and server; the title bar shows the same status, a Cancel
        // button while connecting, and the reason when a connection failed or was lost.
        let status = ui::connection_status::current(cx);
        // A dialog takes the keyboard, so the end of a key held now would not be heard here either. Opening one draws the
        // whole window.
        if window.has_active_dialog(cx) && self.holders().any(Holder::is_key) {
            cx.defer_in(window, |this, _, cx| this.release(Holder::is_key, cx));
        }
        let channel = {
            let roster = self.roster.read(cx).roster();
            roster.my_channel_id().and_then(|id| roster.channel_display_name(id)).map(str::to_string)
        };
        let title = status.window_title(channel.as_deref());
        if title != self.window_title {
            window.set_window_title(&title);
            self.window_title = title;
        }
        let status_element = connection_status_element(&status, channel.as_deref(), self.net_bridge.clone(), cx);

        v_flex()
            .size_full()
            .on_action(|_: &ui::app_menu::ShowAbout, window, cx| ui::open_about(window, cx))
            .on_action({
                let (roster, net_bridge) = (self.roster.clone(), self.net_bridge.clone());
                move |action: &ui::app_menu::ActOnMyself, window, cx| ui::act_on_myself(action.0, &roster, &net_bridge, window, cx)
            })
            .on_action({
                let net_bridge = self.net_bridge.clone();
                move |_: &ui::app_menu::EditAccessTokens, window, cx| ui::open_access_tokens(net_bridge.clone(), window, cx)
            })
            .on_action({
                let (roster, net_bridge) = (self.roster.clone(), self.net_bridge.clone());
                move |_: &ui::app_menu::ShowServerInformation, window, cx| ui::open_server_information(roster.clone(), net_bridge.clone(), window, cx)
            })
            .on_action({
                let (roster, net_bridge) = (self.roster.clone(), self.net_bridge.clone());
                move |_: &ui::app_menu::ShowBanList, window, cx| ui::open_ban_list(roster.clone(), net_bridge.clone(), window, cx)
            })
            .on_action({
                let (roster, net_bridge) = (self.roster.clone(), self.net_bridge.clone());
                move |_: &ui::app_menu::ShowRegisteredUsers, window, cx| ui::open_registered_users(roster.clone(), net_bridge.clone(), window, cx)
            })
            .on_action(cx.listener(|this, _: &ui::app_menu::FindInTree, window, cx| {
                this.roster.update(cx, |view, cx| view.open_finder(window, cx));
            }))
            .on_action({
                let net_bridge = self.net_bridge.clone();
                move |_: &ui::app_menu::AddThisServer, window, cx| {
                    if let Some(server) = ui::connection_status::current(cx).unsaved_server() {
                        ui::server_list::open_favorite_dialog(ui::server_list::FavoriteDialog::Keep(server.clone()), net_bridge.clone(), window, cx);
                    }
                }
            })
            // STEP 9: general local-shortcut dispatch, only while this window has keyboard focus. What the desktop has a key
            // for comes through `crate::global_shortcuts` instead (STEP 12), also while this window is in front.
            // **Confirmed live on Wayland** (STEP 6b, still true): a key genuinely isn't delivered at
            // all while the window is unfocused — not a `rumble`/`gpui` bug but Wayland's own security
            // model. Every binding is read fresh from `SettingsStore` on every event (not cached) so a
            // settings change takes effect on the very next keypress. STEP 9 replaced the single
            // dedicated PTT field this used to read with the unified `Settings::shortcuts` map — see
            // `fire_shortcut`/`release_shortcut` below and PLAN.md's STEP 9 entry for the full design.
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                // `is_held` marks OS auto-repeat; only the true press edge should (re-)fire an action —
                // repeating it every autorepeat tick would be harmless but wasteful.
                if event.is_held {
                    return;
                }
                // While a text field has the focus, only bindings that cannot type or edit text fire (UX-04), see
                // `fires_while_writing`.
                let writing = is_writing(window);
                let shortcuts = cx.global::<state::SettingsStore>().settings().shortcuts.clone();
                for (action, combo) in shortcuts {
                    if writing && !fires_while_writing(&combo) {
                        continue;
                    }
                    if combo.matches(&event.keystroke) && global_shortcuts::key_of(&GlobalAction::Shortcut(action), cx).is_none() {
                        this.engage(Holder::Key(combo.key), action, Some(&mut *window), cx);
                    }
                }
                let target_keys = cx.global::<state::SettingsStore>().settings().target_keys.clone();
                for state::TargetKey { id, combo, action } in target_keys {
                    let fires = combo.matches(&event.keystroke) && (!writing || fires_while_writing(&combo));
                    if fires && global_shortcuts::key_of(&GlobalAction::Target(id), cx).is_none() {
                        this.fire_target_key(Holder::Key(combo.key), action, Some(&mut *window), cx);
                    }
                }
            }))
            // The end of a `Hold` action never starts anything, so it is processed while writing too. Only the key
            // counts, not its modifiers: they may be let go of first.
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _window, cx| {
                this.release(|holder| matches!(holder, Holder::Key(key) if *key == event.keystroke.key), cx);
            }))
            // Not the whole window: a click anywhere would take the focus away from the message being written.
            .child(div().absolute().size_0().track_focus(&self.idle_focus))
            .child(
                TitleBar::new()
                    // The title bar's own close button (client-side decorations, e.g. GNOME on Wayland)
                    // calls `window.remove_window()` by default, which skips `on_window_should_close`: route
                    // it through the same check, so the "Disconnect and quit?" prompt and the window
                    // geometry save happen whichever close button the user clicks.
                    .on_close_window(|_, window, cx| {
                        if ui::background::close_requested(window, cx) {
                            window.remove_window();
                        }
                    })
                    .child(
                    // A single child, not two: `TitleBar`'s own layout (`title_bar.rs`) wraps
                    // `self.children` in a `justify_between` row — with exactly one child here it sits
                    // at the start (label, then the menu, then whatever space is left before the native
                    // minimize/maximize/close controls `TitleBar` always appends after); two separate
                    // children would instead get pushed to opposite ends.
                    h_flex()
                        .gap_2()
                        .items_center()
                        // The library's part of the bar around this one grows with its content, and would push the buttons of
                        // the window out. Without a width of its own, this only takes what is left.
                        .w_0()
                        .min_w_0()
                        .flex_1()
                        .child(div().flex_none().text_sm().font_weight(FontWeight::SEMIBOLD).child("Rumble"))
                        // The menu bar would take the width the status needs.
                        .child(div().flex_none().child(self.app_menu_bar.clone()))
                        .children(status_element)
                        // Last, since the status takes the room that is left; it stays even in a narrow window.
                        .child(self.recording_mark.clone()),
                ),
            )
            .child(
                div().flex_1().overflow_hidden().child(
                    // The chat gives and takes the space when the window or the details panel changes.
                    h_resizable("main-split")
                        .with_state(&self.split)
                        .child(resizable_panel().size(px(260.0)).size_range(px(180.0)..px(420.0)).flex_none().fixed().child(self.roster.clone()))
                        .child(resizable_panel().child(self.chat.clone()))
                        .child(
                            resizable_panel()
                                .size(px(300.0))
                                .size_range(px(300.0)..px(600.0))
                                .flex_none()
                                .fixed()
                                .visible(self.details.read(cx).is_open())
                                .child(self.details.clone()),
                        ),
                ),
            )
    }
}

/// The title bar's connection status (UX-03): "Connecting to X…", "Lobby on X", "Connection lost", or "Couldn't
/// connect to X" plus the reason after an alert icon. `None` while idle.
fn connection_status_element(
    status: &ui::connection_status::ConnectionStatus,
    channel: Option<&str>,
    net_bridge: Rc<NetworkBridge>,
    cx: &App,
) -> Option<gpui::AnyElement> {
    use gpui_component::button::Button;
    use gpui_component::{ActiveTheme, Icon, IconName, Sizable};

    let line = status.status_line(channel)?;
    let connecting = *status.shown_phase() == ui::connection_status::Phase::Connecting;
    let error = status.error().map(str::to_string);
    Some(
        h_flex()
            .id("connection-status")
            .debug_selector(|| "connection-status".to_string())
            .gap_1p5()
            .items_center()
            .min_w_0()
            .flex_1()
            .overflow_hidden()
            .text_sm()
            .when_some(error.clone(), |this, error| {
                // It may be cut off.
                this.tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(error.clone()).build(window, cx))
            })
            .child(crate::ui::toolbar_divider(cx))
            .when(error.is_some() || status.is_reconnecting(), |this| this.child(Icon::new(IconName::TriangleAlert).flex_none().text_color(cx.theme().danger)))
            .child(
                div()
                    .debug_selector(|| "connection-line".to_string())
                    .min_w_0()
                    .truncate()
                    .text_color(cx.theme().foreground)
                    .child(line),
            )
            .when_some(error, |this, error| {
                this.child(
                    div()
                        // Gives way before the name of the server does.
                        .flex_shrink(1000.)
                        .min_w_0()
                        .truncate()
                        .text_color(cx.theme().muted_foreground)
                        .child(error),
                )
            })
            // Otherwise the sidebar has the button, in the place of the channels.
            .when(connecting && channel.is_some(), |this| {
                this.child(
                    Button::new("cancel-connect")
                        .flex_none()
                        .debug_selector(|| "cancel-connect".to_string())
                        .small()
                        .label("Cancel")
                        .on_click(move |_, _, cx| ui::connecting::cancel(&net_bridge, cx)),
                )
            })
            .into_any_element(),
    )
}

#[cfg(test)]
pub(crate) mod test_support {
    use std::path::PathBuf;

    /// A temporary directory of its own for the settings, removed on drop.
    pub(crate) struct TestSettingsDir {
        pub(crate) path: PathBuf,
    }

    impl TestSettingsDir {
        pub(crate) fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            Self { path: std::env::temp_dir().join(format!("rumble-main-test-{nanos}")) }
        }
    }

    impl Drop for TestSettingsDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::UserState;

    use super::test_support::TestSettingsDir;
    use super::*;
    use crate::chat;
    use crate::event_loop::tell;
    use crate::net::VoiceOptions;
    use crate::state::{DesktopText, Notice};

    /// STEP 9: `CycleTransmitMode` must visit every mode and return to where it started — matches the
    /// order `ui::settings::transmit_mode_options` lists on the Voice page's dropdown.
    #[test]
    fn cycling_transmit_mode_visits_every_mode_and_wraps_around() {
        assert_eq!(next_transmit_mode(TransmitMode::Ptt), TransmitMode::Voice);
        assert_eq!(next_transmit_mode(TransmitMode::Voice), TransmitMode::Continuous);
        assert_eq!(next_transmit_mode(TransmitMode::Continuous), TransmitMode::Ptt);
    }

    #[test]
    fn only_function_keys_fire_while_writing() {
        for key in ["f1", "f8", "F12", "f24"] {
            assert!(fires_while_writing(&state::KeyCombo::bare(key)), "{key}");
        }
        let mut ctrl_f8 = state::KeyCombo::bare("f8");
        ctrl_f8.modifiers.control = true;
        assert!(fires_while_writing(&ctrl_f8));
        for key in ["h", "f", "1", "space", "enter", "f0", "f25", "fx", "escape"] {
            assert!(!fires_while_writing(&state::KeyCombo::bare(key)), "{key}");
        }
        let mut ctrl_v = state::KeyCombo::bare("v");
        ctrl_v.modifiers.control = true;
        assert!(!fires_while_writing(&ctrl_v), "editing shortcuts of the text field must stay suppressed");
    }

    /// Regression test for a reported bug ("messages received but not sent"): exercises the *real*
    /// window layout (`RosterView` + `ChatView` side by side, exactly as `main` constructs it) with a
    /// real simulated mouse click on the compose box — not a programmatic `InputState::focus()` call,
    /// since click-driven focus and a direct `focus()` call aren't necessarily equivalent (different
    /// key-context wiring could in principle engage differently). Diagnosis found no bug in this code
    /// path: this passed on the first run once `debug_bounds`/`debug_selector` were wired up to find
    /// the compose box's real on-screen position, and a live send against a real test server (outside
    /// this test) confirmed the same. Kept as a permanent regression test — `ui::chat`'s own test only
    /// exercised `ChatView` in isolation, never the full window, which is closer to what a user
    /// actually interacts with.
    #[gpui::test]
    async fn full_window_pressing_enter_sends_the_composed_message(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        // STEP 7.1: `RumbleWindow`'s PTT key handling now reads `SettingsStore` on every keystroke
        // (including the "hello"/enter this test types) — a real per-user path would work too, but a
        // temp one keeps this test from ever touching it, same rationale as every other `*Store::at`
        // test helper in this codebase.
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| cx.set_global(state::SettingsStore::at(settings_dir.path.join("settings.toml"))));

        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    view.roster_mut().apply_user_state(&UserState {
                        session: Some(1),
                        name: Some("me".into()),
                        channel_id: Some(0),
                        ..Default::default()
                    });
                });
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };

        let rumble_window = holder.borrow_mut().take().unwrap();
        let chat = cx.update(|_window, cx| rumble_window.read(cx).chat.clone());

        let bounds = cx.debug_bounds("chat-input").expect("chat-input element should have rendered bounds");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.log().messages.len(), 1, "expected the outgoing message to be recorded in the log");
        });
    }

    /// Ctrl+F from the message box, a part of a name, Enter: the user is selected in the whole tree, with their channel open. And an
    /// event reaches the chat and the desktop as chosen.
    #[gpui::test]
    async fn full_window_finds_a_user_and_tells_about_events(cx: &mut gpui::TestAppContext) {
        use mumble_client::mumble_proto::tcp::ChannelState;
        use state::RowKind;

        cx.update(gpui_component::init);
        cx.update(ui::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            cx.set_global(state::SettingsStore::at(settings_dir.path.join("settings.toml")));
            cx.set_app_identity("me.nico9889.rumble", "rumble");
        });
        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);
        let (_root_view, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    let roster = view.roster_mut();
                    roster.my_session = Some(1);
                    for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Games"), (2, Some(1), "Chess")] {
                        roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
                    }
                    for (session, name, channel_id) in [(1, "me", 0), (2, "Anna", 2), (3, "Hannah", 0)] {
                        roster.apply_user_state(&UserState { session: Some(session), name: Some(name.into()), channel_id: Some(channel_id), ..Default::default() });
                    }
                    view.set_collapsed(1, true);
                });
                let app_menu_bar = AppMenuBar::new(cx);
                let window_view = cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(window_view.clone());
                Root::new(window_view, window, cx)
            })
        };
        let rumble_window = holder.borrow_mut().take().expect("the window's builder has run");
        let (roster, chat) = cx.update(|_, cx| (rumble_window.read(cx).roster.clone(), rumble_window.read(cx).chat.clone()));
        let selected = |cx: &mut gpui::VisualTestContext| roster.update(cx, |view, _| view.selected());

        let bounds = cx.debug_bounds("chat-input").expect("the message box is there");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        let find_key = if cfg!(target_os = "macos") { "cmd-f" } else { "ctrl-f" };
        cx.simulate_keystrokes(find_key);
        assert!(cx.debug_bounds("roster-finder").is_some(), "the search opens from the message box too");
        cx.simulate_input("ann");
        assert_eq!(selected(cx), Some(RowKind::User(3)), "the first one in the tree");
        cx.simulate_keystrokes("down down");
        assert_eq!(selected(cx), Some(RowKind::User(2)), "the last one stays");
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("roster-finder").is_none());
        roster.update(cx, |view, _| assert!(!view.is_collapsed(1), "Anna's channel is open"));
        assert_eq!(selected(cx), Some(RowKind::User(2)));

        // What is typed there fires no shortcut, but a key that cannot type does.
        let muted = |cx: &mut gpui::VisualTestContext| roster.read_with(cx, |view, _| view.self_mute());
        cx.update(|_, cx| cx.global_mut::<state::SettingsStore>().bind_shortcut(ShortcutAction::MuteSelf, state::KeyCombo::bare("h")));
        cx.simulate_keystrokes(find_key);
        cx.simulate_input("hann");
        assert!(!muted(cx));
        cx.update(|_, cx| cx.global_mut::<state::SettingsStore>().bind_shortcut(ShortcutAction::MuteSelf, state::KeyCombo::bare("f9")));
        cx.simulate_keystrokes("f9");
        assert!(muted(cx));
        cx.simulate_keystrokes("escape");

        // Escape goes back to where the search began.
        cx.simulate_keystrokes(find_key);
        cx.simulate_input("root");
        assert_eq!(selected(cx), Some(RowKind::Channel(0)));
        cx.simulate_keystrokes("escape");
        assert!(cx.debug_bounds("roster-finder").is_none());
        assert_eq!(selected(cx), Some(RowKind::User(2)));

        let moved = |line: &str| Notice {
            line: Some(line.into()),
            desktop: Some(DesktopText { title: line.into(), body: String::new() }),
            from: Some(2),
            ..Notice::new(NoticeKind::Moved, SoundEvent::SelfChannelJoinOther)
        };
        let ways = |chat, desktop| state::Ways { chat, sound: true, desktop };
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.deactivate_window();
        cx.update(|_, cx| {
            cx.global_mut::<state::SettingsStore>().change_notices(|notices| notices.set_ways(NoticeKind::Moved, ways(true, false)));
            tell(moved("only in the chat"), &roster, &chat, &None, cx);
            cx.global_mut::<state::SettingsStore>().change_notices(|notices| notices.set_ways(NoticeKind::Moved, ways(false, true)));
            tell(moved("only on the desktop"), &roster, &chat, &None, cx);
            let ignore = state::LocalUserPrefs { local_ignore: true, ..Default::default() };
            roster.update(cx, |view, cx| view.set_local_prefs(cx, 2, None, ignore));
            tell(moved("from somebody ignored"), &roster, &chat, &None, cx);
        });
        chat.update(cx, |chat, _| {
            let lines: Vec<_> = chat.log().messages.iter().map(|message| message.document.to_plain_text()).collect();
            assert_eq!(lines, ["only in the chat"]);
        });
        cx.executor().advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
        let shown: Vec<_> = cx.shown_system_notifications().into_iter().map(|shown| shown.title).collect();
        assert_eq!(shown, ["only on the desktop"]);
    }

    /// Regression test for a real bug caught live, through the *full* window (`RumbleWindow`'s
    /// roster/chat `h_resizable` split, exactly as `main` constructs it) — see `ui::chat::render_list`'s
    /// doc for the full story. `ui::chat`'s own `bubble_width_grows_with_content_up_to_the_max_width_cap`
    /// test exercises `ChatView` in isolation and passed throughout, even while this was still broken
    /// live: the real `h_resizable` split ancestry (absent from that test) turned out to matter, so this
    /// covers it too. A long list message (the exact shape of the bug report — a `"* item: description"`
    /// line long enough to need wrapping) must produce a bubble that's both wider than a short one-word
    /// message (rules out "collapsed to the same near-minimum width regardless of content") and taller
    /// than it by more than a single line (rules out "wide enough in theory but the text silently
    /// overflows on one line instead of wrapping" — a width-only assertion can't tell that apart from a
    /// real wrap).
    #[gpui::test]
    async fn full_window_long_list_message_bubble_is_wider_than_a_short_message(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);

        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);
        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    view.roster_mut().apply_user_state(&UserState {
                        session: Some(1),
                        name: Some("me".into()),
                        channel_id: Some(0),
                        ..Default::default()
                    });
                });
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                rumble_window.update(cx, |rumble_window, cx| {
                    let short = chat::markdown_to_html("hi");
                    // Same shape as the bug report screenshot: a single `"* item: description"` line,
                    // long enough that it can't possibly fit on one line at any sane bubble width.
                    let long = chat::markdown_to_html(&format!(
                        "* {}",
                        "register: Register the current user to the platform and log ".repeat(6)
                    ));
                    rumble_window.chat.update(cx, |chat, _cx| {
                        chat.log_outgoing(state::MessageScope::Channel, "me".into(), Some(1), Some(0), None, &short);
                        chat.log_outgoing(state::MessageScope::Channel, "me".into(), Some(1), Some(0), None, &long);
                    });
                });
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };
        let _rumble_window = holder.borrow_mut().take().unwrap();

        let short_bounds = cx.debug_bounds("chat-bubble-0").expect("chat-bubble-0 should have rendered bounds");
        let long_bounds = cx.debug_bounds("chat-bubble-1").expect("chat-bubble-1 should have rendered bounds");
        let w_panel = cx.debug_bounds("chat-log").expect("chat-log should have rendered bounds").size.width;
        let (w_short, w_long) = (short_bounds.size.width, long_bounds.size.width);
        let (h_short, h_long) = (short_bounds.size.height, long_bounds.size.height);

        assert!(
            w_short < w_long,
            "short bubble ({w_short:?}) should be narrower than the long list bubble ({w_long:?}) — got collapsed to the same width regardless of content"
        );
        assert!(w_long <= w_panel / 2. + px(1.), "long bubble ({w_long:?}) should be capped at 50% of the chat panel ({w_panel:?}), not overflow it");
        assert!(
            h_long > h_short * 1.5,
            "long bubble ({h_long:?} tall) should span multiple wrapped lines, not stay a single line ({h_short:?} tall) despite being far too long to fit one"
        );
    }

    /// STEP 9 regression test for the most-debated design decision of this STEP: a shortcut bound to a
    /// plain printable key must not fire while the user is typing that same letter into the compose box
    /// — binds `MuteSelf` to `"h"` (present in "hello"), types "hello" into a real, click-focused compose
    /// box, and asserts both that the message still went out untouched *and* that self-mute never
    /// engaged. Same real-window construction as `full_window_pressing_enter_sends_the_composed_message`
    /// (`RosterView` + `ChatView`, real simulated click + keystrokes, not a programmatic focus call).
    #[gpui::test]
    async fn typing_in_the_compose_box_does_not_trigger_a_bound_shortcut(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            let mut store = state::SettingsStore::at(settings_dir.path.join("settings.toml"));
            store.bind_shortcut(ShortcutAction::MuteSelf, state::KeyCombo::bare("h"));
            cx.set_global(store);
        });

        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    view.roster_mut().apply_user_state(&UserState {
                        session: Some(1),
                        name: Some("me".into()),
                        channel_id: Some(0),
                        ..Default::default()
                    });
                });
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };

        let rumble_window = holder.borrow_mut().take().unwrap();
        let (chat, roster) = cx.update(|_window, cx| {
            let window = rumble_window.read(cx);
            (window.chat.clone(), window.roster.clone())
        });

        let bounds = cx.debug_bounds("chat-input").expect("chat-input element should have rendered bounds");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.log().messages.len(), 1, "the message should still go out normally while composing");
        });
        roster.update(cx, |roster, _cx| {
            assert!(!roster.self_mute(), "the 'h' in \"hello\" must not have engaged self-mute while composing");
        });
    }

    #[gpui::test]
    async fn a_whisper_key_reaches_the_selection_and_ends_wherever_the_focus_goes(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            let mut store = state::SettingsStore::at(settings_dir.path.join("settings.toml"));
            let action = TargetAction::Speak(SpeechTarget::Selected);
            store.save_target_key(None, state::TargetKey::new(state::KeyCombo::bare("f7"), action));
            cx.set_global(store);
        });
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::default();
        let (_root_view, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    for (session, name) in [(1, "me"), (2, "Anna"), (3, "Bob")] {
                        view.roster_mut().apply_user_state(&UserState { session: Some(session), name: Some(name.into()), channel_id: Some(0), ..Default::default() });
                    }
                    view.select(state::RowKind::User(2));
                });
                *holder.borrow_mut() = Some(roster.clone());
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window = cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                Root::new(rumble_window, window, cx)
            })
        };
        let roster = holder.borrow_mut().take().unwrap();
        let users = |cx: &mut gpui::VisualTestContext| roster.read_with(cx, |view, _| view.reach().map(|reach| reach.users.clone()));
        let bounds = cx.debug_bounds("chat-input").expect("chat-input element should have rendered bounds");
        let f7 = || gpui::Keystroke::parse("f7").unwrap();

        cx.simulate_event(gpui::KeyDownEvent { keystroke: f7(), is_held: false, prefer_character_input: false });
        assert_eq!(users(cx), Some(vec!["Anna".to_string()]), "nothing was clicked since the start");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        roster.update(cx, |view, cx| {
            view.select(state::RowKind::User(3));
            cx.notify();
        });
        assert_eq!(users(cx), Some(vec!["Bob".to_string()]), "the selection has changed while the key is held");
        cx.simulate_event(gpui::KeyUpEvent { keystroke: f7() });
        assert_eq!(users(cx), None);

        cx.simulate_event(gpui::KeyDownEvent { keystroke: f7(), is_held: false, prefer_character_input: false });
        assert!(users(cx).is_some());
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.deactivate_window();
        assert_eq!(users(cx), None, "the key may be let go of in another window");

        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.simulate_event(gpui::KeyDownEvent { keystroke: f7(), is_held: false, prefer_character_input: false });
        assert!(users(cx).is_some());
        cx.update(|window, cx| roster.update(cx, |view, cx| view.open_finder(window, cx)));
        cx.run_until_parked();
        assert!(users(cx).is_some(), "still held in the search field");
        cx.simulate_event(gpui::KeyUpEvent { keystroke: f7() });
        assert_eq!(users(cx), None);

        cx.simulate_event(gpui::KeyDownEvent { keystroke: f7(), is_held: false, prefer_character_input: false });
        assert!(users(cx).is_some());
        cx.update(|window, cx| window.open_alert_dialog(cx, |alert, _, _| alert.title("A question")));
        cx.run_until_parked();
        assert_eq!(users(cx), None, "a dialog keeps the keys, so the end of this one would not be heard");
    }

    /// UX-04 (STEP 9.5) regression test: a shortcut on a function key (push-to-talk's default, F8, is one) must
    /// still fire while the compose box has focus. Uses `MuteSelf` on F9 because its effect is observable
    /// on `RosterView` (push-to-talk's own effect lives on the network thread).
    #[gpui::test]
    async fn a_function_key_shortcut_fires_while_the_compose_box_has_focus(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            let mut store = state::SettingsStore::at(settings_dir.path.join("settings.toml"));
            store.bind_shortcut(ShortcutAction::MuteSelf, state::KeyCombo::bare("f9"));
            cx.set_global(store);
        });

        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };

        let rumble_window = holder.borrow_mut().take().unwrap();
        let roster = cx.update(|_window, cx| rumble_window.read(cx).roster.clone());

        let bounds = cx.debug_bounds("chat-input").expect("chat-input element should have rendered bounds");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.simulate_input("hi");
        cx.simulate_keystrokes("f9");

        roster.update(cx, |roster, _cx| {
            assert!(roster.self_mute(), "F9 must reach the shortcut dispatch even while composing");
        });
    }

    /// STEP 9.8: the chat log's Clear is a bindable shortcut (`ClearLog`); on a function key it also fires while
    /// the compose box has focus.
    #[gpui::test]
    async fn the_clear_log_shortcut_clears_the_chat_log(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            let mut store = state::SettingsStore::at(settings_dir.path.join("settings.toml"));
            store.bind_shortcut(ShortcutAction::ClearLog, state::KeyCombo::bare("f12"));
            cx.set_global(store);
        });

        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };

        let rumble_window = holder.borrow_mut().take().unwrap();
        let chat = cx.update(|_window, cx| rumble_window.read(cx).chat.clone());
        chat.update(cx, |chat, cx| {
            chat.push_system_message("one".to_string());
            chat.push_system_message("two".to_string());
            cx.notify();
        });

        let bounds = cx.debug_bounds("chat-input").expect("chat-input element should have rendered bounds");
        cx.simulate_click(bounds.center(), gpui::Modifiers::default());
        cx.simulate_keystrokes("f12");

        chat.update(cx, |chat, _cx| assert!(chat.log().messages.is_empty(), "F12 (Clear chat log) empties the log"));
    }

    /// UX-03 (STEP 9.5): while an attempt runs, the title bar says so and offers Cancel; the OS title follows.
    #[gpui::test]
    async fn the_title_bar_shows_a_connection_attempt(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| cx.set_global(state::SettingsStore::at(settings_dir.path.join("settings.toml"))));

        let holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        let (net_bridge, _net_events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
        let net_bridge = Rc::new(net_bridge);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                let app_menu_bar = AppMenuBar::new(cx);
                let rumble_window =
                    cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge.clone(), Rc::new(None), app_menu_bar));
                *holder.borrow_mut() = Some(rumble_window.clone());
                Root::new(rumble_window, window, cx)
            })
        };
        let rumble_window = holder.borrow_mut().take().unwrap();

        assert!(cx.debug_bounds("connection-status").is_none(), "nothing to show while idle");
        cx.update(|_window, cx| {
            ui::connection_status::begin_connecting(
                ui::connection_status::ConnectTarget::test("Home"),
                cx,
            );
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("connection-status").is_some(), "the attempt must be visible in the title bar");
        cx.update(|_window, cx| {
            assert_eq!(rumble_window.read(cx).window_title, "Connecting to Home… - rumble");
        });

        // However long the texts are, the buttons of the window stay free, and so does Cancel.
        let width = px(800.);
        cx.simulate_resize(gpui::size(width, px(600.)));
        // As on GNOME, where rumble draws them.
        let handle = cx.update(|window, _| window.window_handle());
        cx.simulate_window_decorations_change(handle, gpui::Decorations::Client { tiling: gpui::Tiling::default() });
        cx.update(|window, _| window.refresh());
        let free = width - gpui_component::TITLE_BAR_HEIGHT * 3.;
        let long = "a name that goes on and on ".repeat(8);
        let fits = |what: &str, cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            for part in ["connection-status", "connection-line"] {
                let right = cx.debug_bounds(part).expect("the status is drawn").right();
                assert!(right <= free, "{part} ends at {right} while {what}");
            }
        };
        cx.update(|_, cx| ui::connection_status::begin_connecting(ui::connection_status::ConnectTarget::test(&long), cx));
        fits("connecting", cx);
        assert!(cx.debug_bounds("cancel-connect").is_none() && cx.debug_bounds("roster-empty-cancel").is_some(), "Cancel is in the sidebar");
        rumble_window.update(cx, |window, cx| {
            window.roster.update(cx, |roster, _| {
                use mumble_client::mumble_proto::tcp::{ChannelState, UserState};
                let roster = roster.roster_mut();
                roster.apply_channel_state(&ChannelState { channel_id: Some(0), name: Some("Root".into()), ..Default::default() });
                roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
                roster.my_session = Some(1);
            });
            cx.notify();
        });
        fits("connecting to another server", cx);
        let cancel = cx.debug_bounds("cancel-connect").expect("the sidebar shows the channels").right();
        assert!(cancel <= free, "Cancel ends at {cancel}");
        cx.update(|_, cx| {
            let cause = crate::net::DisconnectCause::Unreachable("No route to host. ".repeat(20));
            ui::connection_status::apply_event(&crate::net::NetEvent::ServerDisconnected { cause, retry_in: None }, cx);
        });
        fits("showing a reason", cx);
    }
}
