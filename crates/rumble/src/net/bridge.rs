//! The interface's handle on the network thread.

use std::thread;

use crate::audio::levels::OutputVolume;
use crate::audio::position::PositionalAudio;
use crate::audio::loopback::LoopbackOptions;
use crate::net::access_rules::RulesChange;
use crate::net::bans::BanChange;
use crate::net::channel_edit::{ChannelEdit, NewChannel};
use crate::net::command::{ConnectionCommand, ContentRequest, MuteChange, NetCommand, StatsScope, UserContent};
use crate::net::command_loop::command_loop;
use crate::net::connection_report::ConnectionReport;
use crate::net::event::NetEvent;
use crate::net::registered_users::RegistrationChange;
use crate::net::server_trust::TrustDecision;
use crate::net::server_watch::{ServerAddress, ServerStatus};
use crate::net::start::{AudioHandles, ConnectParams, HeldKeys, SelfAudioState, StartChoices};
use crate::net::voice::VoiceOptions;
use crate::net::voice_targets::Audience;
use crate::recording::Plan;
use crate::servers::AccessTokens;

/// Owns the dedicated Tokio runtime thread (PLAN.md's "Async runtime" constraint) and the command
/// channels into it. Dropping this closes the command channels and joins the thread.
pub struct NetworkBridge {
    commands: async_channel::Sender<NetCommand>,
    connection_commands: async_channel::Sender<ConnectionCommand>,
    thread: Option<thread::JoinHandle<()>>,
    /// The last self-mute/deafen state the UI set (see [`SelfAudioState`]). A `Cell`: the bridge is
    /// owned through an `Rc` on the gpui thread only.
    self_audio: std::cell::Cell<SelfAudioState>,
    /// The Force TCP setting (WP-R02 part 2), stamped into every connect like `self_audio`.
    force_tcp: std::cell::Cell<bool>,
    /// The "Reconnect automatically" setting, stamped into every connect like `self_audio`.
    auto_reconnect: std::cell::Cell<bool>,
    /// The keys held now, stamped into every connect like `self_audio`.
    held: std::cell::Cell<HeldKeys>,
    output: OutputVolume,
    positional: PositionalAudio,
}

impl NetworkBridge {
    /// Spawns the network thread and returns the bridge alongside the event receiver the UI side
    /// should read from. `voice_endpoints` is the capture/playback rings `audio::AudioController`
    /// opened at startup (`None` if no audio device is available) — already `Arc<Mutex<_>>`-wrapped by
    /// its owner (STEP 7.1: `AudioController` needs that same `Arc` itself, to splice in new rings on
    /// a device hot-swap, so it — not this constructor — is the one place that creates it now) so it
    /// outlives any individual connection task and survives an `abort()` cleanly (a plain
    /// move-in-and-back-out would strand it on an aborted task).
    pub fn spawn(
        voice_endpoints: Option<std::sync::Arc<std::sync::Mutex<crate::audio::VoiceEndpoints>>>,
        voice_options: VoiceOptions,
        level_stats: Option<std::sync::Arc<crate::audio::meter::LevelStats>>,
    ) -> (Self, async_channel::Receiver<NetEvent>) {
        let (command_tx, command_rx) = async_channel::unbounded();
        let (event_tx, event_rx) = async_channel::unbounded();
        let (connection_command_tx, connection_command_rx) = async_channel::unbounded();

        // Normalized to a plain `Arc` (never `Option`) once here, so every downstream signature
        // (`command_loop`, `run_connection`, `drive_connection`, `VoicePath::start`,
        // `LoopbackController::new`) can hold and publish to it unconditionally instead of re-checking
        // `Option` at every call site -- a session with no audio device gets a harmless unread instance
        // (`LevelStats` is cheap `Default`, see its own doc), same "degrade, don't propagate `Option`
        // everywhere" precedent already used for `voice_endpoints`/`mixer` elsewhere.
        let output = OutputVolume::default();
        let positional = PositionalAudio::default();
        let audio = AudioHandles { endpoints: voice_endpoints, level_stats: level_stats.unwrap_or_default(), output: output.clone(), positional: positional.clone() };

        let thread = thread::Builder::new()
            .name("rumble-net".to_string())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("build dedicated Tokio runtime for the network thread");
                runtime.block_on(command_loop(command_rx, event_tx, connection_command_rx, audio, voice_options));
            })
            .expect("spawn dedicated network thread");

        (
            Self {
                commands: command_tx,
                connection_commands: connection_command_tx,
                thread: Some(thread),
                self_audio: std::cell::Cell::new(SelfAudioState::default()),
                force_tcp: std::cell::Cell::new(false),
                auto_reconnect: std::cell::Cell::new(false),
                held: std::cell::Cell::default(),
                output,
                positional,
            },
            event_rx,
        )
    }

    pub fn connect(&self, params: ConnectParams) {
        let _ = self.commands.try_send(NetCommand::Connect { params, choices: self.start_choices() });
    }

    /// STEP 8.3: called from `ui::cert_trust`'s Accept button — see `NetCommand::
    /// AcceptCertificateAndConnect`'s doc.
    pub fn accept_certificate_and_connect(&self, decision: TrustDecision, params: ConnectParams) {
        let _ = self
            .commands
            .try_send(NetCommand::AcceptCertificateAndConnect {
                decision,
                params,
                choices: self.start_choices(),
            });
    }

    fn start_choices(&self) -> StartChoices {
        StartChoices {
            self_audio: self.self_audio.get(),
            force_tcp: self.force_tcp.get(),
            auto_reconnect: self.auto_reconnect.get(),
            held: self.held.get(),
        }
    }

    /// The "Reconnect automatically" setting changed: applied to the running connection and to later ones.
    pub fn set_auto_reconnect(&self, enabled: bool) {
        self.auto_reconnect.set(enabled);
        let _ = self.connection_commands.try_send(ConnectionCommand::SetAutoReconnect(enabled));
    }

    /// Seeds the "Reconnect automatically" setting (the persisted one, at startup) without sending anything.
    pub fn seed_auto_reconnect(&self, enabled: bool) {
        self.auto_reconnect.set(enabled);
    }

    /// Replaces the access tokens of the running connection. The server then says anew which channels may be entered.
    pub fn set_access_tokens(&self, tokens: AccessTokens) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetAccessTokens(tokens));
    }

    /// Asks for a [`ConnectionReport`]. No answer comes while disconnected.
    pub fn describe_connection(&self, answer: async_channel::Sender<ConnectionReport>) {
        let _ = self.connection_commands.try_send(ConnectionCommand::DescribeConnection(answer));
    }

    /// Asks each of `servers` for its users and latency every few seconds, until the receiver is dropped. Each of them
    /// sees the user's address.
    pub fn watch_servers(&self, servers: Vec<ServerAddress>) -> async_channel::Receiver<(ServerAddress, ServerStatus)> {
        let (answers, receiver) = async_channel::unbounded();
        let _ = self.commands.try_send(NetCommand::WatchServers { servers, answers });
        receiver
    }

    /// While waiting to reconnect, tries now instead of at the end of the delay.
    pub fn reconnect_now(&self) {
        let _ = self.connection_commands.try_send(ConnectionCommand::ReconnectNow);
    }

    /// STEP 8: called from `ui::server_list`'s Disconnect action and `ui::roster`'s toolbar button —
    /// the natural counterpart to `connect`.
    pub fn disconnect(&self) {
        let _ = self.commands.try_send(NetCommand::Disconnect);
    }

    /// Asks the active connection to move the local user to `channel_id`. A no-op if disconnected.
    pub fn move_to_channel(&self, channel_id: u32) {
        tracing::debug!(channel_id, "move_to_channel requested");
        let _ = self.connection_commands.try_send(ConnectionCommand::MoveToChannel(channel_id));
    }

    pub fn add_channel(&self, channel: NewChannel) {
        let _ = self.connection_commands.try_send(ConnectionCommand::AddChannel(channel));
    }

    pub fn edit_channel(&self, channel_id: u32, edit: ChannelEdit) {
        let _ = self.connection_commands.try_send(ConnectionCommand::EditChannel { channel_id, edit });
    }

    pub fn remove_channel(&self, channel_id: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RemoveChannel(channel_id));
    }

    /// The server wants the right to link in both channels.
    pub fn link_channels(&self, channel_id: u32, other: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::LinkChannels { channel_id, other });
    }

    /// The server wants the right to link in `channel_id` only.
    pub fn unlink_channels(&self, channel_id: u32, others: Vec<u32>) {
        let _ = self.connection_commands.try_send(ConnectionCommand::UnlinkChannels { channel_id, others });
    }

    /// Sets the local user's self-mute flag: applied to the active connection (if any) and remembered
    /// for the next one (see [`SelfAudioState`]).
    pub fn set_self_mute(&self, mute: bool) {
        self.self_audio.set(SelfAudioState { mute, ..self.self_audio.get() });
        let _ = self.connection_commands.try_send(ConnectionCommand::SetSelfMute(mute));
    }

    /// Sets the local user's self-deafen flag: applied to the active connection (if any) and remembered
    /// for the next one (see [`SelfAudioState`]).
    pub fn set_self_deaf(&self, deaf: bool) {
        self.self_audio.set(SelfAudioState { deaf, ..self.self_audio.get() });
        let _ = self.connection_commands.try_send(ConnectionCommand::SetSelfDeaf(deaf));
    }

    /// Seeds the remembered self-mute/deafen state (the persisted toolbar state at startup) without
    /// sending anything, so the very first connect already starts in it.
    pub fn seed_self_audio(&self, state: SelfAudioState) {
        self.self_audio.set(state);
    }

    /// WP-R02 part 2: the Force TCP setting changed (R-D4/R-D5). Remembered for the next connect and
    /// applied at once to the running connection, if any.
    pub fn set_force_tcp(&self, force_tcp: bool) {
        self.force_tcp.set(force_tcp);
        let _ = self.connection_commands.try_send(ConnectionCommand::SetForceTcp(force_tcp));
    }

    /// Seeds the Force TCP setting (the persisted one, at startup) without sending anything.
    pub fn seed_force_tcp(&self, force_tcp: bool) {
        self.force_tcp.set(force_tcp);
    }

    /// Asks the active connection to send a chat message to `channel_id`. `html` is already-composed
    /// markup (`chat::markdown_to_html`/`chat::plain_to_html` output) — this method doesn't compose or
    /// sanitize it. A no-op if disconnected.
    pub fn send_text_message(&self, channel_id: u32, html: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SendTextMessage { channel_id, html });
    }

    /// Tells the active connection to start/stop transmitting captured audio — see
    /// `ConnectionCommand::SetPushToTalk` — and the next one whether the key is held.
    pub fn set_push_to_talk(&self, down: bool) {
        self.held.set(HeldKeys { push_to_talk: down, ..self.held.get() });
        let _ = self.connection_commands.try_send(ConnectionCommand::SetPushToTalk(down));
    }

    /// Silences the microphone while the push-to-mute key is held.
    pub fn set_push_to_mute(&self, held: bool) {
        self.held.set(HeldKeys { push_to_mute: held, ..self.held.get() });
        let _ = self.connection_commands.try_send(ConnectionCommand::SetPushToMute(held));
    }

    /// Sends the voice to `audience` while a whisper or shout key is held, `None` for the own channel again.
    pub fn set_audience(&self, audience: Option<Audience>) {
        self.held.set(HeldKeys { whisper: audience.is_some(), ..self.held.get() });
        let _ = self.connection_commands.try_send(ConnectionCommand::SetAudience(audience));
    }

    /// The volume of everything rumble plays. Whoever holds it, sets it or follows it at once.
    pub fn output_volume(&self) -> &OutputVolume {
        &self.output
    }

    /// Where the network thread gets the settings of positional audio and what the game says.
    pub fn positional_audio(&self) -> &PositionalAudio {
        &self.positional
    }

    /// STEP 7.1: applies new voice/DSP settings immediately. Sends to *both* command channels — see
    /// `NetCommand::UpdateVoiceOptions`'s doc for why one send can't reach both consumers: `command_loop`
    /// remembers `options` for the next connection, and (if a connection is active right now) its
    /// `VoicePath` picks it up on this same tick via `ConnectionCommand::UpdateVoiceOptions`.
    pub fn set_voice_options(&self, options: VoiceOptions) {
        let options = VoiceOptions { with_position: self.positional.is_enabled(), ..options };
        let _ = self.commands.try_send(NetCommand::UpdateVoiceOptions(options));
        let _ = self.connection_commands.try_send(ConnectionCommand::UpdateVoiceOptions(options));
    }

    /// STEP 7.2: enables/reconfigures the self-loopback ("echo test") path — see `audio::loopback`'s
    /// module doc. Works with and without a connection; while on, no connection sends the microphone.
    pub fn set_loopback_options(&self, options: LoopbackOptions) {
        let _ = self.commands.try_send(NetCommand::SetLoopbackOptions(options));
    }

    /// STEP 8.1: kicks `session` off the server. A no-op if disconnected; the server enforces whether
    /// this client is actually allowed to (see `ConnectionCommand::KickUser`'s doc).
    pub fn kick_user(&self, session: u32, reason: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::KickUser { session, reason });
    }

    /// STEP 8.1: "Move Here" — moves another user into `channel_id`. A no-op if disconnected; the
    /// server enforces the `Move` ACL permission.
    pub fn move_user_to_channel(&self, session: u32, channel_id: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::MoveUserToChannel { session, channel_id });
    }

    /// Asks for the server's bans; the answer is a [`NetEvent::BanList`].
    pub fn request_ban_list(&self) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RequestBanList);
    }

    /// Changes the server's bans; the answer is a [`NetEvent::BanList`]. A new ban here can last a while, or concern only
    /// one of certificate and address, which [`Self::ban_user`] cannot say.
    pub fn change_bans(&self, change: BanChange) {
        let _ = self.connection_commands.try_send(ConnectionCommand::ChangeBans(change));
    }

    /// Asks for the access rules of a channel; the answer is a [`NetEvent::AccessRules`].
    pub fn request_access_rules(&self, channel_id: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RequestAccessRules(channel_id));
    }

    /// Changes the access rules of a channel; the answer is a [`NetEvent::AccessRules`].
    pub fn change_access_rules(&self, channel_id: u32, change: RulesChange) {
        let _ = self.connection_commands.try_send(ConnectionCommand::ChangeAccessRules { channel_id, change });
    }

    /// Asks for the registered user called `name`; the answer is a [`NetEvent::RegisteredNames`].
    pub fn find_registered_user(&self, name: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::FindRegisteredUser(name));
    }

    /// Asks for the registered users; the answer is a [`NetEvent::RegisteredUsers`].
    pub fn request_registered_users(&self) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RequestRegisteredUsers);
    }

    /// Changes the registered users; the answer is a [`NetEvent::RegisteredUsers`].
    pub fn change_registration(&self, change: RegistrationChange) {
        let _ = self.connection_commands.try_send(ConnectionCommand::ChangeRegistration(change));
    }

    pub fn register_user(&self, session: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RegisterUser(session));
    }

    pub fn remove_content(&self, session: u32, content: UserContent) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RemoveContent { session, content });
    }

    /// Kicks `session` and bans certificate and address for ever, which is what the server's own message does.
    pub fn ban_user(&self, session: u32, reason: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::BanUser { session, reason });
    }

    /// Asks for the local user's permissions in `channel_id`; the answer is a [`NetEvent::PermissionsGranted`].
    pub fn query_permissions(&self, channel_id: u32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::QueryPermissions(channel_id));
    }

    /// Sets the local user's avatar to a PNG or JPEG the server accepts, or removes it when `image` is empty.
    pub fn set_my_avatar(&self, image: Vec<u8>) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetMyAvatar(image));
    }

    /// Sets the local user's comment to `html`, or removes it when `html` is empty.
    pub fn set_my_comment(&self, html: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetMyComment(html));
    }

    /// Registers the local user on this server.
    pub fn register_myself(&self) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RegisterMyself);
    }

    /// Asks for content the server announced. Asks once: the caller remembers what it asked for (`state::Blob`).
    pub fn request_content(&self, request: ContentRequest) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RequestContent(request));
    }

    /// Asks about one user's connection; the answer is a [`NetEvent::UserStats`].
    pub fn request_user_stats(&self, session: u32, scope: StatsScope) {
        let _ = self.connection_commands.try_send(ConnectionCommand::RequestUserStats { session, scope });
    }

    /// STEP 8.1: server-side mutes/unmutes another user (admin action).
    pub fn set_user_mute(&self, session: u32, change: MuteChange) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetUserMute { session, change });
    }

    /// STEP 8.1: server-side deafens/undeafens another user (admin action).
    pub fn set_user_deaf(&self, session: u32, deafened: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetUserDeaf { session, deafened });
    }

    /// STEP 8.1: toggles priority-speaker status for `session`.
    pub fn set_priority_speaker(&self, session: u32, enabled: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetPrioritySpeaker { session, enabled });
    }

    /// See [`ConnectionCommand::SetListeningVolume`].
    pub fn set_listening_volume(&self, channel_id: u32, volume: f32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetListeningVolume { channel_id, volume });
    }

    /// STEP 8.1: starts/stops listening to `channel_id` from the local user's own session.
    pub fn toggle_channel_listening(&self, channel_id: u32, listening: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::ToggleChannelListening { channel_id, listening });
    }

    /// STEP 8.1: sends a private message to one or more sessions. `html` is already-composed markup,
    /// same convention as `send_text_message`.
    pub fn send_private_message(&self, sessions: Vec<u32>, html: String) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SendPrivateMessage { sessions, html });
    }

    /// STEP 8.1: sends a message to `channel_id` (not necessarily the local user's current channel),
    /// optionally recursive to its sub-channels ("tree").
    pub fn send_channel_message(&self, channel_id: u32, html: String, recursive: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SendChannelMessage { channel_id, html, recursive });
    }

    /// STEP 8.1: Local Mute — silences `session`'s incoming voice for this client only, purely local
    /// state (see `ConnectionCommand::SetLocalMute`'s doc). A no-op if disconnected, same as every
    /// other `ConnectionCommand` — there's no locally-muted state to keep while no connection (and thus
    /// no `JitterBuffer`) exists.
    pub fn set_local_mute(&self, session: u32, muted: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetLocalMute { session, muted });
    }

    /// Sent while disconnected, it does nothing.
    pub fn start_recording(&self, plan: Plan) {
        let _ = self.connection_commands.try_send(ConnectionCommand::StartRecording(plan));
    }

    pub fn stop_recording(&self) {
        let _ = self.connection_commands.try_send(ConnectionCommand::StopRecording);
    }

    pub fn set_friend(&self, session: u32, friend: bool) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetFriend { session, friend });
    }

    /// STEP 8.1: Local Volume — scales `session`'s incoming voice for this client only, purely local
    /// state (see `ConnectionCommand::SetLocalVolume`'s doc). A no-op if disconnected.
    pub fn set_local_volume(&self, session: u32, volume: f32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetLocalVolume { session, volume });
    }
}

impl Drop for NetworkBridge {
    fn drop(&mut self) {
        self.commands.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::net::command_loop::first_choices;
    use crate::net::connection::tests::test_connection_commands;
    use crate::net::start::Carried;
    use crate::net::voice::TransportStart;

    /// A key let go of while there is no connection, or while one is being made, is not held for the next one.
    #[test]
    fn the_keys_held_now_are_the_ones_the_next_connection_starts_with() {
        let all = HeldKeys { push_to_talk: true, push_to_mute: true, whisper: true };
        let (bridge, _events) = NetworkBridge::spawn(None, VoiceOptions::default(), None);
        bridge.set_push_to_talk(true);
        bridge.set_push_to_mute(true);
        bridge.set_audience(Some(Audience::default()));
        assert_eq!(bridge.start_choices().held, all);

        let mut carried = Carried::test();
        let (waiting_tx, waiting) = test_connection_commands();
        waiting_tx.try_send(ConnectionCommand::SetPushToTalk(true)).unwrap();
        waiting_tx.try_send(ConnectionCommand::SetPushToMute(true)).unwrap();
        waiting_tx.try_send(ConnectionCommand::SetAudience(Some(Audience::default()))).unwrap();
        waiting_tx.try_send(ConnectionCommand::MoveToChannel(3)).unwrap();
        carried.remember_waiting(&waiting);
        assert_eq!(carried.held, all);
        assert!(waiting.is_empty(), "the channel ids are those of the last connection");

        bridge.set_push_to_talk(false);
        bridge.set_push_to_mute(false);
        bridge.set_audience(None);
        assert_eq!(bridge.start_choices().held, HeldKeys::default());
        waiting_tx.try_send(ConnectionCommand::SetPushToTalk(false)).unwrap();
        waiting_tx.try_send(ConnectionCommand::SetPushToMute(false)).unwrap();
        waiting_tx.try_send(ConnectionCommand::SetAudience(None)).unwrap();
        carried.remember_waiting(&waiting);
        assert_eq!(carried.held, HeldKeys::default());
    }

    #[test]
    fn the_bridge_remembers_the_self_audio_state_for_the_next_connect() {
        let (bridge, _events) = NetworkBridge::spawn(None, VoiceOptions::default(), None);
        bridge.seed_self_audio(SelfAudioState { mute: true, deaf: false });
        bridge.set_self_deaf(true);
        assert_eq!(bridge.self_audio.get(), SelfAudioState { mute: true, deaf: true });
        bridge.set_self_mute(false);
        bridge.set_self_deaf(false);
        assert_eq!(bridge.self_audio.get(), SelfAudioState::default());
    }

    /// WP-R02 part 2: Force TCP is stamped into every connect like the self-audio state, and the
    /// server's memory key and mark come from the connect params.
    #[test]
    fn the_bridge_remembers_force_tcp_for_the_next_connect() {
        let (bridge, _events) = NetworkBridge::spawn(None, VoiceOptions::default(), None);
        bridge.seed_force_tcp(true);
        assert!(bridge.force_tcp.get());
        bridge.set_force_tcp(false);
        assert!(!bridge.force_tcp.get());

        let params = ConnectParams { host: "voice.example.org".into(), port: 64738, username: "u".into(), password: None, identity: None, udp_known_broken: true, tokens: AccessTokens::default() };
        let local = first_choices(&params, VoiceOptions::default(), StartChoices { self_audio: SelfAudioState::default(), force_tcp: true, auto_reconnect: false, held: HeldKeys::default() });
        assert_eq!(local.transport, TransportStart { server: "voice.example.org:64738".into(), force_tcp: true, udp_known_broken: true });
    }
}
