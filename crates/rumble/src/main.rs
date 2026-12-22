use std::cell::RefCell;
use std::collections::BTreeMap;
#[cfg(test)]
use std::path::PathBuf;
use std::rc::Rc;

use gpui::{
    App, Bounds, Context, Entity, FontWeight, Subscription, Window, WindowBounds, WindowDecorations,
    WindowOptions, div, prelude::*, px, size,
};
use gpui_component::menu::AppMenuBar;
use gpui_component::notification::Notification;
use gpui_component::resizable::{h_resizable, resizable_panel};
use gpui_component::{Root, Theme, ThemeRegistry, TitleBar, WindowExt, h_flex, v_flex};

#[cfg(test)]
mod alloc_count;
mod app_identity;
mod audio;
mod chat;
mod config_file;
mod identity;
mod keychain;
mod migration;
mod net;
mod notify;
mod secret_store;
mod secure_fs;
mod servers;
mod sound;
mod state;
mod ui;

use net::{NetEvent, NetworkBridge, TransmitMode};
#[cfg(test)]
use net::VoiceOptions;
use sound::{SoundEngine, SoundEvent};
use state::{ChannelChoice, ConnectionState, DesktopText, Notice, NoticeKind, Parties, ShortcutAction, SpeechTarget, TargetAction, TriggerKind};
use ui::{ChatView, RosterView, assets::Assets};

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

/// STEP 7.1: mirrors the original client's own silent `CertWizard::generateNewCert()` fallback
/// (`main.cpp`) — if `IdentityStore::list()` is completely empty (first launch, or every identity was
/// deleted), generate one now, quietly, and mark it active, instead of leaving `rumble` connecting
/// anonymously until a user happens to find the new Identity settings page (`ui::settings`). Never
/// blocks startup: any failure (no home directory, a write error) is logged and otherwise ignored, same
/// "never let setup fail the whole app" precedent as `SoundEngine::new`/`audio::AudioController::open`.
fn ensure_default_identity(cx: &mut App) {
    let Ok(store) = keychain::identity_store(cx) else { return };
    let Ok(existing) = store.list() else { return };
    if !existing.is_empty() {
        return;
    }
    // The Keychain could ask the user something before there is a window. When the Settings window opens, the key moves there
    // if the user wants it there.
    store.set_use_keychain(false);
    match store.generate("rumble", identity::CertificateSubject::default()) {
        Ok(stored) => {
            let settings = cx.global_mut::<state::SettingsStore>();
            settings.set_active_identity_path(Some(stored.path));
            // Now that the identity exists, no later start would make it the active one.
            if let Err(e) = settings.save_now() {
                tracing::warn!("failed to save which identity is active: {e}");
            }
        }
        Err(e) => tracing::warn!("failed to auto-generate a default identity: {e}"),
    }
}

struct RumbleWindow {
    connection: ConnectionState,
    roster: Entity<RosterView>,
    chat: Entity<ChatView>,
    details: Entity<ui::DetailsPanel>,
    net_bridge: Rc<NetworkBridge>,
    /// STEP 7: the "Settings" menu (currently just the "Talking UI" toggle) — see
    /// `ui::app_menu`'s doc for why this is rendered here rather than relying on `gpui`'s native
    /// OS menu bar (only macOS actually shows one).
    app_menu_bar: Entity<AppMenuBar>,
    /// Best-effort, same `Rc<Option<_>>` share as `RosterView`'s — plays `PttOn`/`PttOff`
    /// optimistically from the key edge itself (see `sound::SoundEvent::PttOn`'s doc: no server echo
    /// exists for either, same reasoning as `SelfMute`/`SelfDeaf`).
    sound_engine: Rc<Option<SoundEngine>>,
    /// The `Hold` shortcuts engaged now, with the key that ends each.
    held: BTreeMap<ShortcutAction, String>,
    /// The whisper and shout keys held now, and whom each is for.
    held_speech: Vec<(String, SpeechTarget)>,
    /// Has the focus while nothing else in the window does. Without any, gpui gives the keys to nobody, and no shortcut
    /// would work until the first click.
    idle_focus: gpui::FocusHandle,
    /// UX-03 (STEP 9.5): the OS window title last set, so `render` only calls `set_window_title` on change.
    window_title: String,
    /// Keeps the system-appearance observer (see `new`) alive for the window's lifetime — dropping a
    /// `Subscription` cancels it.
    _subscriptions: Vec<Subscription>,
}

/// What a press of the volume shortcuts adds or takes away, as in the official client.
const VOLUME_STEP: f32 = 0.1;

impl RumbleWindow {
    fn new(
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
        // `gpui_component::init` only resolves light/dark once, at startup (`Theme::sync_system_appearance(None, cx)`
        // inside `theme::init`) — this keeps it in sync for the rest of the window's life whenever the OS
        // appearance changes underneath it (STEP 5.1: was previously frozen at whatever it was at launch).
        let appearance_subscription = window.observe_window_appearance(|window, cx| {
            Theme::sync_system_appearance(Some(window), cx);
        });
        // A key let go of in another window never says so here: without this, the user would keep talking, or stay
        // muted, without knowing.
        let idle_focus = cx.focus_handle();
        idle_focus.focus(window, cx);
        let focus_subscription = cx.on_focus_lost(window, |this, window, cx| this.idle_focus.focus(window, cx));
        let activation_subscription = cx.observe_window_activation(window, |this, window, cx| {
            if !window.is_window_active() {
                this.release_all(cx);
            }
        });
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
        Self {
            connection: ConnectionState::default(),
            roster,
            chat,
            details,
            net_bridge,
            sound_engine,
            app_menu_bar,
            held: BTreeMap::new(),
            held_speech: Vec::new(),
            idle_focus,
            window_title: String::new(),
            _subscriptions: vec![focus_subscription, activation_subscription, appearance_subscription, status_subscription, roster_subscription, settings_subscription, details_subscription],
        }
    }

    /// STEP 9: the key-down edge of `action` — `Hold` actions (`PushToTalk`) engage here, `release_shortcut`
    /// handles their key-up; every `Press` action does its whole job here and has no release counterpart.
    /// `ToggleTalkingUi`/`ServerDisconnect`/`OpenSettings` reuse `ui::app_menu`'s existing actions via
    /// `Window::dispatch_action` rather than duplicating their handler bodies — `dispatch_action_on_node`
    /// (`gpui`) checks the app-global listeners `ui::app_menu::init` registers via `cx.on_action` before
    /// anything element-local, so this reaches the exact same code path a menu click does.
    fn fire_shortcut(&mut self, action: ShortcutAction, window: &mut Window, cx: &mut Context<Self>) {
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
            ShortcutAction::ToggleTalkingUi => {
                window.dispatch_action(Box::new(ui::app_menu::ToggleTalkingUi), cx);
            }
            ShortcutAction::ServerDisconnect => {
                window.dispatch_action(Box::new(ui::app_menu::Disconnect), cx);
            }
            ShortcutAction::OpenSettings => {
                window.dispatch_action(Box::new(ui::app_menu::OpenSettings), cx);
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
    fn fire_target_key(&mut self, key: String, action: TargetAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            TargetAction::Speak(target) => {
                self.held_speech.push((key, target));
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
    fn channel_of(&self, channel: &ChannelChoice, window: &mut Window, cx: &mut Context<Self>) -> Option<u32> {
        let server = ui::connection_status::connected_server_key(cx)?;
        let found = channel.resolve(self.roster.read(cx).roster(), &server);
        if found.is_none() {
            window.push_notification(Notification::new().message("This server does not have the channel of this key."), cx);
        }
        found
    }

    /// Ends everything a held key does.
    fn release_all(&mut self, cx: &mut Context<Self>) {
        for action in std::mem::take(&mut self.held).into_keys() {
            self.release_shortcut(action, cx);
        }
        self.release_speech(|_| true, cx);
    }

    /// Ends the whispers and shouts whose key is `ended`.
    fn release_speech(&mut self, ended: impl Fn(&str) -> bool, cx: &mut Context<Self>) {
        let held = self.held_speech.len();
        self.held_speech.retain(|(key, _)| !ended(key));
        if self.held_speech.len() < held {
            self.play(SoundEvent::PttOff, cx);
            self.tell_speech_targets(cx);
        }
    }

    fn tell_speech_targets(&self, cx: &mut Context<Self>) {
        let targets = self.held_speech.iter().map(|(_, target)| target.clone()).collect();
        self.roster.update(cx, |view, cx| view.speak_to(targets, cx));
    }

    /// The sound of push to talk.
    fn play(&self, sound: SoundEvent, cx: &App) {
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
    fn change_output_volume(&mut self, step: f32, window: &mut Window, cx: &mut Context<Self>) {
        struct OutputVolumeNotice;
        let output = self.net_bridge.output_volume();
        output.set(((output.value() + step) / VOLUME_STEP).round() * VOLUME_STEP);
        let volume = output.value();
        cx.global_mut::<state::SettingsStore>().set_output_volume(volume);
        let notice = Notification::new().id::<OutputVolumeNotice>().message(format!("Output volume {}", ui::percent_text(volume)));
        window.push_notification(notice, cx);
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
        if window.has_active_dialog(cx) && !(self.held.is_empty() && self.held_speech.is_empty()) {
            cx.defer_in(window, |this, _, cx| this.release_all(cx));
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
            // STEP 9: general local-shortcut dispatch, only while this window has keyboard focus —
            // `gpui` 0.2.2 has no global-hotkey API (verified: no `global_shortcut`/`hotkey` anywhere in
            // its source), so true system-wide bindings are out of scope (PLAN.md's STEP 12).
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
                    if combo.matches(&event.keystroke) {
                        if action.trigger_kind() == TriggerKind::Hold {
                            this.held.insert(action, combo.key.clone());
                        }
                        this.fire_shortcut(action, window, cx);
                    }
                }
                let target_keys = cx.global::<state::SettingsStore>().settings().target_keys.clone();
                for state::TargetKey { combo, action } in target_keys {
                    if combo.matches(&event.keystroke) && (!writing || fires_while_writing(&combo)) {
                        this.fire_target_key(combo.key, action, window, cx);
                    }
                }
            }))
            // The end of a `Hold` action never starts anything, so it is processed while writing too. Only the key
            // counts, not its modifiers: they may be let go of first.
            .on_key_up(cx.listener(|this, event: &gpui::KeyUpEvent, _window, cx| {
                let ended = this.held.extract_if(.., |_, key| *key == event.keystroke.key);
                for (action, _) in ended.collect::<Vec<_>>() {
                    this.release_shortcut(action, cx);
                }
                this.release_speech(|key| *key == event.keystroke.key, cx);
            }))
            // Not the whole window: a click anywhere would take the focus away from the message being written.
            .child(div().absolute().size_0().track_focus(&self.idle_focus))
            .child(
                TitleBar::new()
                    // The title bar's own close button (client-side decorations, e.g. GNOME on Wayland)
                    // calls `window.remove_window()` by default, which skips `on_window_should_close`: route
                    // it through the same check, so the "Disconnect and quit?" prompt and the window
                    // geometry save happen whichever close button the user clicks.
                    .on_close_window({
                        let root = cx.entity();
                        let net_bridge = self.net_bridge.clone();
                        move |_, window, cx| {
                            if close_requested(&root, &net_bridge, window, cx) {
                                window.remove_window();
                            }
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
                        .min_w_0()
                        .flex_1()
                        .child(div().text_sm().font_weight(FontWeight::SEMIBOLD).child("Rumble"))
                        // The menu bar would take the width the status needs.
                        .child(div().flex_none().child(self.app_menu_bar.clone()))
                        .children(status_element),
                ),
            )
            .child(
                div().flex_1().overflow_hidden().child(
                    // The chat gives and takes the space when the window or the details panel changes.
                    h_resizable("main-split")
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

/// The title bar's connection status (UX-03): "Connecting to X…" with Cancel, "Lobby on X", or "Couldn't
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
    let reconnection = status.reconnection_line(std::time::Instant::now());
    let waiting = matches!(status.shown_phase(), ui::connection_status::Phase::Reconnecting { next_attempt: Some(_), .. });
    let bridge_for_reconnect = net_bridge.clone();
    let error = status.error().map(str::to_string);
    Some(
        h_flex()
            .id("connection-status")
            .debug_selector(|| "connection-status".to_string())
            .gap_1p5()
            .items_center()
            .min_w_0()
            .flex_1()
            .text_sm()
            .child(crate::ui::toolbar_divider(cx))
            .when(error.is_some() || reconnection.is_some(), |this| this.child(Icon::new(IconName::TriangleAlert).text_color(cx.theme().danger)))
            .child(div().whitespace_nowrap().text_color(cx.theme().foreground).child(line))
            .when_some(error, |this, error| {
                this.child(
                    div()
                        .min_w_0()
                        .overflow_hidden()
                        .whitespace_nowrap()
                        .text_ellipsis()
                        .text_color(cx.theme().muted_foreground)
                        .child(error),
                )
            })
            .when_some(reconnection.clone(), |this, text| {
                this.child(div().whitespace_nowrap().text_color(cx.theme().muted_foreground).child(text))
            })
            .when(waiting, |this| {
                this.child(
                    Button::new("reconnect-now")
                        .small()
                        .label("Reconnect now")
                        .on_click(move |_, _, _| bridge_for_reconnect.reconnect_now()),
                )
            })
            .when(connecting || reconnection.is_some(), |this| {
                this.child(Button::new("cancel-connect").small().label("Cancel").on_click(move |_, _, cx| {
                    // A reconnection ends with the event that `disconnect` causes; without it, that event would sound
                    // like a second disconnection.
                    if connecting {
                        ui::connecting::cancel(&net_bridge, cx);
                    } else {
                        net_bridge.disconnect();
                    }
                }))
            })
            .into_any_element(),
    )
}

fn voice_limited_text(limit: u32, bitrate: u32) -> String {
    format!(
        "This server allows {} for each user. Your voice is sent at a lower quality, {}.",
        ui::bandwidth_text(limit),
        ui::bandwidth_text(bitrate)
    )
}

/// Tells the user about `notice` in the ways they chose.
fn tell(notice: Notice, roster: &Entity<RosterView>, chat: &Entity<ChatView>, sound_engine: &Option<SoundEngine>, cx: &mut App) {
    let notices = &cx.global::<state::SettingsStore>().settings().notices;
    let ways = notices.ways_for(&notice, roster.read(cx).roster().users.len());
    let volume = notices.volume;
    if let Some(line) = notice.line.filter(|_| ways.chat) {
        chat.update(cx, |view, cx| {
            view.push_system_message(line);
            cx.notify();
        });
    }
    if let (Some(sound), Some(engine), true) = (notice.sound, sound_engine, ways.sound) {
        engine.play(sound, volume);
    }
    let ignored = || notice.from.is_some_and(|from| roster.read(cx).ignores_messages_from(cx, from));
    if let Some(text) = notice.desktop.filter(|_| ways.desktop && !ignored()) {
        let kind = if notice.friend { NoticeKind::FriendConnected } else { notice.kind };
        notify::tell(notify::Note { kind, text, from: notice.from }, cx);
    }
}

/// How a notification of the desktop tells about a message `from` somebody, in the channel `place` unless it is private.
/// `text` is `None` if it is not to be shown.
fn message_notification(from: &str, place: Option<&str>, text: Option<String>) -> DesktopText {
    let title = match place {
        Some(place) => format!("{from} in {place}"),
        None => from.to_string(),
    };
    let body = text.filter(|text| !text.trim().is_empty());
    let nothing_shown = if place.is_some() { "Wrote in the channel" } else { "Wrote to you" };
    DesktopText { title, body: body.unwrap_or_else(|| nothing_shown.to_string()) }
}

fn main() {
    // STEP 5.4: was completely silent before this — no subscriber meant `tracing` calls anywhere in
    // the app or its dependencies (gpui-component logs a few things internally, e.g. theme reload)
    // went nowhere, and the network bridge had no diagnostics of its own to enable in the first place.
    // `RUST_LOG` follows the usual `tracing_subscriber::EnvFilter` syntax, e.g. `RUST_LOG=rumble=debug`
    // for just this crate's own logging, or `RUST_LOG=debug` for everything including dependencies.
    // Default: warnings from everything plus rumble's own info lines (device recovery, the startup
    // version line below), so a log attached to a bug report says which build produced it.
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,rumble=info".into()))
        .init();
    // Upstream PR #7252: the client version at startup.
    tracing::info!("rumble {} starting on {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);

    gpui_platform::application().with_assets(Assets).run(|cx: &mut App| {
        cx.set_app_identity(&app_identity::identifier(), "rumble");
        gpui_component::init(cx);
        ui::init(cx);
        ui::image_viewer::init(cx);
        cx.set_global(state::LinkWarningPreference::default());
        // STEP 7: first persisted setting `rumble` has — loaded once here, before anything that reads
        // it (the menu build below, and the Talking UI's initial visibility).
        state::SettingsStore::open().install(cx);
        // STEP 7.1: silently provisions a default identity on a genuinely first run — see the
        // function's own doc for why this mirrors the original client's behavior instead of leaving
        // `rumble` anonymous forever.
        ensure_default_identity(cx);

        // Makes gpui-component's 22 non-default built-in themes (vendored from its `themes/` folder,
        // not shipped in the crates.io package — see STEP 5.1 notes) available in `ThemeRegistry` for
        // STEP 9's theme picker (`ui::settings`'s new "Appearance" page). STEP 9 fix: loaded from
        // compile-time-embedded strings (`ui::assets::BUILTIN_THEME_JSONS`), not `ThemeRegistry::
        // watch_dir` (a runtime filesystem path resolved from `env!("CARGO_MANIFEST_DIR")`, wrong the
        // moment the binary runs somewhere other than where it was built — see that const's own doc for
        // the real, live-caught bug this replaces: only the 2 built-in defaults ever showed up).
        for theme_json in ui::assets::BUILTIN_THEME_JSONS {
            if let Err(e) = ThemeRegistry::global_mut(cx).load_themes_from_str(theme_json) {
                tracing::warn!("failed to parse a built-in theme: {e}");
            }
        }
        // STEP 9 follow-up: snapshots which names count as "bundled" (for the Appearance page's
        // "Bundled themes"/"User themes" sections) before loading anything from the user's own themes
        // folder — order matters here, see `snapshot_bundled_theme_names`'s own doc.
        ui::settings::snapshot_bundled_theme_names(cx);
        ui::settings::load_user_themes(cx);
        // STEP 9: applies whatever the user last picked (or keeps following the OS light/dark
        // appearance, unchanged from STEP 5.1, if nothing was ever picked) now that every built-in and
        // user theme is loaded to pick from.
        let theme_name = cx.global::<state::SettingsStore>().settings().theme_name.clone();
        ui::settings::apply_theme_preference(theme_name.as_deref(), None, cx);

        // STEP 7.1: `AudioController` (superseding STEP 6b's plain `open_voice_io`/`VoiceIo` tuple) opens
        // whichever backend/devices `ui::settings`'s "Audio Devices" page last persisted (`None` = the
        // default/only host and system-default devices, same as before STEP 7.1/7.4 ever existed) — same
        // "best-effort, never blocks app start" precedent as `SoundEngine` below. `Rc<RefCell<_>>`-shared
        // (not `Arc`: this stays on the gpui main thread only, see `audio::AudioController`'s own doc for
        // the one `Arc` this path does need) between the event loop below (keeps the streams alive) and
        // the settings window (device/backend hot-swap).
        let settings_snapshot = cx.global::<state::SettingsStore>().settings().clone();
        let audio_controller = match audio::AudioController::open(
            settings_snapshot.audio_backend.clone(),
            settings_snapshot.input_device.clone(),
            settings_snapshot.output_device.clone(),
            settings_snapshot.capture_channels,
        ) {
            Ok(controller) => Some(Rc::new(RefCell::new(controller))),
            Err(e) => {
                tracing::warn!("no voice I/O device available: {e}");
                None
            }
        };
        let voice_endpoints = audio_controller.as_ref().map(|c| c.borrow().endpoints());
        // STEP 7.2 (VU-meter): the same `AudioController` clone pattern as `voice_endpoints` above --
        // `None` only when no audio device was available at startup (see `audio::meter`'s doc for why
        // that's a harmless degrade, not an `Option` that needs threading everywhere downstream).
        let level_stats = audio_controller.as_ref().map(|c| c.borrow().level_stats());

        let (net_bridge, net_events) = NetworkBridge::spawn(voice_endpoints, settings_snapshot.voice_options, level_stats);
        net_bridge.seed_self_audio(net::SelfAudioState { mute: settings_snapshot.self_mute, deaf: settings_snapshot.self_deaf });
        net_bridge.seed_force_tcp(settings_snapshot.force_tcp);
        net_bridge.seed_auto_reconnect(settings_snapshot.auto_reconnect);
        net_bridge.output_volume().set(settings_snapshot.output_volume);
        let net_bridge = Rc::new(net_bridge);
        // Best-effort: a missing/unavailable audio output device must not prevent the app from
        // starting, only silence notification sounds. `Rc`-wrapped so both this event loop and
        // `RosterView`'s mute/deafen toolbar (which plays its `SelfMute`/`SelfDeaf`-family sounds
        // optimistically from the click itself, not from the server echo — see that module's doc) share
        // the one output stream.
        let sound_engine = Rc::new(SoundEngine::new(net_bridge.output_volume().clone()).ok());

        let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), sound_engine.clone(), settings_snapshot.self_mute, settings_snapshot.self_deaf, cx));

        // STEP 7: builds the "Settings" menu (Settings.../Talking UI toggle — see
        // `ui::app_menu`'s doc) and, as a side effect of its own init, opens the Talking UI window
        // right away if the persisted setting says it should already be visible.
        let app_menu_bar = ui::app_menu::init(roster.clone(), net_bridge.clone(), audio_controller.clone(), cx);

        // STEP 9: restores the size/position captured at the last close (`on_window_should_close`
        // below), falling back to the original centered-on-screen default before the first close ever
        // happens.
        let bounds = cx
            .global::<state::SettingsStore>()
            .settings()
            .window_geometry
            .map(state::WindowGeometry::to_bounds)
            .unwrap_or_else(|| Bounds::centered(None, size(px(1024.0), px(768.0)), cx));
        // `gpui-component` widgets (STEP 5's `Input`, at least) reach for the window's root view as a
        // `gpui_component::Root` internally (its own notification/dialog/sheet overlay machinery lives
        // there) and panic if it isn't one — so `RumbleWindow` itself can't be the window's root entity,
        // it has to be `Root`'s wrapped `view`. `rumble_window_holder` recovers the actual
        // `Entity<RumbleWindow>` out of the `open_window` callback (which has run by the time its
        // task completes, so the `.expect` below never actually sees `None`) for the event loop below to update.
        let rumble_window_holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        // STEP 5.9: captured (was discarded via a bare `.unwrap()`) — `Entity::update` on a strong
        // handle is now unconditionally infallible at `git` HEAD, so the event loop below can no
        // longer detect "the window was closed" through `root.update(...)` failing. `WindowHandle::
        // update` is the one API that stays fallible specifically for that case (`Result`, "fails if
        // the window has been closed"), so it's threaded into the loop purely for that check.
        let main_window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitleBar::title_bar_options()),
                // Client-side decorations: without this, `Root`'s `window_border()` wrapper (which always
                // renders — see `gpui_component::root::Root::render`) skips its resize-edge hitboxes and
                // shadow/border, and the platform draws no window chrome at all on setups without
                // server-side decoration support (observed on this project's dev environment) — no
                // titlebar, no resize. `TitleBar` (added to `RumbleWindow::render` above) supplies the
                // minimize/maximize/close buttons and drag-to-move that used to come from the OS.
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            {
                let roster = roster.clone();
                let net_bridge = net_bridge.clone();
                let sound_engine = sound_engine.clone();
                let app_menu_bar = app_menu_bar.clone();
                let holder = rumble_window_holder.clone();
                move |window, cx| {
                    let rumble_window = cx.new(|cx| {
                        RumbleWindow::new(window, cx, roster.clone(), net_bridge.clone(), sound_engine.clone(), app_menu_bar.clone())
                    });
                    *holder.borrow_mut() = Some(rumble_window.clone());
                    cx.new(|cx| Root::new(rumble_window, window, cx))
                }
            },
        );

        // `gpui-pre` 0.3.16 opens the window from a task, so everything that needs it waits here.
        cx.spawn(async move |cx| {
            let window_handle = match main_window.await {
                Ok(handle) => handle,
                Err(e) => {
                    tracing::error!("failed to open the main window: {e}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            let root = rumble_window_holder.borrow_mut().take().expect("the window's builder has run");
            let chat = cx.update(|cx| {
                let chat = root.read(cx).chat.clone();
                if let Some(problem) = cx.global::<state::SettingsStore>().load_problem().map(ToString::to_string) {
                    chat.update(cx, |view, cx| {
                        view.push_system_message(problem);
                        cx.notify();
                    });
                }

                // Upstream Mumble PR #7134 port: a lost audio device (USB unplug, default device change, a
                // stream the backend invalidated) used to leave voice dead until a restart. Polls the audio
                // controller for lost streams, which reopens them itself, and shows what happened in the chat
                // log. See `audio::recovery`'s module doc for why this polls instead of listening for events.
                if let Some(controller) = audio_controller.clone() {
                    let chat = chat.clone();
                    cx.spawn(async move |cx| loop {
                        cx.background_executor().timer(audio::recovery::RECOVERY_POLL_INTERVAL).await;
                        let events = controller.borrow_mut().poll_recovery(std::time::Instant::now());
                        for event in events {
                            chat.update(cx, |view, cx| {
                                view.push_system_message(event.to_string());
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }

                notify::init(
                    {
                        let roster = roster.clone();
                        move |from, cx| {
                            // The window may be gone by now.
                            let _ = window_handle.update(cx, |_, window, cx| {
                                window.activate_window();
                                roster.update(cx, |view, cx| {
                                    if let Some(session) = from.filter(|session| view.roster().users.contains_key(session)) {
                                        view.reveal(state::RowKind::User(session), window, cx);
                                    }
                                });
                            });
                        }
                    },
                    cx,
                );

                // STEP 9: captures the window's current size/position on every close attempt (regardless of
                // how it's answered below — a canceled close still means the user was looking at *this* size a
                // moment ago) and, while connected, asks for confirmation before actually disconnecting and
                // quitting — simplified from the original's 5-way "Quit behavior" (see `Settings::
                // confirm_quit_while_connected`'s own doc for why). `gpui` 0.2.2's `on_should_close` is
                // synchronous (`Fn(&mut Window, &mut App) -> bool`, no room for an async dialog round-trip
                // inside it) — the actual pattern is cancel-then-reopen-via-dialog: return `false` here to stop
                // this close attempt, open a confirmation `AlertDialog` as a side effect, and let its own
                // `on_ok` call `Window::remove_window()` directly (a real, unconditional close, not another
                // `on_should_close` round-trip) once the user confirms.
                {
                    let root = root.clone();
                    let net_bridge = net_bridge.clone();
                    let _ = window_handle.update(cx, |_, window, cx| {
                        window.on_window_should_close(cx, move |window, cx| close_requested(&root, &net_bridge, window, cx));
                    });
                }

                // STEP 7 fix: without this, closing the main window never actually quit the app as long as any
                // *other* window (Talking UI, `ui::image_viewer`) was still open — `gpui`'s default `QuitMode`
                // (`LastWindowClosed` on Linux/Windows) only quits once *every* window is gone, and
                // `ui::image_viewer`'s window is never parented to this one either (`WindowKind::Normal`, no
                // `WM_TRANSIENT_FOR`/`xdg_toplevel::set_parent`). Reported live by the user for the Talking UI
                // specifically, but `ui::image_viewer` had the exact same latent gap — just less likely to be
                // noticed, since an image viewer is usually closed long before the main window is. Fixed once,
                // for every current and future secondary window, instead of teaching each one to close itself in
                // lockstep with the main window.
                let main_window_id: gpui::WindowId = gpui::AnyWindowHandle::from(window_handle).window_id();
                cx.on_window_closed(move |cx, closed_window_id| {
                    if closed_window_id == main_window_id {
                        cx.quit();
                    }
                })
                .detach();

                // STEP 7: applies the persisted Talking UI visibility now, not from `ui::app_menu::init` above
                // (which ran before this window existed) — see `ui::app_menu::restore_startup_visibility`'s own
                // doc for why the ordering is load-bearing (`WindowKind::Floating` needs a focused window to
                // parent to).
                ui::app_menu::restore_startup_visibility(roster.clone(), app_menu_bar.clone(), cx);

                // STEP 7.2: forced first-run audio setup wizard, mirroring the original client's own
                // unconditional `if (!Global::get().s.audioWizardShown) { wizard->exec(); ... }` in `main.cpp`
                // (see `ui::audio_wizard`'s own doc for the exact source quote). Gated on a genuine first run
                // (`SettingsStore::had_existing_config`, not just `audio_wizard_shown` itself — see that
                // method's doc for why a pre-STEP-7.2 settings file that merely predates the field must not
                // retrigger this) — opened right after the main window, same ordering as the original's own
                // `mw->showRaiseWindow()` before `wizard->exec()`.
                let settings_store = cx.global::<state::SettingsStore>();
                if !settings_store.had_existing_config() && !settings_store.settings().audio_wizard_shown {
                    ui::audio_wizard::open(net_bridge.clone(), audio_controller.clone(), cx);
                }

                // STEP 8 fix: opens the Server List automatically right after the main window (and after the
                // first-run audio wizard, same ordering), mirroring the original client's own unconditional
                // `mw->on_qaServerConnect_triggered(true)` call in `main.cpp` right after `mw->showRaiseWindow()`
                // — connecting to a saved server never costs an extra "Server > Connect..." click. Unlike the
                // original, this always opens (no "start hidden in tray"/"autoconnect on startup" concept exists
                // in `rumble` yet to gate it on).
                ui::server_list::open(net_bridge.clone(), cx);

                cx.activate(true);
                chat
            });

            // Reads the network bridge's event channel for the app's lifetime, folding each event into the
            // window's connection state and the roster, and playing whatever notification sound(s) each
            // event produces. `net_bridge` is moved in here mainly to keep its thread alive as long as this
            // task runs — every UI-triggered outgoing command still goes through the `Rc` clone `roster`
            // holds; the one exception is re-sending the persisted mute/deafen state on `ServerConnected`
            // (bugfix — see that arm below), which has no UI click to hang off, so it's sent from here.
            //
            // `initial_sync_done` tracks the boundary `NetEvent::InitialSyncComplete` marks (see that
            // variant's doc): before it, `ChannelState`/`UserState` fold silently (the initial handshake
            // burst); after it, `UserState`/`UserRemove` fold through the sound-aware `Roster` methods.
            // `ChannelState`/`ChannelRemove` never produce a sound either way (see `state::roster`'s module
            // doc), so they always use the plain fold.
            // Bugfix: no longer just kept alive for the thread's lifetime — also used directly to
            // re-send the persisted mute/deafen state on every `NetEvent::ServerConnected` (see that
            // arm below). Every other outgoing command still goes through the `Rc` clone `roster`
            // holds, per this function's own doc above.
            let net_bridge = net_bridge;
            // Keeps the output/input `cpal::Stream`s alive for as long as this task runs (the app's
            // whole lifetime) — dropping them would stop playback/capture outright. Never read from
            // directly here: the network thread is the one pushing/popping through the `Arc<Mutex<_>>`
            // rings already moved into `NetworkBridge::spawn` above, and `ui::settings`'s own clone is
            // what calls `set_input_device`/`set_output_device` on a settings change (STEP 7.1).
            let _audio_controller = audio_controller;
            let mut initial_sync_done = false;
            let mut my_session: Option<u32> = None;
            let mut whispers = state::Whispers::default();

            while let Ok(event) = net_events.recv().await {
                let mut notices: Vec<Notice> = Vec::new();
                // The status before this event: whether it is about a connection being made again.
                let reconnecting = cx.update(|cx| ui::connection_status::current(cx).is_reconnecting());

                match &event {
                    NetEvent::ServerConnected { session } => {
                        let mut connected = Notice::new(NoticeKind::Connection, SoundEvent::ServerConnected);
                        // The first time the user asked for it.
                        connected.desktop = reconnecting.then(|| DesktopText { title: "Connected again".into(), ..Default::default() });
                        notices.push(connected);
                        whispers.clear();
                        cx.update(notify::forget_senders);
                        initial_sync_done = false;
                        let session = *session;
                        my_session = Some(session);
                        let (self_mute, self_deaf) = roster.update(cx, |view, cx| {
                            if reconnecting {
                                view.reset_for_reconnection();
                            } else {
                                view.reset();
                            }
                            view.roster_mut().my_session = Some(session);
                            cx.notify();
                            (view.self_mute(), view.self_deaf())
                        });
                        // Bugfix: the server has no memory of a previous session's mute/deafen state —
                        // re-send whatever the toolbar (itself seeded from `state::Settings` at
                        // startup) currently shows, mirroring the original client's own behavior of
                        // re-applying its saved mute/deafen state to every new connection.
                        if self_mute {
                            net_bridge.set_self_mute(true);
                        }
                        if self_deaf {
                            net_bridge.set_self_deaf(true);
                        }
                        // STEP 8: mirrors the original client's own `ConnectDialog::accept()`, which
                        // closes the dialog the moment a connection succeeds. Not when a lost connection comes
                        // back: the user may be looking for another server in it.
                        if !reconnecting {
                            cx.update(ui::server_list::close_if_open);
                        }
                        cx.update(ui::connecting::remember_accepted);
                    }
                    NetEvent::ServerDisconnected { cause, retry_in } => {
                        initial_sync_done = false;
                        my_session = None;
                        // Without this, a failed connection attempt (wrong password, rejected username,
                        // TLS/handshake failure, …) was completely invisible: `reason` used to be
                        // discarded here (`{ .. }`), so the only feedback was a disconnect sound —
                        // indistinguishable from any other reason to end the connection.
                        // A failed attempt that will be repeated says nothing new; the roster already told a kick or ban.
                        let already_told = (reconnecting && retry_in.is_some()) || matches!(cause, net::DisconnectCause::Removed { .. });
                        let reason = cause.text().filter(|_| !already_told);
                        let title = if matches!(cause, net::DisconnectCause::Lost(_)) { "Connection lost" } else { "Not connected" };
                        notices.push(Notice {
                            // Once for a lost connection, not again for each attempt to get it back.
                            sound: (!reconnecting).then_some(SoundEvent::ServerDisconnected),
                            desktop: reason.clone().map(|body| DesktopText { title: title.into(), body }),
                            line: reason,
                            ..Notice::new(NoticeKind::Connection, SoundEvent::ServerDisconnected)
                        });
                        roster.update(cx, |view, cx| {
                            if retry_in.is_some() {
                                view.reset_for_reconnection();
                            } else {
                                view.reset();
                            }
                            cx.notify();
                        });
                    }
                    NetEvent::ChannelState(channel_state) => {
                        let channel_state = channel_state.clone();
                        roster.update(cx, |view, cx| view.apply_channel_state(channel_state, cx));
                    }
                    NetEvent::ChannelRemove(channel_remove) => {
                        let channel_id = channel_remove.channel_id;
                        let removed = roster.update(cx, |view, cx| {
                            let removed = view.roster_mut().apply_channel_remove(channel_id);
                            if let Some(subtree) = &removed {
                                view.forget_channels(subtree);
                            }
                            cx.notify();
                            removed.is_some()
                        });
                        if !removed {
                            // Mirrors the original's `MainWindow::msgChannelRemove`: a well-behaved server
                            // never sends `ChannelRemove` for a channel with a user still somewhere in its
                            // subtree — the original logs a critical error and disconnects rather than
                            // guessing at a recovery, so this does the same instead of leaving the roster
                            // silently inconsistent.
                            tracing::error!(channel_id, "server sent ChannelRemove for an occupied channel (protocol violation)");
                            chat.update(cx, |view, cx| {
                                view.push_system_message("Protocol violation: server sent remove for an occupied channel. Disconnecting.");
                                cx.notify();
                            });
                            net_bridge.disconnect();
                        }
                    }
                    NetEvent::UserState(user_state) => {
                        let user_state = user_state.clone();
                        let synced = initial_sync_done;
                        if user_state.session == my_session {
                            if let Some(name) = user_state.name.clone() {
                                chat.update(cx, |view, _cx| view.set_my_name(name));
                            }
                        }
                        // STEP 5.9: `Entity::update` on a strong handle is unconditionally infallible at
                        // `git` HEAD (was `C::Result<R>`, an associated type letting `AsyncApp` make it
                        // fallible) — the `if let Ok(...)` wrapping below is gone throughout this loop.
                        let was_registered = roster.read_with(cx, |view, _| view.roster().i_am_registered());
                        let (events, friend) = roster.update(cx, |view, cx| {
                            let events = if synced {
                                view.roster_mut().apply_user_state_with_events(&user_state)
                            } else {
                                view.roster_mut().apply_user_state(&user_state);
                                Vec::new()
                            };
                            cx.notify();
                            let friend = user_state.session.is_some_and(|session| view.local_prefs(cx, session).is_friend());
                            (events, friend)
                        });
                        if let Some(user) = user_state.session {
                            let parties = Parties { me: my_session, actor: user_state.actor, user, friend };
                            notices.extend(events.into_iter().map(|event| state::roster_notice(event, parties)));
                        }
                        if synced && user_state.session == my_session {
                            // The answer to "Register…": nothing else on screen would show it.
                            if !was_registered && roster.read_with(cx, |view, _| view.roster().i_am_registered()) {
                                chat.update(cx, |view, cx| {
                                    view.push_system_message("You are now registered on this server.");
                                    cx.notify();
                                });
                                // The server keeps only what a registered user sends: an avatar and a comment set before
                                // would be gone at the next connection.
                                let (avatar, comment) = roster.read_with(cx, |view, _| {
                                    let me = view.roster();
                                    (me.my_avatar().map(|avatar| avatar.image().clone()), me.my_comment().cloned())
                                });
                                if let Some(image) = avatar {
                                    net_bridge.set_my_avatar(image.bytes().to_vec());
                                }
                                if let Some(comment) = comment {
                                    net_bridge.set_my_comment(comment.to_string());
                                }
                            }
                            // Perhaps a move: the new channel has permissions of its own.
                            roster.update(cx, |view, _cx| view.request_own_channel_permissions());
                        }
                        // STEP 8.1: a `UserState` carrying a certificate `hash` is the earliest (and
                        // only) point this session learns which persisted Local Mute/Volume prefs
                        // apply to it — `drive_connection`'s own per-session state resets on every
                        // reconnect (see `RosterView::reapply_local_prefs`'s doc), so this re-sends
                        // whatever was saved for that certificate every time its `hash` arrives.
                        if user_state.hash.is_some() {
                            let session = user_state.session;
                            roster.update(cx, |view, cx| {
                                if let Some(session) = session {
                                    view.reapply_local_prefs(cx, session);
                                }
                            });
                        }
                    }
                    NetEvent::UserRemove(user_remove) => {
                        let user_remove = user_remove.clone();
                        let synced = initial_sync_done;
                        // Afterwards nothing is known of the user.
                        let ignored = roster.read_with(cx, |view, cx| view.ignores_messages_from(cx, user_remove.session));
                        let events = roster.update(cx, |view, cx| {
                            let events = if synced {
                                view.roster_mut().apply_user_remove_with_events(&user_remove)
                            } else {
                                view.roster_mut().apply_user_remove(user_remove.session);
                                Vec::new()
                            };
                            view.forget_session(user_remove.session);
                            cx.notify();
                            events
                        });
                        let parties = Parties { me: my_session, actor: user_remove.actor, user: user_remove.session, friend: false };
                        notices.extend(events.into_iter().map(|event| {
                            let notice = state::roster_notice(event, parties);
                            Notice { desktop: notice.desktop.filter(|_| !ignored), ..notice }
                        }));
                    }
                    NetEvent::InitialSyncComplete => {
                        initial_sync_done = true;
                        roster.update(cx, |view, _cx| view.request_own_channel_permissions());
                    }
                    NetEvent::ServerConfig(config) => {
                        let config = config.clone();
                        roster.update(cx, |view, _cx| view.roster_mut().limits.apply(&config));
                    }
                    NetEvent::VoiceUnavailable { reason } => {
                        let reason = reason.clone();
                        chat.update(cx, |view, cx| {
                            view.push_system_message(format!("Voice unavailable: {reason}"));
                            cx.notify();
                        });
                    }
                    // WP-R02 part 2: how voice is sent. The per-server memory follows the automatic
                    // transitions (marked on a fallback where UDP never worked, cleared on a return), the
                    // own roster row shows the state, and an automatic fallback or return gets a chat line
                    // with upstream's wording (R-D6).
                    NetEvent::VoiceTransportChanged { server, state, transition } => {
                        let (state, transition) = (*state, *transition);
                        if let Some(update) = transition.and_then(net::TransportTransition::memory_update) {
                            let server = server.clone();
                            cx.update(|cx| cx.global_mut::<state::SettingsStore>().apply_udp_memory(&server, Some(update)));
                        }
                        roster.update(cx, |view, cx| {
                            view.roster_mut().voice_transport = Some(state);
                            cx.notify();
                        });
                        if let Some(line) = ui::transport_chat_line(state, transition) {
                            chat.update(cx, |view, cx| {
                                view.push_system_message(line.to_string());
                                cx.notify();
                            });
                        }
                    }
                    NetEvent::WelcomeText(welcome_text) => {
                        let welcome_text = welcome_text.clone();
                        chat.update(cx, |view, cx| {
                            view.push_sanitized_system_message(&welcome_text);
                            cx.notify();
                        });
                    }
                    NetEvent::VoiceLimited { limit, bitrate } => {
                        let text = voice_limited_text(*limit, *bitrate);
                        chat.update(cx, |view, cx| {
                            view.push_system_message(text);
                            cx.notify();
                        });
                    }
                    NetEvent::TalkingChanged { session, talking } => {
                        let (session, talking) = (*session, *talking);
                        if Some(session) != my_session && whispers.begins(session, talking, std::time::Instant::now()) {
                            let whisper = roster.read_with(cx, |view, cx| {
                                let name = view.roster().user_display_name(session)?;
                                let prefs = view.local_prefs(cx, session);
                                let only_friends = cx.global::<state::SettingsStore>().settings().voice_options.whispers_only_from_friends;
                                let heard = !prefs.local_mute && (prefs.is_friend() || !only_friends);
                                heard.then(|| format!("{name} whispers to you"))
                            });
                            notices.extend(whisper.map(|title| Notice {
                                line: Some(format!("{title}.")),
                                desktop: Some(DesktopText { title, body: String::new() }),
                                from: Some(session),
                                ..Notice::new(NoticeKind::Whisper, SoundEvent::PrivateTextMessage)
                            }));
                        }
                        roster.update(cx, |view, cx| {
                            view.roster_mut().apply_talking(session, talking);
                            cx.notify();
                        });
                    }
                    NetEvent::PermissionsGranted { channel_id, permissions } => {
                        let (channel_id, permissions) = (*channel_id, *permissions);
                        roster.update(cx, |view, cx| view.apply_permissions(channel_id, permissions, cx));
                    }
                    NetEvent::UserStats { session, stats } => {
                        let (session, stats) = (*session, (**stats).clone());
                        roster.update(cx, |_, cx| cx.emit(ui::StatsArrived { session, stats: stats.clone() }));
                        let details = root.read_with(cx, |window, _| window.details.clone());
                        details.update(cx, |panel, cx| panel.apply_stats(session, stats, cx));
                    }
                    NetEvent::BanList(bans) => roster.update(cx, |_, cx| cx.emit(ui::BansArrived(bans.clone()))),
                    NetEvent::AccessRules(answer) => roster.update(cx, |_, cx| cx.emit(ui::AccessRulesArrived(answer.clone()))),
                    NetEvent::RegisteredNames(names) => roster.update(cx, |_, cx| cx.emit(ui::RegisteredNamesArrived(names.clone()))),
                    NetEvent::RegisteredUsers(users) => roster.update(cx, |_, cx| cx.emit(ui::RegisteredUsersArrived(users.clone()))),
                    // Only the connection status shows it (below).
                    NetEvent::Reconnecting => {}
                    NetEvent::PermissionsDropped => {
                        roster.update(cx, |view, cx| view.drop_permissions(cx));
                    }
                    NetEvent::PermissionDenied(permission_denied) => {
                        let notice = roster.update(cx, |view, cx| {
                            let notice = state::format_permission_denied(permission_denied, view.roster());
                            cx.emit(ui::ChannelNews::Refused(notice.clone().into()));
                            notice
                        });
                        notices.push(Notice { line: Some(notice), ..Notice::new(NoticeKind::Refused, SoundEvent::PermissionDenied) });
                    }
                    NetEvent::CertificateUntrusted { presented_cert_der, presented_pin, previous_pin, reason, presented_is_valid, retry } => {
                        let prompt = ui::cert_trust::CertificatePrompt {
                            presented_cert_der: presented_cert_der.clone(),
                            presented_pin: presented_pin.clone(),
                            previous_pin: previous_pin.clone(),
                            reason: reason.clone(),
                            presented_is_valid: *presented_is_valid,
                            retry: retry.clone(),
                        };
                        let net_bridge = net_bridge.clone();
                        cx.update(|cx| ui::cert_trust::open(net_bridge, prompt, cx));
                    }
                    NetEvent::TextMessage(text_message) => {
                        let text_message = text_message.clone();
                        // STEP 5.6 round 2: diagnosing "images/emoji from the original client never
                        // show up" — there was previously no visibility at all into whether a
                        // TextMessage arrives in the first place, or what its raw HTML actually looks
                        // like (only ever confirmed that a *given* string decodes correctly in
                        // isolation, never what a real client's own outgoing image message contains).
                        // Truncated, not the full body — an image can legitimately be large
                        // (base64 inflates ~33%) and this is a debug trace, not the message itself.
                        // The truncation happens inline as a field expression (not a `let` above this
                        // macro call) so it only runs when the `rumble=debug` target is actually
                        // enabled, instead of allocating on every incoming message unconditionally.
                        tracing::debug!(
                            actor = ?text_message.actor,
                            channel_id = ?text_message.channel_id,
                            tree_id = ?text_message.tree_id,
                            session = ?text_message.session,
                            len = text_message.message.len(),
                            preview = %text_message.message.chars().take(500).collect::<String>(),
                            "incoming text message"
                        );
                        let (sender_name, ignored) = match text_message.actor {
                            Some(actor) => roster.update(cx, |view, cx| {
                                (view.roster().user_display_name(actor).map(String::from), view.ignores_messages_from(cx, actor))
                            }),
                            None => (None, false),
                        };
                        // "Ignore messages": dropped without a trace or a sound, as upstream (`msgTextMessage`).
                        if !ignored {
                            let (sound, text) = chat.update(cx, |view, cx| {
                                let sound = view.push_incoming(&text_message, sender_name.clone());
                                cx.notify();
                                (sound, view.log().messages.last().map(|message| message.document.to_plain_text()))
                            });
                            let kind = if sound == SoundEvent::PrivateTextMessage { NoticeKind::PrivateMessage } else { NoticeKind::ChannelMessage };
                            let place = text_message.channel_id.first().or(text_message.tree_id.first());
                            let desktop = roster.read_with(cx, |view, cx| {
                                let text = text.filter(|_| cx.global::<state::SettingsStore>().settings().notices.show_message_text);
                                let place = place.and_then(|id| view.roster().channel_display_name(*id));
                                message_notification(sender_name.as_deref().unwrap_or("The server"), place, text)
                            });
                            notices.push(Notice { desktop: Some(desktop), from: text_message.actor, ..Notice::new(kind, sound) });
                        }
                    }
                }

                cx.update(|cx| {
                    for notice in notices {
                        tell(notice, &roster, &chat, &sound_engine, cx);
                    }
                });

                if window_handle.update(cx, |_, _, _| ()).is_err() {
                    break; // the window was closed
                }
                root.update(cx, |window_state, cx| {
                    window_state.connection.apply(&event);
                    cx.notify();
                });
                cx.update(|cx| ui::connection_status::apply_event(&event, cx));
                if let NetEvent::ServerDisconnected { cause: net::DisconnectCause::Refused { kind, retry, .. }, retry_in: None } = &event {
                    cx.update(|cx| ui::connecting::ask_again(*kind, retry, net_bridge.clone(), window_handle.into(), cx));
                }
            }
        })
        .detach();
    });
}

/// Handles a request to close the main window, from the system's close button (`on_window_should_close`) or
/// from the title bar's own (`TitleBar::on_close_window`): saves the window geometry and, while connected and
/// `Settings::confirm_quit_while_connected` is on, opens the "Disconnect and quit?" prompt and refuses this
/// close. Returns whether the window may close now. `gpui`'s close hook is synchronous, so the prompt's OK
/// closes the window itself (`remove_window`, an unconditional close) after disconnecting.
fn close_requested(root: &Entity<RumbleWindow>, net_bridge: &Rc<NetworkBridge>, window: &mut Window, cx: &mut App) -> bool {
    let bounds = window.window_bounds().get_bounds();
    cx.global_mut::<state::SettingsStore>().set_window_geometry(state::WindowGeometry::from_bounds(bounds));

    let connected = root.read(cx).connection == ConnectionState::Connected;
    let confirm_first = cx.global::<state::SettingsStore>().settings().confirm_quit_while_connected;
    if !connected || !confirm_first {
        return true;
    }

    let net_bridge = net_bridge.clone();
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let net_bridge = net_bridge.clone();
        alert
            .confirm()
            .title("Disconnect and quit?")
            .description("You're still connected to a server. Quitting will disconnect you.")
            .on_ok(move |_, window, _cx| {
                net_bridge.disconnect();
                window.remove_window();
                true
            })
    });
    false
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::UserState;

    use super::*;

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

    #[test]
    fn a_notification_says_who_wrote_and_what_only_if_wanted() {
        let shown = |place, text: Option<&str>| message_notification("Anna", place, text.map(str::to_string));
        assert_eq!(shown(None, Some("Hi")), DesktopText { title: "Anna".into(), body: "Hi".into() });
        assert_eq!(shown(Some("Lobby"), Some("Hi")), DesktopText { title: "Anna in Lobby".into(), body: "Hi".into() });
        assert_eq!(shown(None, None).body, "Wrote to you");
        assert_eq!(shown(Some("Lobby"), Some(" ")).body, "Wrote in the channel");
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

    /// Regression test for a real bug caught live (not by any automated check): the 22 built-in themes
    /// used to load from a runtime filesystem path (`env!("CARGO_MANIFEST_DIR")`, correct only inside
    /// the devcontainer that built the binary) — a binary built there and run on the real host silently
    /// fell back to the 2 built-in defaults, no error surfaced anywhere. Now embedded at compile time
    /// (`ui::assets::BUILTIN_THEME_JSONS`) and loaded via `ThemeRegistry::load_themes_from_str`, which
    /// this test exercises exactly like `main()` does — every string must actually parse.
    #[gpui::test]
    async fn every_builtin_theme_json_loads_successfully(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for theme_json in ui::assets::BUILTIN_THEME_JSONS {
                if let Err(e) = ThemeRegistry::global_mut(cx).load_themes_from_str(theme_json) {
                    panic!("a built-in theme failed to parse: {e}");
                }
            }
            // 2 built-in defaults plus at least one theme per embedded file (several ship a light+dark
            // pair) — not an exact count (some files may share a name and dedupe), just proof the loop
            // above actually added real themes, not just re-validated the 2 defaults already there.
            assert!(
                ThemeRegistry::global(cx).sorted_themes().len() > 22,
                "expected more than the 2 built-in defaults after loading every BUILTIN_THEME_JSONS entry"
            );
        });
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

    /// Closing the main window while connected asks first, whichever close button is used: the title bar's
    /// own (client-side decorations) and the system's both go through `close_requested`. Not connected, or
    /// with the setting off, the window closes at once.
    #[gpui::test]
    async fn closing_while_connected_asks_first(cx: &mut gpui::TestAppContext) {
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

        let may_close = cx.update(|window, cx| close_requested(&rumble_window, &net_bridge, window, cx));
        assert!(may_close, "not connected: the window closes at once");

        rumble_window.update(cx, |this, _cx| this.connection = ConnectionState::Connected);
        let may_close = cx.update(|window, cx| close_requested(&rumble_window, &net_bridge, window, cx));
        assert!(!may_close, "connected: the close is held for the \"Disconnect and quit?\" prompt");

        cx.update(|_window, cx| cx.global_mut::<state::SettingsStore>().set_confirm_quit_while_connected(false));
        let may_close = cx.update(|window, cx| close_requested(&rumble_window, &net_bridge, window, cx));
        assert!(may_close, "connected with the prompt turned off: the window closes at once");
    }

    #[gpui::test]
    async fn a_whisper_key_reaches_the_selection_and_ends_wherever_the_focus_goes(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let settings_dir = TestSettingsDir::new();
        cx.update(|cx| {
            let mut store = state::SettingsStore::at(settings_dir.path.join("settings.toml"));
            let action = TargetAction::Speak(SpeechTarget::Selected);
            store.save_target_key(None, state::TargetKey { combo: state::KeyCombo::bare("f7"), action });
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
    }

    /// A unique temp directory, removed on drop — same rationale/shape as `state::settings`'s own
    /// private `TestDir` and `identity::test_support::TestDir`, duplicated here since neither is
    /// visible from `main.rs`'s test module.
    struct TestSettingsDir {
        path: PathBuf,
    }

    impl TestSettingsDir {
        fn new() -> Self {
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
