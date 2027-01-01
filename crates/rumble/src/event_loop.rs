//! Applies what the network thread reports to the interface: the views, the sounds, the notifications, the settings and the
//! dialogs.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, AsyncApp, Entity};
use mumble_client::mumble_proto::tcp::{PermissionDenied, TextMessage, UserRemove, UserState};

use crate::audio::AudioController;
use crate::audio::levels::HeardAs;
use crate::net::{DisconnectCause, NetEvent, NetworkBridge, TransportTransition, VoiceTransportState};
use crate::sound::{SoundEngine, SoundEvent};
use crate::state::{DesktopText, Notice, NoticeKind, Parties, Whispers};
use crate::ui::main_window::RumbleWindow;
use crate::ui::{ChatView, RosterView};
use crate::{notify, state, ui};

/// Reads the events of the network bridge as long as rumble runs, also without a window, and holds what they change.
pub(crate) struct EventLoop {
    /// Never read here: dropping it would end the capture and the playback.
    _audio_controller: Option<Rc<RefCell<AudioController>>>,
    /// Also keeps the network thread alive.
    net_bridge: Rc<NetworkBridge>,
    root: Entity<RumbleWindow>,
    roster: Entity<RosterView>,
    chat: Entity<ChatView>,
    sound_engine: Rc<Option<SoundEngine>>,
    /// Whether the roster of this connection has arrived. Until then `UserState`s are the initial burst and tell nothing;
    /// afterwards they are changes, with a notice each. Channels never have one.
    initial_sync_done: bool,
    my_session: Option<u32>,
    whispers: Whispers,
    net_events: async_channel::Receiver<NetEvent>,
}

impl EventLoop {
    /// The loop for `root`, the content of the main window.
    pub(crate) fn new(
        root: Entity<RumbleWindow>,
        audio_controller: Option<Rc<RefCell<AudioController>>>,
        net_events: async_channel::Receiver<NetEvent>,
        cx: &App,
    ) -> Self {
        let shown = root.read(cx);
        let (net_bridge, roster, chat, sound_engine) = (shown.net_bridge.clone(), shown.roster.clone(), shown.chat.clone(), shown.sound_engine.clone());
        Self {
            _audio_controller: audio_controller,
            net_bridge,
            root,
            roster,
            chat,
            sound_engine,
            initial_sync_done: false,
            my_session: None,
            whispers: Whispers::default(),
            net_events,
        }
    }

    pub(crate) async fn run(mut self, cx: &mut AsyncApp) {
        while let Ok(event) = self.net_events.recv().await {
            let notices = self.apply(&event, cx);
            cx.update(|cx| {
                for notice in notices {
                    tell(notice, &self.roster, &self.chat, &self.sound_engine, cx);
                }
            });
            self.show_connection(&event, cx);
        }
    }

    /// Applies `event` to the views, the settings and the dialogs. Returns what to tell the user about it.
    fn apply(&mut self, event: &NetEvent, cx: &mut AsyncApp) -> Vec<Notice> {
        let mut notices: Vec<Notice> = Vec::new();
        // The status before this event: whether it is about a connection being made again.
        let reconnecting = cx.update(|cx| ui::connection_status::current(cx).is_reconnecting());

        match event {
            NetEvent::ServerConnected { session } => notices.push(self.server_connected(*session, reconnecting, cx)),
            NetEvent::ServerDisconnected { cause, retry_in } => notices.push(self.server_disconnected(cause, retry_in.is_some(), reconnecting, cx)),
            // Only the connection status shows it.
            NetEvent::Reconnecting => {}
            NetEvent::InitialSyncComplete => {
                self.initial_sync_done = true;
                let recorders = self.roster.update(cx, |view, _cx| {
                    view.request_own_channel_permissions();
                    view.roster().recorders_found()
                });
                let nobody = Parties { me: self.my_session, ..Default::default() };
                notices.extend(recorders.into_iter().map(|event| state::roster_notice(event, nobody)));
            }
            NetEvent::ServerConfig(config) => self.roster.update(cx, |view, cx| {
                view.roster_mut().limits.apply(config);
                cx.notify();
            }),
            NetEvent::WelcomeText(welcome_text) => self.chat.update(cx, |view, cx| {
                view.push_sanitized_system_message(welcome_text);
                cx.notify();
            }),

            NetEvent::ChannelState(channel_state) => {
                let channel_state = channel_state.clone();
                self.roster.update(cx, |view, cx| view.apply_channel_state(channel_state, cx));
            }
            NetEvent::ChannelRemove(channel_remove) => self.channel_removed(channel_remove.channel_id, cx),
            NetEvent::UserState(user_state) => notices.extend(self.user_changed(user_state, cx)),
            NetEvent::UserRemove(user_remove) => notices.extend(self.user_removed(user_remove, cx)),
            NetEvent::TextMessage(text_message) => notices.extend(self.text_message(text_message, cx)),

            NetEvent::TalkingChanged { session, talking } => notices.extend(self.talking_changed(*session, *talking, cx)),
            NetEvent::SpeakingWhileMuted => notices.push(Notice::new(NoticeKind::SpeakingWhileMuted, SoundEvent::SpeakingWhileMuted)),
            NetEvent::VoiceTransportChanged { server, state, transition } => self.voice_transport_changed(server, *state, *transition, cx),
            NetEvent::Recording(news) => notices.push(self.recording(cx.update(|cx| ui::recording::apply(news, cx)), cx)),
            NetEvent::RecordingRefused(reason) => notices.push(self.recording(ui::recording::refused(reason), cx)),
            NetEvent::VoiceUnavailable { reason } => self.say(format!("Voice unavailable: {reason}"), cx),
            NetEvent::VoiceLimited { limit, bitrate } => self.say(voice_limited_text(*limit, *bitrate), cx),

            NetEvent::PermissionsGranted { channel_id, permissions } => {
                let (channel_id, permissions) = (*channel_id, *permissions);
                self.roster.update(cx, |view, cx| view.apply_permissions(channel_id, permissions, cx));
            }
            NetEvent::PermissionsDropped => self.roster.update(cx, |view, cx| view.drop_permissions(cx)),
            NetEvent::PermissionDenied(permission_denied) => notices.push(self.permission_denied(permission_denied, cx)),

            // Asked for by a dialog, which hears of the answer from the roster.
            NetEvent::UserStats { session, stats } => {
                let (session, stats) = (*session, (**stats).clone());
                self.roster.update(cx, |_, cx| cx.emit(ui::StatsArrived { session, stats: stats.clone() }));
                let details = self.root.read_with(cx, |window, _| window.details.clone());
                details.update(cx, |panel, cx| panel.apply_stats(session, stats, cx));
            }
            NetEvent::BanList(bans) => self.roster.update(cx, |_, cx| cx.emit(ui::BansArrived(bans.clone()))),
            NetEvent::AccessRules(answer) => self.roster.update(cx, |_, cx| cx.emit(ui::AccessRulesArrived(answer.clone()))),
            NetEvent::RegisteredNames(names) => self.roster.update(cx, |_, cx| cx.emit(ui::RegisteredNamesArrived(names.clone()))),
            NetEvent::RegisteredUsers(users) => self.roster.update(cx, |_, cx| cx.emit(ui::RegisteredUsersArrived(users.clone()))),
            NetEvent::CertificateUntrusted { presented_cert_der, presented_pin, previous_pin, reason, presented_is_valid, retry } => {
                let prompt = ui::cert_trust::CertificatePrompt {
                    presented_cert_der: presented_cert_der.clone(),
                    presented_pin: presented_pin.clone(),
                    previous_pin: previous_pin.clone(),
                    reason: reason.clone(),
                    presented_is_valid: *presented_is_valid,
                    retry: retry.clone(),
                };
                let net_bridge = self.net_bridge.clone();
                cx.update(|cx| ui::cert_trust::open(net_bridge, prompt, cx));
            }
        }
        notices
    }

    /// Shows how `event` changes the connection itself, and asks again for what a server refused.
    fn show_connection(&self, event: &NetEvent, cx: &mut AsyncApp) {
        self.root.update(cx, |window_state, cx| {
            window_state.connection.apply(event);
            cx.notify();
        });
        cx.update(|cx| ui::connection_status::apply_event(event, cx));
        if let NetEvent::ServerDisconnected { cause: DisconnectCause::Refused { kind, retry, .. }, retry_in: None } = event {
            cx.update(|cx| ui::connecting::ask_again(*kind, retry, self.net_bridge.clone(), cx));
        }
    }

    fn say(&self, line: String, cx: &mut AsyncApp) {
        cx.update(|cx| say(&self.chat, line, cx));
    }

    /// The line about one's own recording is always there: it says where the files are.
    fn recording(&self, told: ui::recording::Told, cx: &mut AsyncApp) -> Notice {
        self.chat.update(cx, |view, cx| {
            view.push_notice_about(told.line, told.place);
            cx.notify();
        });
        told.notice
    }

    fn server_connected(&mut self, session: u32, reconnecting: bool, cx: &mut AsyncApp) -> Notice {
        self.whispers.clear();
        cx.update(notify::forget_senders);
        self.initial_sync_done = false;
        self.my_session = Some(session);
        let (self_mute, self_deaf) = self.roster.update(cx, |view, cx| {
            if reconnecting {
                view.reset_for_reconnection();
            } else {
                view.reset();
            }
            view.roster_mut().my_session = Some(session);
            cx.notify();
            (view.self_mute(), view.self_deaf())
        });
        // The server has no memory of a previous session's mute/deafen state: re-send what the toolbar shows, as the
        // original client does on every new connection.
        if self_mute {
            self.net_bridge.set_self_mute(true);
        }
        if self_deaf {
            self.net_bridge.set_self_deaf(true);
        }
        // As the original client's `ConnectDialog::accept()`. Not when a lost connection comes back: the user may be
        // looking for another server in it.
        if !reconnecting {
            cx.update(ui::server_list::close_if_open);
        }
        cx.update(ui::connecting::remember_accepted);

        let mut connected = Notice::new(NoticeKind::Connection, SoundEvent::ServerConnected);
        // The first time the user asked for it.
        connected.desktop = reconnecting.then(|| DesktopText { title: "Connected again".into(), ..Default::default() });
        connected
    }

    /// `will_retry`: the network thread tries again on its own.
    fn server_disconnected(&mut self, cause: &DisconnectCause, will_retry: bool, reconnecting: bool, cx: &mut AsyncApp) -> Notice {
        self.initial_sync_done = false;
        self.my_session = None;
        self.roster.update(cx, |view, cx| {
            if will_retry {
                view.reset_for_reconnection();
            } else {
                view.reset();
            }
            cx.notify();
        });

        // A failed attempt that will be repeated says nothing new; the roster already told a kick or ban.
        let already_told = (reconnecting && will_retry) || matches!(cause, DisconnectCause::Removed { .. });
        let reason = cause.text().filter(|_| !already_told);
        let title = if matches!(cause, DisconnectCause::Lost(_)) { "Connection lost" } else { "Not connected" };
        Notice {
            // Once for a lost connection, not again for each attempt to get it back.
            sound: (!reconnecting).then_some(SoundEvent::ServerDisconnected),
            desktop: reason.clone().map(|body| DesktopText { title: title.into(), body }),
            line: reason,
            ..Notice::new(NoticeKind::Connection, SoundEvent::ServerDisconnected)
        }
    }

    fn channel_removed(&self, channel_id: u32, cx: &mut AsyncApp) {
        let removed = self.roster.update(cx, |view, cx| {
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
            self.say("Protocol violation: server sent remove for an occupied channel. Disconnecting.".to_string(), cx);
            self.net_bridge.disconnect();
        }
    }

    fn user_changed(&self, user_state: &UserState, cx: &mut AsyncApp) -> Vec<Notice> {
        let synced = self.initial_sync_done;
        if user_state.session == self.my_session {
            if let Some(name) = user_state.name.clone() {
                self.chat.update(cx, |view, _cx| view.set_my_name(name));
            }
        }
        let was_registered = self.i_am_registered(cx);
        let (events, friend) = self.roster.update(cx, |view, cx| {
            let events = if synced {
                view.roster_mut().apply_user_state_with_events(user_state)
            } else {
                view.roster_mut().apply_user_state(user_state);
                Vec::new()
            };
            cx.notify();
            let friend = user_state.session.is_some_and(|session| view.local_prefs(cx, session).is_friend());
            (events, friend)
        });
        if synced && user_state.session == self.my_session {
            if !was_registered && self.i_am_registered(cx) {
                self.registered(cx);
            }
            // Perhaps a move: the new channel has permissions of its own.
            self.roster.update(cx, |view, _cx| view.request_own_channel_permissions());
        }
        // The certificate `hash` says which saved Local Mute/Volume prefs apply to this session, and the network
        // thread forgets them with each connection (see `RosterView::reapply_local_prefs`).
        if let (Some(session), true) = (user_state.session, user_state.hash.is_some()) {
            self.roster.update(cx, |view, cx| view.reapply_local_prefs(cx, session));
        }

        let Some(user) = user_state.session else { return Vec::new() };
        let parties = Parties { me: self.my_session, actor: user_state.actor, user, friend };
        events.into_iter().map(|event| state::roster_notice(event, parties)).collect()
    }

    fn i_am_registered(&self, cx: &AsyncApp) -> bool {
        self.roster.read_with(cx, |view, _| view.roster().i_am_registered())
    }

    /// The answer to "Register…".
    fn registered(&self, cx: &mut AsyncApp) {
        // Nothing else on screen would show it.
        self.say("You are now registered on this server.".to_string(), cx);
        // The server keeps only what a registered user sends: an avatar and a comment set before
        // would be gone at the next connection.
        let (avatar, comment) = self.roster.read_with(cx, |view, _| {
            let me = view.roster();
            (me.my_avatar().map(|avatar| avatar.image().clone()), me.my_comment().cloned())
        });
        if let Some(image) = avatar {
            self.net_bridge.set_my_avatar(image.bytes().to_vec());
        }
        if let Some(comment) = comment {
            self.net_bridge.set_my_comment(comment.to_string());
        }
    }

    fn user_removed(&self, user_remove: &UserRemove, cx: &mut AsyncApp) -> Vec<Notice> {
        let synced = self.initial_sync_done;
        // Afterwards nothing is known of the user.
        let ignored = self.roster.read_with(cx, |view, cx| view.ignores_messages_from(cx, user_remove.session));
        let events = self.roster.update(cx, |view, cx| {
            let events = if synced {
                view.roster_mut().apply_user_remove_with_events(user_remove)
            } else {
                view.roster_mut().apply_user_remove(user_remove.session);
                Vec::new()
            };
            view.forget_session(user_remove.session);
            cx.notify();
            events
        });
        let parties = Parties { me: self.my_session, actor: user_remove.actor, user: user_remove.session, friend: false };
        let notices = events.into_iter().map(|event| {
            let notice = state::roster_notice(event, parties);
            Notice { desktop: notice.desktop.filter(|_| !ignored), ..notice }
        });
        notices.collect()
    }

    fn text_message(&self, text_message: &TextMessage, cx: &mut AsyncApp) -> Option<Notice> {
        // Truncated: an image can be large. As an expression of the field, which is evaluated only if this is logged.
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
            Some(actor) => self.roster.update(cx, |view, cx| {
                (view.roster().user_display_name(actor).map(String::from), view.ignores_messages_from(cx, actor))
            }),
            None => (None, false),
        };
        // "Ignore messages": dropped without a trace or a sound, as upstream (`msgTextMessage`).
        if ignored {
            return None;
        }
        let (sound, text) = self.chat.update(cx, |view, cx| {
            let sound = view.push_incoming(text_message, sender_name.clone());
            cx.notify();
            (sound, view.log().messages.back().map(|message| message.document.to_plain_text()))
        });
        let kind = if sound == SoundEvent::PrivateTextMessage { NoticeKind::PrivateMessage } else { NoticeKind::ChannelMessage };
        let place = text_message.channel_id.first().or(text_message.tree_id.first());
        let desktop = self.roster.read_with(cx, |view, cx| {
            let text = text.filter(|_| cx.global::<state::SettingsStore>().settings().notices.show_message_text);
            let place = place.and_then(|id| view.roster().channel_display_name(*id));
            message_notification(sender_name.as_deref().unwrap_or("The server"), place, text)
        });
        Some(Notice { desktop: Some(desktop), from: text_message.actor, ..Notice::new(kind, sound) })
    }

    /// Shows who speaks. Returns what to tell if somebody begins to whisper to the local user.
    fn talking_changed(&mut self, session: u32, talking: Option<HeardAs>, cx: &mut AsyncApp) -> Option<Notice> {
        let mut told = None;
        if Some(session) != self.my_session && self.whispers.begins(session, talking, std::time::Instant::now()) {
            let whisper = self.roster.read_with(cx, |view, cx| {
                let name = view.roster().user_display_name(session)?;
                let prefs = view.local_prefs(cx, session);
                let only_friends = cx.global::<state::SettingsStore>().settings().voice_options.whispers_only_from_friends;
                let heard = !prefs.local_mute && (prefs.is_friend() || !only_friends);
                heard.then(|| format!("{name} whispers to you"))
            });
            told = whisper.map(|title| Notice {
                line: Some(format!("{title}.")),
                desktop: Some(DesktopText { title, body: String::new() }),
                from: Some(session),
                ..Notice::new(NoticeKind::Whisper, SoundEvent::PrivateTextMessage)
            });
        }
        self.roster.update(cx, |view, cx| {
            view.roster_mut().apply_talking(session, talking);
            cx.notify();
        });
        told
    }

    /// The per-server memory follows the automatic transitions (marked on a fallback where UDP never worked, cleared on a
    /// return), the own roster row shows the state, and a fallback or return gets a chat line with upstream's wording.
    fn voice_transport_changed(&self, server: &str, state: VoiceTransportState, transition: Option<TransportTransition>, cx: &mut AsyncApp) {
        if let Some(update) = transition.and_then(TransportTransition::memory_update) {
            cx.update(|cx| cx.global_mut::<state::SettingsStore>().apply_udp_memory(server, Some(update)));
        }
        self.roster.update(cx, |view, cx| {
            view.roster_mut().voice_transport = Some(state);
            cx.notify();
        });
        if let Some(line) = ui::transport_chat_line(state, transition) {
            self.say(line.to_string(), cx);
        }
    }

    fn permission_denied(&self, permission_denied: &PermissionDenied, cx: &mut AsyncApp) -> Notice {
        let notice = self.roster.update(cx, |view, cx| {
            let notice = state::format_permission_denied(permission_denied, view.roster());
            cx.emit(ui::ChannelNews::Refused(notice.clone().into()));
            notice
        });
        Notice { line: Some(notice), ..Notice::new(NoticeKind::Refused, SoundEvent::PermissionDenied) }
    }
}

fn voice_limited_text(limit: u32, bitrate: u32) -> String {
    format!(
        "This server allows {} for each user. Your voice is sent at a lower quality, {}.",
        ui::bandwidth_text(limit),
        ui::bandwidth_text(bitrate)
    )
}

/// Adds a line of rumble's own to the chat.
pub(crate) fn say(chat: &Entity<ChatView>, line: String, cx: &mut App) {
    chat.update(cx, |view, cx| {
        view.push_system_message(line);
        cx.notify();
    });
}

/// Tells the user about `notice` in the ways they chose.
pub(crate) fn tell(notice: Notice, roster: &Entity<RosterView>, chat: &Entity<ChatView>, sound_engine: &Option<SoundEngine>, cx: &mut App) {
    let notices = &cx.global::<state::SettingsStore>().settings().notices;
    let ways = notices.ways_for(&notice, roster.read(cx).roster().users.len());
    let volume = notices.volume;
    if let Some(line) = notice.line.filter(|_| ways.chat) {
        say(chat, line, cx);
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

#[cfg(test)]
mod tests {
    use gpui::prelude::*;
    use gpui::{TestAppContext, VisualTestContext, WindowHandle};
    use gpui_component::Root;
    use gpui_component::menu::AppMenuBar;
    use mumble_client::mumble_proto::tcp::{ChannelRemove, ChannelState};

    use super::*;
    use crate::net::VoiceOptions;
    use crate::state::{LocalUserPrefs, SettingsStore};
    use crate::ui::main_window::test_support::TestSettingsDir;

    /// The loop running behind a real main window that nobody looks at, fed by hand.
    struct Running {
        net: async_channel::Sender<NetEvent>,
        window: WindowHandle<Root>,
        roster: Entity<RosterView>,
        chat: Entity<ChatView>,
        _settings_dir: TestSettingsDir,
    }

    impl Running {
        fn new(cx: &mut TestAppContext) -> Self {
            let settings_dir = TestSettingsDir::new();
            cx.update(|cx| {
                gpui_component::init(cx);
                cx.set_global(SettingsStore::at(settings_dir.path.join("settings.toml")));
                cx.set_app_identity("me.nico9889.rumble", "rumble");
            });
            let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
            let sound_engine = Rc::new(None);
            let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), sound_engine.clone(), false, false, cx));
            let mut built = None;
            let window = cx.add_window(|window, cx| {
                let app_menu_bar = AppMenuBar::new(cx);
                let root = cx.new(|cx| RumbleWindow::new(window, cx, roster.clone(), net_bridge.clone(), sound_engine.clone(), app_menu_bar));
                built = Some(root.clone());
                Root::new(root, window, cx)
            });
            let root = built.expect("the window's builder has run");
            let chat = root.read_with(cx, |root, _| root.chat.clone());
            let mut visual = VisualTestContext::from_window(window.into(), cx);
            visual.update(|window, _| window.activate_window());
            visual.run_until_parked();
            visual.deactivate_window();

            let (net, net_events) = async_channel::unbounded();
            let events = cx.update(|cx| EventLoop::new(root, None, net_events, cx));
            cx.update(|cx| cx.spawn(async move |cx| events.run(cx).await).detach());
            Self { net, window, roster, chat, _settings_dir: settings_dir }
        }

        /// Connected as session 1 in the root, with Anna (2) in the channel `anna_in`: the root (0) or "Games" (1).
        fn connected(cx: &mut TestAppContext, anna_in: u32) -> Self {
            let running = Self::new(cx);
            running.send(NetEvent::ServerConnected { session: 1 }, cx);
            running.send_roster(anna_in, cx);
            running
        }

        fn send(&self, event: NetEvent, cx: &mut TestAppContext) {
            self.net.try_send(event).expect("the loop runs");
            cx.run_until_parked();
        }

        fn send_roster(&self, anna_in: u32, cx: &mut TestAppContext) {
            for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Games")] {
                self.send(NetEvent::ChannelState(ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() }), cx);
            }
            self.send(user(1, "me", 0), cx);
            self.send(user(2, "Anna", anna_in), cx);
            self.send(NetEvent::InitialSyncComplete, cx);
        }

        fn chat_lines(&self, cx: &mut TestAppContext) -> Vec<String> {
            self.chat.read_with(cx, |chat, _| chat.log().messages.iter().map(|message| message.document.to_plain_text()).collect())
        }

        fn users(&self, cx: &mut TestAppContext) -> Vec<u32> {
            self.roster.read_with(cx, |view, _| {
                let mut users: Vec<_> = view.roster().users.keys().copied().collect();
                users.sort_unstable();
                users
            })
        }

        fn ignore_messages_of(&self, session: u32, cx: &mut TestAppContext) {
            let prefs = LocalUserPrefs { local_ignore: true, ..Default::default() };
            self.roster.update(cx, |view, cx| view.set_local_prefs(cx, session, None, prefs));
        }
    }

    fn user(session: u32, name: &str, channel_id: u32) -> NetEvent {
        NetEvent::UserState(UserState { session: Some(session), name: Some(name.into()), channel_id: Some(channel_id), ..Default::default() })
    }

    fn message(from: u32, text: &str) -> NetEvent {
        NetEvent::TextMessage(TextMessage { actor: Some(from), channel_id: vec![0], message: text.into(), ..Default::default() })
    }

    fn lost(retry_in: Option<u64>) -> NetEvent {
        NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(Some("Timed out.".into())), retry_in: retry_in.map(std::time::Duration::from_secs) }
    }

    /// The titles and texts of the notifications of the desktop so far.
    fn notifications(cx: &mut TestAppContext) -> Vec<String> {
        // Those that come together are sent as one: past the interval nothing waits any more.
        cx.executor().advance_clock(std::time::Duration::from_secs(60));
        cx.run_until_parked();
        cx.shown_system_notifications().into_iter().map(|shown| format!("{}: {}", shown.title, shown.body)).collect()
    }

    #[gpui::test]
    async fn only_changes_after_the_roster_has_arrived_are_told(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        assert_eq!(running.users(cx), [1, 2]);
        assert_eq!(running.chat_lines(cx), [""; 0], "the initial burst");

        running.send(user(3, "Bob", 0), cx);
        let told = running.chat_lines(cx);
        assert_eq!(told.len(), 1, "{told:?}");
        assert!(told[0].contains("Bob"), "{told:?}");

        // Another connection brings a roster of its own, with the same sessions for others.
        running.send(NetEvent::ServerConnected { session: 1 }, cx);
        running.send_roster(0, cx);
        assert_eq!(running.users(cx), [1, 2]);
        assert_eq!(running.chat_lines(cx), told);
    }

    #[gpui::test]
    async fn a_lost_connection_is_told_once_until_it_is_back(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        running.send(lost(Some(5)), cx);
        assert_eq!(running.users(cx), [0; 0]);
        assert_eq!(running.chat_lines(cx), ["Timed out."]);
        assert_eq!(notifications(cx), ["Connection lost: Timed out."]);

        running.send(NetEvent::Reconnecting, cx);
        running.send(lost(Some(10)), cx);
        assert_eq!(running.chat_lines(cx).len(), 1, "an attempt that will be repeated says nothing new");
        running.send(NetEvent::ServerConnected { session: 7 }, cx);
        assert_eq!(notifications(cx).last().map(String::as_str), Some("Connected again: "));
        assert_eq!(running.roster.read_with(cx, |view, _| view.roster().my_session), Some(7));

        running.send(lost(Some(5)), cx);
        running.send(lost(None), cx);
        assert_eq!(running.chat_lines(cx), ["Timed out."; 3], "the end of the attempts is told too");
    }

    #[gpui::test]
    async fn who_is_ignored_neither_writes_nor_is_told_about_on_the_desktop(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        running.send(message(2, "Hi"), cx);
        assert_eq!(notifications(cx), ["Anna in Root: Hi"]);
        running.ignore_messages_of(2, cx);
        running.send(message(2, "Are you there?"), cx);
        assert_eq!(running.chat_lines(cx), ["Hi"]);

        // The choice is gone together with the user, so it must be looked up before.
        let ways = state::Ways { chat: true, sound: false, desktop: true };
        cx.update(|cx| cx.global_mut::<SettingsStore>().change_notices(|notices| notices.set_ways(NoticeKind::ChannelTraffic, ways)));
        running.send(NetEvent::UserRemove(UserRemove { session: 2, ..Default::default() }), cx);
        assert_eq!(running.chat_lines(cx).len(), 2, "the chat says that Anna left");
        assert_eq!(notifications(cx).len(), 1);
    }

    #[gpui::test]
    async fn an_occupied_channel_is_not_removed(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 1);
        running.send(NetEvent::ChannelRemove(ChannelRemove { channel_id: 1 }), cx);
        assert_eq!(running.chat_lines(cx), ["Protocol violation: server sent remove for an occupied channel. Disconnecting."]);
        assert!(running.roster.read_with(cx, |view, _| view.roster().channel_display_name(1).is_some()));
    }

    #[gpui::test]
    async fn a_whisper_is_told_once_and_not_from_somebody_muted(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        let whispers = |session| NetEvent::TalkingChanged { session, talking: Some(HeardAs::Whisper) };
        running.send(whispers(1), cx);
        assert_eq!(running.chat_lines(cx), [""; 0], "the local user's own");
        for _ in 0..2 {
            running.send(whispers(2), cx);
            running.send(NetEvent::TalkingChanged { session: 2, talking: None }, cx);
        }
        assert_eq!(running.chat_lines(cx), ["Anna whispers to you."]);

        running.send(user(3, "Bob", 1), cx);
        let before = running.chat_lines(cx);
        running.roster.update(cx, |view, cx| view.set_local_prefs(cx, 3, None, LocalUserPrefs { local_mute: true, ..Default::default() }));
        running.send(whispers(3), cx);
        assert_eq!(running.chat_lines(cx), before);
    }

    #[gpui::test]
    async fn the_loop_goes_on_without_the_main_window(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        running.window.update(cx, |_, window, _| window.remove_window()).expect("the window is open");
        cx.run_until_parked();
        running.send(user(3, "Bob", 0), cx);
        running.send(message(2, "Are you there?"), cx);
        assert_eq!(running.users(cx), [1, 2, 3]);
        assert_eq!(running.chat_lines(cx).last().map(String::as_str), Some("Are you there?"));
    }

    #[test]
    fn a_notification_says_who_wrote_and_what_only_if_wanted() {
        let shown = |place, text: Option<&str>| message_notification("Anna", place, text.map(str::to_string));
        assert_eq!(shown(None, Some("Hi")), DesktopText { title: "Anna".into(), body: "Hi".into() });
        assert_eq!(shown(Some("Lobby"), Some("Hi")), DesktopText { title: "Anna in Lobby".into(), body: "Hi".into() });
        assert_eq!(shown(None, None).body, "Wrote to you");
        assert_eq!(shown(Some("Lobby"), Some(" ")).body, "Wrote in the channel");
    }
}
