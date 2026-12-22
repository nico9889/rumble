//! Applies what the network thread reports to the interface: the views, the sounds, the notifications, the settings and the
//! dialogs.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, AsyncApp, Entity, WindowHandle};
use gpui_component::Root;

use crate::audio::AudioController;
use crate::net::{NetEvent, NetworkBridge};
use crate::sound::{SoundEngine, SoundEvent};
use crate::state::{DesktopText, Notice, NoticeKind, Parties};
use crate::ui::main_window::RumbleWindow;
use crate::ui::{ChatView, RosterView};
use crate::{net, notify, state, ui};

/// Reads the events of the network bridge until the main window is closed, and holds what they change.
pub(crate) struct EventLoop {
    /// Never read here: dropping it would end the capture and the playback.
    pub(crate) audio_controller: Option<Rc<RefCell<AudioController>>>,
    /// Also keeps the network thread alive.
    pub(crate) net_bridge: Rc<NetworkBridge>,
    pub(crate) chat: Entity<ChatView>,
    pub(crate) root: Entity<RumbleWindow>,
    pub(crate) window: WindowHandle<Root>,
    pub(crate) roster: Entity<RosterView>,
    pub(crate) sound_engine: Rc<Option<SoundEngine>>,
    pub(crate) net_events: async_channel::Receiver<NetEvent>,
}

impl EventLoop {
    pub(crate) async fn run(self, cx: &mut AsyncApp) {
        let Self { audio_controller: _audio_controller, net_bridge, chat, root, window: window_handle, roster, sound_engine, net_events } = self;
        // Whether the roster of this connection has arrived. Until then `UserState`s are the initial burst and tell nothing;
        // afterwards they are changes, with a notice each. Channels never have one.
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
                            (sound, view.log().messages.back().map(|message| message.document.to_plain_text()))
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
    }
}

fn voice_limited_text(limit: u32, bitrate: u32) -> String {
    format!(
        "This server allows {} for each user. Your voice is sent at a lower quality, {}.",
        ui::bandwidth_text(limit),
        ui::bandwidth_text(bitrate)
    )
}

/// Tells the user about `notice` in the ways they chose.
pub(crate) fn tell(notice: Notice, roster: &Entity<RosterView>, chat: &Entity<ChatView>, sound_engine: &Option<SoundEngine>, cx: &mut App) {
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

#[cfg(test)]
mod tests {
    use gpui::prelude::*;
    use gpui::{TestAppContext, VisualTestContext};
    use gpui_component::menu::AppMenuBar;
    use mumble_client::mumble_proto::tcp::{ChannelRemove, ChannelState, TextMessage, UserRemove, UserState};

    use super::*;
    use crate::audio::levels::HeardAs;
    use crate::net::{DisconnectCause, VoiceOptions};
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
            let events = EventLoop { audio_controller: None, net_bridge, chat: chat.clone(), root, window, roster: roster.clone(), sound_engine, net_events };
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
    async fn the_loop_ends_with_the_main_window(cx: &mut TestAppContext) {
        let running = Running::connected(cx, 0);
        running.window.update(cx, |_, window, _| window.remove_window()).expect("the window is open");
        cx.run_until_parked();
        assert!(!running.net.is_closed(), "it is noticed at the next event");
        running.send(user(3, "Bob", 0), cx);
        assert_eq!(running.users(cx), [1, 2, 3], "which is still applied");
        assert!(running.net.is_closed());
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
