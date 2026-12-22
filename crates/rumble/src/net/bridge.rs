use std::thread;
use std::time::Instant;

use tracing::Instrument;

use mumble_client::connect::{self, ConnectError, Timeouts};
use mumble_client::connection::{Connection, ConnectionOptions, Event};
use mumble_client::handshake::{HandshakeError, HandshakeOutcome, RejectKind};
use mumble_client::message::Message;
use mumble_client::mumble_proto::tcp::{
    self, permission_denied, ChannelRemove, ChannelState, PermissionDenied, PermissionQuery, QueryUsers, RequestBlob, ServerConfig, TextMessage, UserList, UserRemove, UserState, VoiceTarget,
};
use mumble_client::permissions::Permissions;
use mumble_client::ping;
use mumble_client::tcp::MessageType;
use mumble_client::tls::{CertificatePin, CertificatePinMismatch, PinAlgorithm};
use mumble_client::transport::VoiceRoute;
use mumble_client::voice::CryptSetupUpdate;
use mumble_client::{handshake, tls};
use rustls::client::danger::ServerCertVerifier;
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::RootCertStore;
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::UdpSocket;
use tokio::time::Instant as ClockInstant;
use zeroize::Zeroizing;

use crate::audio::levels::{HeardAs, OutputVolume, VoiceLevels};
use crate::net::voice::Destination;
use crate::net::voice_targets::{Audience, VoiceTargets};
use crate::audio::loopback::{LoopbackController, LoopbackDspOptions, LoopbackOptions};
use crate::identity::ClientCertificate;
use crate::net::access_rules::{RulesAnswer, RulesChange, RulesQuestions};
use crate::net::bans::{Ban, BanAnswer, BanChange, BanQuestions};
use crate::net::channel_edit::{ChannelEdit, NewChannel};
use crate::net::client_cert_tls;
use crate::net::connection_report::{ConnectionReport, Encryption, Latency, ServerFacts};
use crate::net::server_watch::{self, ServerAddress, ServerStatus};
use crate::net::{PacketCount, Packets};
use crate::servers::AccessTokens;
use crate::net::listening::listening_volume;
use crate::net::reconnect::{keep_connected, Attempt, DisconnectCause, LastChannel, ListenedChannel, OwnChannels};
use crate::net::root_store;
use crate::net::trust_store::TrustStoreLocation;
use crate::net::registered_users::{RegisteredUser, RegistrationChange};
use crate::net::user_stats::UserStats;
use crate::net::voice::{self, Transport, TransportStart, VoicePath, VoiceSetup};
pub use crate::net::voice::{FallbackReason, QualityPreset, TransmitMode, TransportTransition, VoiceOptions, VoiceTransportState};

/// Parameters needed to open a connection — `ui::server_list` builds this from a `servers::Favorite`
/// (STEP 8) plus its resolved password/identity, same shape needed since STEP 2.
///
/// `Debug` is hand-implemented (not derived) to avoid ever printing `password` in plaintext — same
/// reasoning as `identity::ClientCertificate`'s own hand-written `Debug`, which this struct's
/// `identity` field already gets for free. The password sits in a wiping buffer (`Zeroizing`, STEP
/// 9.12), the type librumble's `Credentials::with_password` keeps it in, so it moves there without
/// a plain copy. `PartialEq` so `NetEvent::CertificateUntrusted` can carry one of these as plain retry
/// data.
#[derive(Clone, PartialEq)]
pub struct ConnectParams {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: Option<Zeroizing<String>>,
    /// Presented as a TLS client-authentication certificate when set (STEP 3) — see
    /// `client_cert_tls`'s module doc. `None` connects anonymously, same as STEP 2.
    pub identity: Option<ClientCertificate>,
    /// WP-R02 part 2: this server is remembered as having no working UDP (`state::Settings::
    /// udp_broken_servers`, keyed by [`Self::server_key`]), so voice starts on the TCP tunnel and UDP is
    /// probed in the background. Decided by the UI thread when it builds the params.
    pub udp_known_broken: bool,
    pub tokens: AccessTokens,
}

/// The key of the per-server "UDP did not work" memory (R-D3): `host:port` as typed, the same key the
/// TLS pin store uses (`net::trust_store`).
pub fn server_key(host: &str, port: u16) -> String {
    format!("{host}:{port}")
}

impl ConnectParams {
    /// This server's key in the per-server memories, see [`server_key`].
    pub fn server_key(&self) -> String {
        server_key(&self.host, self.port)
    }
}

impl std::fmt::Debug for ConnectParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConnectParams")
            .field("host", &self.host)
            .field("port", &self.port)
            .field("username", &self.username)
            .field("password", &self.password.as_ref().map(|_| "<redacted>"))
            .field("identity", &self.identity)
            .field("udp_known_broken", &self.udp_known_broken)
            .field("tokens", &self.tokens)
            .finish()
    }
}

/// The local user's self-mute/self-deafen state at the moment a connection starts (review M9). Part of
/// the connect command, not a `ConnectionCommand` sent after `ServerConnected`: that round trip through
/// the UI thread let the first voice-pump ticks run unmuted and transmit up to `CAPTURE_RING_MS` of
/// audio buffered while disconnected. `NetworkBridge` stamps its latest known state into every
/// connect, so `ConnectParams` builders (`ui::server_list`, the certificate retry) need not track it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SelfAudioState {
    pub mute: bool,
    pub deaf: bool,
}

/// The keys held at the moment a connection starts. The interface tells only when one goes down or up, so a connection
/// that starts in between has to be told.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(super) struct HeldKeys {
    push_to_talk: bool,
    push_to_mute: bool,
    /// A whisper or shout key.
    whisper: bool,
}

/// The choices [`NetworkBridge`] stamps into every connect.
#[derive(Debug, Clone, Copy)]
pub struct StartChoices {
    self_audio: SelfAudioState,
    force_tcp: bool,
    auto_reconnect: bool,
    held: HeldKeys,
}

/// What one connection starts with and hands to the next when it drops (STEP 9.21): the voice/DSP options, the
/// self-mute/deafen state, the voice transport's start (Force TCP, the server's remembered UDP mark and its memory
/// key), whether to reconnect, the channels the user was in and listened to, and the keys held.
#[derive(Debug, Clone)]
pub(super) struct Carried {
    options: VoiceOptions,
    pub(super) self_audio: SelfAudioState,
    transport: TransportStart,
    pub(super) auto_reconnect: bool,
    channel: Option<LastChannel>,
    listened: Vec<ListenedChannel>,
    tokens: AccessTokens,
    /// How the running connection is protected. Set anew by each one.
    encryption: Option<Encryption>,
    held: HeldKeys,
}

impl Carried {
    #[cfg(test)]
    pub(super) fn test() -> Self {
        Self {
            options: VoiceOptions { aec_enabled: false, ..Default::default() },
            self_audio: SelfAudioState::default(),
            transport: TransportStart::default(),
            auto_reconnect: true,
            channel: None,
            listened: Vec::new(),
            tokens: AccessTokens::default(),
            encryption: None,
            held: HeldKeys::default(),
        }
    }

    /// Keeps the choice a command makes, so that the next connection starts with it.
    pub(super) fn remember(&mut self, command: &ConnectionCommand) {
        match command {
            ConnectionCommand::SetSelfMute(mute) => self.self_audio.mute = *mute,
            ConnectionCommand::SetSelfDeaf(deaf) => self.self_audio.deaf = *deaf,
            ConnectionCommand::SetForceTcp(force_tcp) => self.transport.force_tcp = *force_tcp,
            ConnectionCommand::UpdateVoiceOptions(options) => self.options = *options,
            ConnectionCommand::SetAutoReconnect(enabled) => self.auto_reconnect = *enabled,
            ConnectionCommand::SetAccessTokens(tokens) => self.tokens = tokens.clone(),
            ConnectionCommand::SetPushToTalk(held) => self.held.push_to_talk = *held,
            ConnectionCommand::SetPushToMute(held) => self.held.push_to_mute = *held,
            ConnectionCommand::SetAudience(audience) => self.held.whisper = audience.is_some(),
            _ => {}
        }
    }

    /// Keeps the choices made while there was no connection, and drops the commands for the one before.
    fn remember_waiting(&mut self, commands: &async_channel::Receiver<ConnectionCommand>) {
        while let Ok(command) = commands.try_recv() {
            self.remember(&command);
        }
    }
}

/// How many events may wait for the interface before a connection stops reading from the server. TCP then holds the server
/// back. The channel itself has no limit: a full one would stop the voice and the pings, and for good if the interface was
/// waiting for the network thread to end.
const MAX_WAITING_EVENTS: usize = 256;

/// How often a connection that stopped reading looks whether the interface has caught up.
const CATCH_UP_POLL: std::time::Duration = std::time::Duration::from_millis(10);

/// Where the voice for `audience` goes, and what the server must be told first.
fn destination_for(audience: Option<Audience>, targets: &mut VoiceTargets) -> (Destination, Option<VoiceTarget>) {
    match audience {
        None => (Destination::Channel, None),
        Some(audience) if audience.is_empty() => (Destination::Nobody, None),
        Some(audience) => {
            let (number, message) = targets.number_for(&audience);
            (Destination::Audience { number, heard_as: audience.heard_as() }, message)
        }
    }
}

/// Commands the UI side sends into the network thread, addressed to the bridge itself (as opposed to
/// [`ConnectionCommand`], addressed to whichever connection is currently active).
#[derive(Debug, Clone)]
pub enum NetCommand {
    /// `force_tcp`: the Force TCP setting at the moment of the connect, stamped by `NetworkBridge` like
    /// `self_audio` (WP-R02 part 2).
    Connect { params: ConnectParams, choices: StartChoices },
    Disconnect,
    /// STEP 7.1: updates the `VoiceOptions` `command_loop` hands to *future* connections — the
    /// "settings survive a reconnect" half of hot-apply. The "already-connected" half is
    /// `ConnectionCommand::UpdateVoiceOptions`, sent separately (see `NetworkBridge::
    /// set_voice_options`, which sends both): `command_loop` only holds the `NetCommand` receiver, not
    /// a sender into the per-connection `ConnectionCommand` channel, so one update can't reach both
    /// consumers through a single send.
    UpdateVoiceOptions(VoiceOptions),
    /// STEP 7.2: updates the self-loopback ("echo test") settings — see `audio::loopback`'s module
    /// doc. Handled entirely by `command_loop`, which drives the loopback pump timer and tells every
    /// connection, present or later, through [`crate::audio::VoiceEndpoints::echo_test`].
    SetLoopbackOptions(LoopbackOptions),
    /// Asks servers for users and latency until the receiver of `answers` is dropped. Needs no connection.
    WatchServers { servers: Vec<ServerAddress>, answers: async_channel::Sender<(ServerAddress, ServerStatus)> },
    /// STEP 8.3: the user accepted an unknown/changed server certificate shown in response to
    /// `NetEvent::CertificateUntrusted` — connects with `params` like `Connect`, with `decision` for that
    /// attempt. The decision is applied in memory and reaches the store only after the attempt's TLS
    /// handshake has proven the server's key, and only if the stored pin is still the one the prompt showed
    /// (STEP 9.10, see [`TrustDecision`]). A separate variant rather than a side-channel persist call: keeps
    /// `net::trust_store::TrustStore` reachable only from this thread, with no UI-thread access to it at all.
    AcceptCertificateAndConnect {
        decision: TrustDecision,
        params: ConnectParams,
        choices: StartChoices,
    },
}

/// What a user shows of themselves, and an administrator can remove.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserContent {
    Comment,
    Avatar,
}

/// What a server-side mute of another user should become.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MuteChange {
    Mute,
    /// Lets the user speak again, by lifting the mute, the server's suppression, or both.
    Lift { mute: bool, suppress: bool },
}

impl MuteChange {
    /// The `UserState` fields `(mute, suppress)`. Only the server suppresses, so a client can send no `true` there.
    fn wire_fields(self) -> (Option<bool>, Option<bool>) {
        match self {
            Self::Mute => (Some(true), None),
            Self::Lift { mute, suppress } => (mute.then_some(false), suppress.then_some(false)),
        }
    }
}

/// Content the server announces by hash and sends on request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContentRequest {
    /// The avatars of these sessions.
    Avatars(Vec<u32>),
    /// The comment of a session.
    Comment(u32),
    /// The description of a channel.
    Description(u32),
}

impl From<ContentRequest> for RequestBlob {
    fn from(request: ContentRequest) -> Self {
        match request {
            ContentRequest::Avatars(sessions) => Self { session_texture: sessions, ..Self::default() },
            ContentRequest::Comment(session) => Self { session_comment: vec![session], ..Self::default() },
            ContentRequest::Description(channel_id) => Self { channel_description: vec![channel_id], ..Self::default() },
        }
    }
}

/// How much of a user's statistics to ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatsScope {
    Everything,
    /// Only what changes: times, ping and packets.
    Counters,
}

/// Commands the UI side sends to the *currently active* connection (STEP 4): moving the local user to
/// another channel, and muting/deafening the local user. There are no dedicated `Connection` methods for
/// these (`mumble-client`'s §10 design keeps that type free of business logic — see `bridge.rs`'s own
/// doc), so `drive_connection` builds and sends the `UserState` deltas itself via `Connection::send_raw`.
/// Sent while disconnected are silently dropped (`try_send` on a channel nobody is reading yet).
///
/// `SendTextMessage` (STEP 5) is the one exception with a dedicated `Connection` method
/// (`send_text_message`) rather than a hand-built `send_raw` delta — see that method's doc.
/// `channel_id`-only: STEP 5's compose box always targets the local user's current channel (see
/// `state::Roster::my_channel_id`) — kept unchanged rather than folded into STEP 8.1's
/// `SendChannelMessage`/`SendPrivateMessage` below, since the compose box's "current channel" target
/// never needs a `session` list or a `tree_id` recursive flag.
#[derive(Debug, Clone)]
pub enum ConnectionCommand {
    /// Asks the server for the local user's permissions in a channel. The answer is a
    /// [`NetEvent::PermissionsGranted`].
    QueryPermissions(u32),
    /// Asks for content the server only announced. Each answer is a [`NetEvent::UserState`] or
    /// [`NetEvent::ChannelState`].
    RequestContent(ContentRequest),
    /// Asks about one user's connection. The answer is a [`NetEvent::UserStats`], or a permission error.
    RequestUserStats { session: u32, scope: StatsScope },
    MoveToChannel(u32),
    /// The server answers with the new [`NetEvent::ChannelState`], or refuses, or says nothing.
    AddChannel(NewChannel),
    EditChannel { channel_id: u32, edit: ChannelEdit },
    /// Removes the channel with its sub-channels.
    RemoveChannel(u32),
    LinkChannels { channel_id: u32, other: u32 },
    /// Ends the links between the channel and `others`.
    UnlinkChannels { channel_id: u32, others: Vec<u32> },
    /// Sets the local user's avatar; no bytes remove it. The server answers with the new [`NetEvent::UserState`].
    SetMyAvatar(Vec<u8>),
    /// Sets the local user's comment, as HTML; an empty text removes it.
    SetMyComment(String),
    /// Ties the local user's name to their certificate on this server. A client cannot undo it.
    RegisterMyself,
    SetSelfMute(bool),
    SetSelfDeaf(bool),
    SendTextMessage { channel_id: u32, html: String },
    /// STEP 6b: push-to-talk edge from the UI (a key held/released while the rumble window has
    /// focus — gpui 0.2.2 has no global-hotkey API, verified by reading its source, so this only
    /// works while the window is focused). The network thread, not the UI, owns the consequences:
    /// `frame_number` sequencing and the terminator frame that ends a talk spurt on release (see
    /// `net::voice::VoicePath::drain_capture`). A no-op if disconnected or if no capture device was
    /// opened at startup.
    SetPushToTalk(bool),
    /// The push-to-mute key: while held, nothing is transmitted, whatever the transmit mode. The server is not told.
    SetPushToMute(bool),
    /// Sends the voice to these users and channels, or to nobody if there are none, whatever the transmit mode. `None`
    /// for the own channel again.
    SetAudience(Option<Audience>),
    /// STEP 7.1: applies a new `VoiceOptions` to the currently active connection's `VoicePath`
    /// immediately (`net::voice::VoicePath::update_options`) — the "already connected" half of
    /// hot-apply, see `NetCommand::UpdateVoiceOptions`'s doc for the other half. A no-op if
    /// disconnected or if no voice path is active (same as every other `ConnectionCommand`).
    UpdateVoiceOptions(VoiceOptions),
    /// STEP 8.1: kicks `session` off the server with `reason` (`UserRemove`, `ban: Some(false)`). The
    /// server, not this client, enforces the `Kick|Ban|Write` ACL permission this requires — no local
    /// permission-tracking exists yet (PLAN.md's STEP 8.1 entry: "no-silent-degradation," a rejected
    /// action surfaces as a visible chat error the same way `PermissionDenied` already does).
    KickUser { session: u32, reason: String },
    /// STEP 8.1: "Move Here" — moves *another* user (`session`) into `channel_id` (in practice, always
    /// the local user's own current channel). Distinct from `MoveToChannel`, which only ever targets
    /// `my_session`; this needs its own variant since the target session differs from the sender.
    /// Requires the `Move` ACL permission — same no-tracking, server-rejects-with-visible-error
    /// approach as every other admin action here.
    MoveUserToChannel { session: u32, channel_id: u32 },
    /// Kicks `session` and bans certificate and address for ever, all that the server's own message can say.
    BanUser { session: u32, reason: String },
    /// Asks for the server's bans, or the users registered there. The answers are a [`NetEvent::BanList`] and a
    /// [`NetEvent::RegisteredUsers`], or a permission error.
    RequestBanList,
    RequestRegisteredUsers,
    /// Changes the server's list as it is by then. The answer is the new list.
    ChangeBans(BanChange),
    /// The answer is a [`NetEvent::AccessRules`], or a permission error.
    RequestAccessRules(u32),
    ChangeAccessRules { channel_id: u32, change: RulesChange },
    /// Asks for the number of the registered user with this name.
    FindRegisteredUser(String),
    /// The answer is the new list.
    ChangeRegistration(RegistrationChange),
    /// Registers the user with the certificate they are connected with. The answer is a [`NetEvent::UserState`].
    RegisterUser(u32),
    /// Removes the comment or the avatar of somebody else.
    RemoveContent { session: u32, content: UserContent },
    /// STEP 8.1: server-side mute/deafen toggle for another user (admin action, `UserState` targeting
    /// their `session` — distinct from `SetSelfMute`/`SetSelfDeaf`, which always target `my_session`).
    SetUserMute { session: u32, change: MuteChange },
    SetUserDeaf { session: u32, deafened: bool },
    /// STEP 8.1: toggles priority-speaker status for `session` (`UserState.priority_speaker`).
    SetPrioritySpeaker { session: u32, enabled: bool },
    /// STEP 8.1: starts/stops listening to `channel_id` from the local user's own session
    /// (`UserState.listening_channel_add`/`listening_channel_remove`, always targeting `my_session` —
    /// this is "I am now listening," never something done to another user). No dedicated tree node for
    /// listened channels yet (PLAN.md's STEP 8.1 entry defers that) — just the roster channel menu's
    /// checkmark toggle.
    ToggleChannelListening { channel_id: u32, listening: bool },
    /// How loud a listened channel plays. The server keeps it and sends it with the voices of that channel, from Mumble
    /// 1.5; its answer is what the UI shows.
    SetListeningVolume { channel_id: u32, volume: f32 },
    /// STEP 8.1: a private 1:1 (or small-group, mirroring the wire format's `repeated session`) message
    /// — distinct from `SendTextMessage`, which only ever targets a channel. `html` is already-composed
    /// markup, same convention as `SendTextMessage`.
    SendPrivateMessage { sessions: Vec<u32>, html: String },
    /// STEP 8.1: a message to an arbitrary channel (not necessarily the local user's current one,
    /// unlike `SendTextMessage`) via the channel context menu, with an optional "tree" (recursive to
    /// sub-channels, `TextMessage.tree_id`) flag.
    SendChannelMessage { channel_id: u32, html: String, recursive: bool },
    /// STEP 8.1: Local Mute — silences `session`'s incoming voice for this client only, never sent to
    /// the server (no wire message exists for it; it's the same category of purely-local state as
    /// `state::Settings::local_user_prefs`, just the *real-time-audio* half of it, kept here because
    /// `drive_connection` is the single owner of the `JitterBuffer`/`Mixer` this needs to reach — see
    /// PLAN.md's STEP 8.1 entry on why this is a plain `HashSet<u32>` here, not a new `Arc<Mutex<_>>`).
    SetLocalMute { session: u32, muted: bool },
    /// Whether `session` is a friend, who may whisper even with "Whispers only from friends".
    SetFriend { session: u32, friend: bool },
    /// STEP 8.1: Local Volume — scales `session`'s incoming voice for this client only, same purely-local
    /// category as `SetLocalMute` (no wire message, `drive_connection`-owned state). `volume`'s meaningful
    /// default is `1.0`, not `0.0` — see `state::settings::LocalUserPrefs::local_volume`'s doc.
    SetLocalVolume { session: u32, volume: f32 },
    /// WP-R02 part 2 (R-D5): Force TCP mode switched in Settings, applied at once to the running
    /// connection's voice transport (librumble `TransportPolicy::set_mode`): on, voice moves to the tunnel
    /// and UDP pings stop; off, the UDP probe restarts. A no-op without a voice path.
    SetForceTcp(bool),
    /// The "Reconnect automatically" setting changed. Off, it also ends a reconnection in progress.
    SetAutoReconnect(bool),
    /// Makes the next attempt of a reconnection at once. Does nothing while connected.
    ReconnectNow,
    /// Replaces the access tokens, now and for the next connection.
    SetAccessTokens(AccessTokens),
    /// Sends what is known about the connection.
    DescribeConnection(async_channel::Sender<ConnectionReport>),
}

/// Events the network thread reports back to the UI side, meant to be read from a `cx.spawn` task on
/// the gpui executor. STEP 4 forwards the channel/user roster deltas `Connection::next_event` decodes —
/// both the initial handshake burst (replayed once right after `ServerConnected`) and every later
/// live update — plus `PermissionDenied`. STEP 5 adds `TextMessage`.
///
/// `ChannelState`/`UserState` carries no tag distinguishing "this is part of the initial burst" from
/// "this is a genuinely live update" — both come through the same variant. [`InitialSyncComplete`]
/// exists solely to give the consumer that boundary: fold every `ChannelState`/`UserState` received
/// *before* it with `Roster`'s plain (silent) `apply_*` methods, and every one received *after* it with
/// the sound-aware `apply_*_with_sounds` methods — mirroring the original client's `pSelf == nullptr`
/// guard (see `state::roster`'s module doc) without needing that null-session check on this side, since
/// `ServerConnected`'s session is already known by the time this arrives.
///
/// [`InitialSyncComplete`]: NetEvent::InitialSyncComplete
#[derive(Debug, Clone, PartialEq)]
pub enum NetEvent {
    /// `session` is the local user's own session ID (`HandshakeOutcome::session`), needed by the state
    /// layer to tell "this is me" apart from other users in the roster.
    ServerConnected { session: u32 },
    /// The connection ended, or an attempt failed. `retry_in` says when the network thread tries again on its own;
    /// `None` when it does not.
    ServerDisconnected { cause: DisconnectCause, retry_in: Option<std::time::Duration> },
    /// An attempt to get a lost connection back is running. Ends in [`Self::ServerConnected`],
    /// [`Self::ServerDisconnected`] or [`Self::CertificateUntrusted`].
    Reconnecting,
    ChannelState(ChannelState),
    ChannelRemove(ChannelRemove),
    UserState(UserState),
    UserRemove(UserRemove),
    /// The initial handshake roster burst has been fully replayed; every `ChannelState`/`UserState`
    /// from here on is a live update. See the enum doc.
    InitialSyncComplete,
    PermissionDenied(PermissionDenied),
    /// The local user's permissions in a channel: the root's once at connection, the others when asked for with
    /// [`NetworkBridge::query_permissions`] or when the server sees them change.
    PermissionsGranted { channel_id: u32, permissions: Permissions },
    /// Permissions changed on the server: everything granted before no longer counts.
    PermissionsDropped,
    /// The server's bans, asked for or after a change.
    BanList(Vec<Ban>),
    /// The rules of a channel, asked for or after a change.
    AccessRules(RulesAnswer),
    /// Registered users by number: those that the access rules name, or the one asked for by name if there is one.
    RegisteredNames(Vec<(u32, String)>),
    /// The registered users, asked for or after a change.
    RegisteredUsers(Vec<RegisteredUser>),
    /// The answer to [`NetworkBridge::request_user_stats`].
    UserStats { session: u32, stats: Box<UserStats> },
    TextMessage(TextMessage),
    /// STEP 5.7: server-wide settings (`allow_html`, message/image size limits, …), sent once early in
    /// the session (right after the initial roster burst on a real server). `librumble` now decodes
    /// the full message catalog up front (see `mumble_client::message`'s doc — this used to be missing
    /// entirely, discovered while diagnosing a reported "images from other clients never show up" bug:
    /// the original client's own image-paste path silently refuses to send anything at all when
    /// `allow_html` is false, `mumble/src/mumble/CustomElements.cpp`'s `sendImagesFromMimeData` —
    /// invisible to any receiver, `rumble` included, with no way to tell the difference from a receive
    /// bug without this).
    ServerConfig(ServerConfig),
    /// STEP 6b: the voice path couldn't start for this connection (no `CryptSetup` in the handshake,
    /// UDP bind failure, an Opus encoder build failure). Non-fatal — the text/roster connection is
    /// unaffected; surfaced as a chat system message the same way `ServerDisconnected`'s `reason` and
    /// `PermissionDenied` already are.
    VoiceUnavailable { reason: String },
    /// WP-R02 part 2: how this connection's voice is sent changed (librumble's transport policy, in
    /// rumble's own types). Sent when the voice path starts, on every automatic fallback and return
    /// (`transition: Some`), on every Force TCP change, and when UDP is first confirmed both ways (for the
    /// tooltip). `server` is the per-server memory key ([`server_key`]); the UI applies
    /// `transition`'s [`TransportTransition::memory_update`] to it.
    VoiceTransportChanged { server: String, state: VoiceTransportState, transition: Option<TransportTransition> },
    /// Who is currently transmitting — folded into `state::Roster::apply_talking` so the roster can
    /// highlight speakers (and the basis for STEP 7's Talking UI). For the local user, fired from
    /// `VoicePath::is_transmitting`'s own edge (STEP 6c: previously fired straight from the raw PTT
    /// key edge — wrong once `TransmitMode::Voice`/`Continuous` exist, since actual transmission no
    /// longer always matches the key state); for everyone else, from the jitter buffer's own
    /// talk-spurt boundaries (`JitterBuffer::take_talking_changes` — first frame in, or a
    /// terminator/timeout out). Sent again when somebody goes on in another way, `None` when they end.
    TalkingChanged { session: u32, talking: Option<HeardAs> },
    /// Bugfix (user-reported: "connecting to a server never shows its welcome message"): the server's
    /// welcome text, from whichever of `ServerSync.welcome_text` (handshake, `HandshakeOutcome` —
    /// already decoded by `librumble`, just never read by `rumble`) or `ServerConfig.welcome_text`
    /// (may arrive instead/again shortly after, same as the original client's own `MainWindow::
    /// msgServerSync`/`msgServerConfig`, both of which log it if present) actually carries a non-empty
    /// value first. Admins often put rich HTML in this field, so `main.rs` sanitizes it the same way an
    /// incoming chat message is, rather than showing raw tags.
    WelcomeText(String),
    /// The server lets a user take less than the voice settings ask for (`limit`, bits per second), so voice is sent
    /// at `bitrate`. Sent once for each change.
    VoiceLimited { limit: u32, bitrate: u32 },
    /// STEP 8.3, rule of STEP 9.10 (`net::trust_store`'s module doc): the TLS verifier refused the
    /// server's certificate — a server without a pin (`previous_pin: None`) whose certificate does not
    /// validate for its name, or a pinned server that presented another certificate (`Some`). Mirrors the original client's own reaction, verified against
    /// source (`ServerHandler::setSslErrors`/`MainWindow::serverDisconnected`,
    /// `ServerHandler.cpp:550-593`/`MainWindow.cpp:3709-3761`): the connection attempt has *already*
    /// failed by the time this fires (no handshake proceeds past this check) — this is a fail-fast +
    /// reconnect-after-accept design, not a paused-in-place handshake, matching the original's own
    /// shape (it doesn't resume the stalled handshake either, it reconnects via `on_Reconnect_timeout`
    /// after `Database::setDigest`). `retry` is this exact attempt's `ConnectParams` (its own `host`/
    /// `port` fields are this event's `host`/`port` too — not repeated as separate fields here), handed
    /// back unchanged so accepting can re-`connect` with them (via `NetCommand::
    /// AcceptCertificateAndConnect`) without the UI needing to separately remember what was tried.
    CertificateUntrusted {
        /// Raw DER bytes of the presented leaf certificate — not just its digest, so the trust prompt
        /// can parse and show Subject/Issuer/validity/SAN details (`ui::cert_trust`'s "Certificate
        /// details" section), mirroring the original's own `ViewCert`.
        presented_cert_der: Vec<u8>,
        /// The SHA-256 pin of the presented leaf, the one Accept stores.
        presented_pin: CertificatePin,
        /// The pin read from the store before connecting, `None` for a server without one.
        previous_pin: Option<CertificatePin>,
        /// Why the certificate did not validate; `None` for a pinned server (only the pin was checked:
        /// "Certificate changed" says it).
        reason: Option<UntrustedReason>,
        /// For a pinned server: the new leaf validates for the host name on its own (WP-R03 §1.7.3). The
        /// prompt then says so, and Accept removes the pin instead of storing a new one.
        presented_is_valid: bool,
        retry: ConnectParams,
    },
}

/// Why a certificate failed verification (WP-R03 §1.7.3, review R3-05), mapped from rustls's
/// `CertificateError` with the variants rustls 0.23 produces; `ui::cert_trust` turns it into a sentence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UntrustedReason {
    /// Not signed by a trusted authority (`UnknownIssuer`), e.g. self-signed.
    UnknownIssuer,
    /// `Expired`, `ExpiredContext`.
    Expired,
    /// `NotValidYet`, `NotValidYetContext`.
    NotValidYet,
    /// `NotValidForName`, `NotValidForNameContext`: `name` is the name checked (the host as typed).
    NotValidForName { name: String },
    /// `InvalidPurpose`, `InvalidPurposeContext`: not a server certificate.
    NotForServers,
    /// `Revoked`.
    Revoked,
    /// No root certificates at all (`net::root_store`), so nothing could be verified.
    NoTrustedAuthorities,
    /// Any other error; `detail` is rustls's technical text, shown only in the details.
    Unverifiable { detail: String },
}

/// The reason of a refusal: from the PKIX error when there was one (a server without a pin); the
/// no-roots case when the refuse-all config ran; `None` for a pinned server (only the pin was checked).
fn untrusted_reason(
    pkix: Option<&rustls::Error>,
    pinned: bool,
    have_roots: bool,
    host: &str,
) -> Option<UntrustedReason> {
    use rustls::CertificateError as E;
    let Some(error) = pkix else {
        return (!pinned && !have_roots).then_some(UntrustedReason::NoTrustedAuthorities);
    };
    let rustls::Error::InvalidCertificate(certificate_error) = error else {
        return Some(UntrustedReason::Unverifiable {
            detail: error.to_string(),
        });
    };
    Some(match certificate_error {
        E::UnknownIssuer => UntrustedReason::UnknownIssuer,
        E::Expired | E::ExpiredContext { .. } => UntrustedReason::Expired,
        E::NotValidYet | E::NotValidYetContext { .. } => UntrustedReason::NotValidYet,
        E::NotValidForNameContext { expected, .. } => UntrustedReason::NotValidForName {
            name: expected.to_str().into_owned(),
        },
        E::NotValidForName => UntrustedReason::NotValidForName {
            name: host.to_string(),
        },
        E::InvalidPurpose | E::InvalidPurposeContext { .. } => UntrustedReason::NotForServers,
        E::Revoked => UntrustedReason::Revoked,
        other => UntrustedReason::Unverifiable {
            detail: rustls::Error::InvalidCertificate(other.clone()).to_string(),
        },
    })
}

/// Whether `chain` (leaf first) validates against `roots` for `host`, now, with rustls's own verifier: the
/// classification of a pinned server after a successful connection, and `presented_is_valid` on a refusal
/// (WP-R03 §1.7.3 step 4). `false` for an empty chain, a host that is no server name, or a builder error.
fn chain_validates(
    roots: &Arc<RootCertStore>,
    chain: &[CertificateDer<'static>],
    host: &str,
) -> bool {
    let Some((leaf, intermediates)) = chain.split_first() else {
        return false;
    };
    let Ok(server_name) = ServerName::try_from(host.to_string()) else {
        return false;
    };
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let Ok(verifier) =
        WebPkiServerVerifier::builder_with_provider(Arc::clone(roots), provider).build()
    else {
        return false;
    };
    verifier
        .verify_server_cert(leaf, intermediates, &server_name, &[], UnixTime::now())
        .is_ok()
}

/// What Accept in the certificate prompt does (WP-R03 §1.7.3). Nothing is written when the user accepts: the
/// decision travels with the next attempt, which uses it in memory, and the store changes only once that
/// attempt's TLS handshake has completed, so the server has proven the key of the certificate (review of
/// STEP 9.10, finding 1: the refused certificate is only bytes the peer sent, since rustls verifies the
/// certificate before the handshake signature). Each decision carries the pin the prompt showed as stored, and
/// the store changes only if that is still the stored one (compare-and-set, finding 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TrustDecision {
    /// Trust exactly `pin` for the server from now on: the next attempt accepts only that certificate and stores
    /// its pin after the handshake. `previous` is the pin the prompt showed as stored (`None` at first use).
    StorePin {
        pin: CertificatePin,
        previous: Option<CertificatePin>,
    },
    /// A pinned server's new certificate appeared to be publicly valid: the next attempt accepts the old pin or a
    /// chain that validates, and the pin `previous` is removed only if the chain the server proved validates.
    RemovePin { previous: CertificatePin },
}

impl TrustDecision {
    /// The pin the prompt showed as stored.
    fn previous(&self) -> Option<&CertificatePin> {
        match self {
            TrustDecision::StorePin { previous, .. } => previous.as_ref(),
            TrustDecision::RemovePin { previous } => Some(previous),
        }
    }
}

/// Where a connection attempt reads its pins and its roots (WP-R03 §1.7.3, review R3-03): `run_connection`
/// passes the per-user store and the process's roots; tests pass a temporary store and a test CA. `pending` is
/// the user's decision when this attempt follows an Accept.
struct TrustInputs {
    store: TrustStoreLocation,
    roots: Option<Arc<RootCertStore>>,
    pending: Option<TrustDecision>,
}

/// The message when the stored pin changed between the prompt and the attempt that applies its decision.
fn stale_decision_reason(host: &str, port: u16) -> String {
    format!(
        "The trusted certificate of {host}:{port} changed while the certificate prompt was open, so nothing was saved. Connect again to review the certificate."
    )
}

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
}

/// Bundles the two live audio-thread handles every connection-level function below needs — both always
/// sourced together from the same `audio::AudioController` (`main.rs`'s construction, `NetworkBridge::
/// spawn`'s own parameters) and passed downward unchanged from there. Grouped into one value purely to
/// keep this module's already-long connection-setup parameter lists (`NetworkBridge::spawn`'s own doc:
/// `ConnectParams`-> `command_loop` -> `run_connection` -> `drive_connection` -> `VoicePath::start`) from
/// growing past clippy's `too_many_arguments` limit now that STEP 7.2's VU-meter plumbing adds
/// `level_stats` alongside `endpoints` — not a speculative abstraction, a direct response to that limit.
/// `Clone` is cheap: an `Option<Arc<_>>` and an `Arc<_>`, never a deep copy.
#[derive(Clone)]
struct AudioHandles {
    endpoints: Option<std::sync::Arc<std::sync::Mutex<crate::audio::VoiceEndpoints>>>,
    level_stats: std::sync::Arc<crate::audio::meter::LevelStats>,
    output: OutputVolume,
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
        // everywhere" precedent already used for `voice_endpoints`/`mixer` elsewhere in this module.
        let output = OutputVolume::default();
        let audio = AudioHandles { endpoints: voice_endpoints, level_stats: level_stats.unwrap_or_default(), output: output.clone() };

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

    /// STEP 7.1: applies new voice/DSP settings immediately. Sends to *both* command channels — see
    /// `NetCommand::UpdateVoiceOptions`'s doc for why one send can't reach both consumers: `command_loop`
    /// remembers `options` for the next connection, and (if a connection is active right now) its
    /// `VoicePath` picks it up on this same tick via `ConnectionCommand::UpdateVoiceOptions`.
    pub fn set_voice_options(&self, options: VoiceOptions) {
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

    /// STEP 8.1: starts/stops listening to `channel_id` from the local user's own session.
    /// See [`ConnectionCommand::SetListeningVolume`].
    pub fn set_listening_volume(&self, channel_id: u32, volume: f32) {
        let _ = self.connection_commands.try_send(ConnectionCommand::SetListeningVolume { channel_id, volume });
    }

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

/// Translates the live `VoiceOptions` into the `audio::`-only primitives `audio::loopback::
/// LoopbackController` needs (STEP 7.6, Bug 4 fix) — the one place that's allowed to know about both
/// `net::voice::TransmitMode` and `audio::loopback::LoopbackDspOptions`, since `audio::loopback` itself
/// stays deliberately free of any `net::` dependency (see that module's own doc).
fn loopback_dsp_options(voice_options: &VoiceOptions) -> LoopbackDspOptions {
    LoopbackDspOptions {
        aec_enabled: voice_options.aec_enabled,
        ns_level: voice_options.ns_level,
        agc_enabled: voice_options.agc_enabled,
        agc_max_gain_db: voice_options.agc_max_gain_db,
        voice_activation_enabled: matches!(voice_options.transmit_mode, TransmitMode::Voice),
    }
}

/// Runs on the dedicated Tokio runtime for the bridge's whole lifetime: processes one command at a
/// time, running at most one connection task concurrently. Starting a new `Connect` while one is
/// already active aborts the previous task without emitting a `ServerDisconnected` for it — `ui::
/// server_list` (STEP 8) always disconnects explicitly before connecting elsewhere, so this edge case
/// stays simple rather than needing its own event. Drains any `ConnectionCommand`s left over from a
/// previous connection before starting the new one, so e.g. a stale `MoveToChannel` from a just-aborted
/// connection can't leak into the next one.
///
/// STEP 7.2: also owns the self-loopback ("echo test") pump — deliberately here, not inside
/// `drive_connection`, since this function (unlike that one) runs for the app's whole lifetime
/// regardless of connection state and already holds `voice_endpoints`, the one thing
/// `audio::loopback::LoopbackController` needs. `loopback` is built lazily the first time it's needed
/// and dropped once loopback is disabled again — see `LoopbackController::new`'s doc for why that
/// rebuild is cheap.
async fn command_loop(
    commands: async_channel::Receiver<NetCommand>,
    events: async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
    mut voice_options: VoiceOptions,
) {
    let mut active: Option<tokio::task::JoinHandle<()>> = None;
    let mut loopback_options = LoopbackOptions::default();
    let mut loopback: Option<LoopbackController> = None;

    // Same cadence as `drive_connection`'s own `voice_pump_timer` — the loopback path is meant to
    // behave like an ordinary voice connection's pump tick, just without a connection.
    let mut loopback_pump_timer = tokio::time::interval(std::time::Duration::from_millis(crate::audio::FRAME_MS));
    loopback_pump_timer.tick().await;

    loop {
        tokio::select! {
            // The end of the connection first: `Disconnect` then finds a task only while there is something to end.
            biased;
            end = async { active.as_mut().expect("polled only while there is a task").await }, if active.is_some() => {
                active = None;
                if let Some(event) = unannounced_end(end) {
                    let _ = events.send(event).await;
                }
            }
            command = commands.recv() => {
                let Ok(command) = command else { break };
                match command {
                    NetCommand::Connect { params, choices } => {
                        let carried = first_choices(&params, voice_options, choices);
                        active = Some(spawn_connection((params, carried, None), active.take(), &connection_commands, events.clone(), audio.clone()));
                    }
                    NetCommand::AcceptCertificateAndConnect { decision, params, choices } => {
                        // Not persisted here: the attempt applies the decision in memory and saves it only
                        // after its TLS handshake has proven the server's key (see `TrustDecision`).
                        let carried = first_choices(&params, voice_options, choices);
                        let connection = (params, carried, Some(decision));
                        active = Some(spawn_connection(connection, active.take(), &connection_commands, events.clone(), audio.clone()));
                    }
                    NetCommand::Disconnect => {
                        if let Some(handle) = active.take() {
                            handle.abort();
                            let _ = events.send(NetEvent::ServerDisconnected { cause: DisconnectCause::ByUser, retry_in: None }).await;
                        }
                    }
                    // STEP 7.1: only remembered here, for whatever connection starts *next* — reaching
                    // the currently active one (if any) is `ConnectionCommand::UpdateVoiceOptions`'s
                    // job, sent separately by `NetworkBridge::set_voice_options` (this plain owned
                    // local has no sender into that other channel to relay it itself, see
                    // `NetCommand::UpdateVoiceOptions`'s doc).
                    NetCommand::UpdateVoiceOptions(options) => {
                        voice_options = options;
                        if let Some(controller) = loopback.as_mut() {
                            controller.update_dsp(loopback_dsp_options(&options));
                        }
                    }
                    NetCommand::WatchServers { servers, answers } => {
                        for server in servers {
                            tokio::spawn(server_watch::watch(server, answers.clone()));
                        }
                    }
                    NetCommand::SetLoopbackOptions(options) => {
                        if options.enabled && !loopback_options.enabled {
                            // Nobody waited for the timer until now: the ticks it missed must not come all at once.
                            loopback_pump_timer.reset();
                        }
                        loopback_options = options;
                        if !options.enabled {
                            loopback = None;
                        }
                        if let Some(endpoints) = audio.endpoints.as_ref() {
                            let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if guard.echo_test && !options.enabled {
                                // Said to the echo test, not to the server.
                                let channels = guard.capture_channels;
                                crate::audio::capture::discard_buffered(&mut guard.capture, channels);
                            }
                            guard.echo_test = options.enabled;
                        }
                    }
                }
            }
            _ = loopback_pump_timer.tick(), if loopback_options.enabled && audio.endpoints.is_some() => {
                let endpoints = audio.endpoints.as_ref().unwrap();
                let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                let playback_channels = guard.playback_channels;
                let capture_channels = guard.capture_channels;
                let controller = loopback.get_or_insert_with(|| {
                    LoopbackController::new(capture_channels, playback_channels, loopback_dsp_options(&voice_options), audio.level_stats.clone())
                });
                let crate::audio::VoiceEndpoints { capture, playback, .. } = &mut *guard;
                controller.tick(capture, playback, loopback_options, audio.output.value(), Instant::now());
            }
        }
    }
}

/// What the interface must hear about a connection task that ended: nothing, unless a panic kept the task from telling. It
/// is not started again by itself: its state is lost, and the same data from the server would probably end it the same way.
fn unannounced_end(end: Result<(), tokio::task::JoinError>) -> Option<NetEvent> {
    let error = end.err().filter(tokio::task::JoinError::is_panic)?;
    tracing::error!("the connection task panicked: {error}");
    let cause = DisconnectCause::LocalProblem("The connection ended because of an internal error.".to_string());
    Some(NetEvent::ServerDisconnected { cause, retry_in: None })
}

/// What the first connection to a server starts with: the current voice options, the stamped choices, and the
/// server's remembered UDP mark with its memory key.
fn first_choices(params: &ConnectParams, options: VoiceOptions, choices: StartChoices) -> Carried {
    let StartChoices { self_audio, force_tcp, auto_reconnect, held } = choices;
    let transport = TransportStart { server: params.server_key(), force_tcp, udp_known_broken: params.udp_known_broken };
    Carried { options, self_audio, transport, auto_reconnect, channel: None, listened: Vec::new(), tokens: params.tokens.clone(), encryption: None, held }
}

/// Aborts whichever connection task `previous` names (if any) and its stale `ConnectionCommand`
/// backlog, then spawns a fresh one — the shared shape `NetCommand::Connect` and
/// `AcceptCertificateAndConnect` both need, factored out since it's identical either way.
fn spawn_connection(
    (params, carried, pending): (ConnectParams, Carried, Option<TrustDecision>),
    previous: Option<tokio::task::JoinHandle<()>>,
    connection_commands: &async_channel::Receiver<ConnectionCommand>,
    events: async_channel::Sender<NetEvent>,
    audio: AudioHandles,
) -> tokio::task::JoinHandle<()> {
    if let Some(handle) = previous {
        handle.abort();
    }
    while connection_commands.try_recv().is_ok() {}
    // Upstream PR #7342: every log line of this connection (setup, voice, disconnect) carries the
    // server it targets and, once TCP connects, the peer address actually reached (`run_connection`
    // records it). A `warn` span so the fields are there under the default `warn` filter too.
    let span = tracing::warn_span!("connection", server = %format!("{}:{}", params.host, params.port), peer = tracing::field::Empty);
    tokio::task::spawn(
        run_connection(params, carried, pending, events, connection_commands.clone(), audio).instrument(span),
    )
}

/// The disconnect reason shown when a stage of establishing the connection runs out of time, naming
/// the stage that hung. Text unchanged since STEP 9.2; the stage names are `ConnectStage`'s `Display`
/// ("host name resolution", "TCP connect", "TLS handshake", "Mumble handshake").
fn connect_timeout_reason(host: &str, port: u16, stage: &str, timeout: std::time::Duration) -> String {
    format!("Connection to {host}:{port} timed out ({stage}, no answer within {} s).", timeout.as_secs())
}

/// Curates a failure of `connect::connect_host` or `Connection::establish` into a message for the chat
/// log. A timeout names its stage and the time that stage had: `overall` (rumble's "connected or failed
/// within 30 s" promise) when the overall deadline ended it, otherwise the stage's own bound (25 s for a
/// Mumble handshake that started early enough). The other texts are the ones rumble showed before
/// librumble owned these steps (STEP 9.2), plus the two resolution failures, which tokio used to report
/// as a "TCP connect" failure.
fn describe_connect_error(host: &str, port: u16, error: &ConnectError, overall: std::time::Duration) -> String {
    match error {
        ConnectError::TimedOut { stage, after, overall: by_deadline } => {
            connect_timeout_reason(host, port, &stage.to_string(), if *by_deadline { overall } else { *after })
        }
        ConnectError::Resolve(e) => format!("Could not resolve {host}: {e}"),
        ConnectError::NoAddress => format!("Could not resolve {host}: no address found."),
        ConnectError::InvalidServerName(_) => format!("invalid server hostname {host:?}"),
        ConnectError::Tcp(e) => format!("TCP connect to {host}:{port} failed: {e}"),
        ConnectError::Tls(e) => format!("TLS handshake failed: {e}"),
        ConnectError::Handshake(e) => describe_handshake_error(e),
        // `ConnectError` is `#[non_exhaustive]`: a future variant still gets a readable text.
        other => other.to_string(),
    }
}

/// Connects, and connects again if the connection drops ([`keep_connected`]). Ends when it gives up; a user's
/// Disconnect, or a new connection, aborts it.
async fn run_connection(
    params: ConnectParams,
    carried: Carried,
    mut pending: Option<TrustDecision>,
    events: async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
) {
    let (params, events, commands) = (&params, &events, &connection_commands);
    keep_connected(carried, events, commands, |mut carried| {
        // A decision about the certificate belongs to the first attempt, which stores it.
        let pending = pending.take();
        let audio = audio.clone();
        async move {
            let attempt = connect_once(params, &mut carried, pending, events, commands.clone(), audio).await;
            (carried, attempt)
        }
    })
    .await;
}

/// Connects over TCP+TLS and runs the handshake — the one part of this module that talks to a real
/// socket and therefore is only partly covered by `cargo test` (the timeout path is; see
/// `drive_connection`'s tests for the rest). Mirrors `mumble-client`'s own `live_compat` example.
async fn connect_once(
    params: &ConnectParams,
    carried: &mut Carried,
    pending: Option<TrustDecision>,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
) -> Attempt {
    // 30 s, the original client's `Settings::iConnectionTimeoutDurationMsec` default, used here as one
    // overall deadline (STEP 9.2's promise), see `run_connection_with_deadline`.
    // STEP 9.10: the real per-user pin store and the operating system's roots (loaded once per process).
    let trust = TrustInputs {
        store: TrustStoreLocation::per_user(),
        roots: root_store::process_roots().await,
        pending,
    };
    connect_once_with_deadline(params, carried, trust, events, connection_commands, audio, connect::CONNECT_TIMEOUT).await
}

/// [`connect_once`] with the overall connect deadline as a parameter, so a test can use a short one.
///
/// The time rules are librumble's (WP-L03): `connect_host` gives each resolved address 30 s for TCP
/// connect plus TLS handshake (upstream's connect timer covers both) and moves on to the next address
/// after a TCP error or a timeout; `Connection::establish` bounds the Mumble handshake to 25 s (the time
/// in which upstream's ping rule gives up on a server that never completes it). On top of those,
/// `Timeouts::deadline` keeps rumble's user-visible promise: connected or failed within `overall` of the
/// start, whatever the number of addresses, with the stage that was running named in the message.
///
/// The server certificate (STEP 9.10, WP-R03 §1.7.3) is checked inside the TLS handshake by the verifier
/// [`client_cert_tls::server_trust_config`] installs from the pins of `trust.store` and `trust.roots`: a
/// refusal becomes `NetEvent::CertificateUntrusted` before any Mumble message (no password sent) and before
/// the client certificate is presented.
async fn connect_once_with_deadline(
    params: &ConnectParams,
    carried: &mut Carried,
    trust: TrustInputs,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    audio: AudioHandles,
    overall: std::time::Duration,
) -> Attempt {
    let timeouts = Timeouts::default().with_deadline(tokio::time::Instant::now() + overall);
    let failed = |error: ConnectError| {
        let text = describe_connect_error(&params.host, params.port, &error, overall);
        tracing::warn!("{text}");
        Attempt::Failed(match error {
            ConnectError::Handshake(HandshakeError::Rejected(reject)) => {
                DisconnectCause::Refused { kind: reject.kind, text, retry: Box::new(params.clone()) }
            }
            ConnectError::InvalidServerName(_) => DisconnectCause::LocalProblem(text),
            _ => DisconnectCause::Unreachable(text),
        })
    };

    tracing::debug!(
        "connecting to {}:{} as {:?}{}",
        params.host,
        params.port,
        params.username,
        if params.identity.is_some() { " with a client certificate" } else { " anonymously" }
    );

    // Step 1 (WP-R03 §1.7.3): the pins, before any connection. Review M4: fail closed; a store that cannot
    // be read is never treated as empty, which would show a changed certificate as "first time seen".
    let failure = |reason: String| {
        tracing::warn!("{reason}");
        Attempt::Failed(DisconnectCause::LocalProblem(reason))
    };
    let pins = match trust.store.open() {
        Ok(store) => store.pins_for(&params.host, params.port),
        Err(e) => {
            return failure(e.to_string());
        }
    };
    if let Some(decision) = &trust.pending {
        if decision.previous() != pins.first() {
            return failure(stale_decision_reason(&params.host, params.port));
        }
    }

    // Step 2: exactly one verifier (pins; "publicly valid"; or refuse all when there are no roots), and the
    // identity as a TLS client certificate (STEP 3). After an Accept, the decision's verifier, in memory only.
    // Built before any connection, so an unusable key or root store fails without costing one of the server's
    // connection attempts.
    let identity = params.identity.as_ref();
    let config = match (&trust.pending, &trust.roots) {
        (Some(TrustDecision::StorePin { pin, .. }), _) => {
            client_cert_tls::server_trust_config(identity, vec![pin.clone()], None)
        }
        (Some(TrustDecision::RemovePin { previous }), Some(roots)) => {
            client_cert_tls::pins_or_valid_config(
                identity,
                vec![previous.clone()],
                Arc::clone(roots),
            )
        }
        (Some(TrustDecision::RemovePin { .. }), None) | (None, _) => {
            client_cert_tls::server_trust_config(identity, pins.clone(), trust.roots.clone())
        }
    };
    let tls_config = match config {
        Ok(config) => Arc::new(config),
        Err(e) => {
            return failure(e.to_string());
        }
    };

    // Step 3. `peer` is the exact address the TCP connection reached — the voice UDP socket must use this
    // one, not a fresh resolution of `params.host` (see `VoiceSetup`'s doc).
    let (stream, peer) =
        match connect::connect_host(&params.host, params.port, tls_config, &timeouts).await {
            Ok(connected) => connected,
            Err(e) => {
                let Some(mismatch) = e.pin_mismatch() else { return failed(e) };
                let _ = events.send(untrusted_event(mismatch, pins, trust.roots.as_ref(), params.clone())).await;
                return Attempt::AwaitingTrust;
            }
        };
    tracing::Span::current().record("peer", tracing::field::display(peer));

    // The handshake has completed: the server holds the key of the certificate it presented. Only now does
    // an accepted pin reach the store, and only if the stored pin is still the one the prompt showed.
    let mut stored = pins.first().cloned();
    if let Some(TrustDecision::StorePin { pin, previous }) = &trust.pending {
        let saved = trust.store.open().and_then(|mut store| {
            store.set_pin_if(&params.host, params.port, previous.as_ref(), Some(pin))
        });
        match saved {
            Ok(true) => stored = Some(pin.clone()),
            Ok(false) => {
                return failure(stale_decision_reason(&params.host, params.port));
            }
            // Review M4: a pin that cannot be saved would ask again on every reconnect, forever.
            Err(e) => {
                return failure(e.to_string());
            }
        }
    }

    // Step 4: a pinned server whose proven chain validates needs no pin any more (D-2 (E)); this is also how a
    // `RemovePin` decision takes effect. A failure to save the removal keeps the pin (strict is the safe side).
    if let (Some(pin), Some(roots)) = (stored.as_ref(), trust.roots.as_ref()) {
        let chain = tls::peer_certificates(&stream).unwrap_or_default();
        if chain_validates(roots, chain, &params.host) {
            let removed = trust
                .store
                .open()
                .and_then(|mut store| store.set_pin_if(&params.host, params.port, Some(pin), None));
            match removed {
                Ok(true) => tracing::info!(
                    "the certificate of {}:{} now validates; its pin was removed",
                    params.host,
                    params.port
                ),
                Ok(false) => tracing::warn!(
                    "the certificate of {}:{} now validates, but its pin changed meanwhile and was left alone",
                    params.host,
                    params.port
                ),
                Err(e) => tracing::warn!(
                    "the certificate of {}:{} now validates, but its pin could not be removed: {e}",
                    params.host,
                    params.port
                ),
            }
        }
    }
    tracing::debug!("TLS established with a trusted certificate, starting Mumble handshake");

    let client_info = handshake::ClientInfo {
        release: format!("rumble/{}", env!("CARGO_PKG_VERSION")),
        os: std::env::consts::OS.to_string(),
        os_version: std::env::consts::ARCH.to_string(),
        ..Default::default()
    };
    let mut credentials = handshake::Credentials::new(params.username.clone()).with_tokens(carried.tokens.as_slice().iter().cloned());
    if let Some(password) = params.password.clone() {
        credentials = credentials.with_password(password);
    }

    carried.encryption = Encryption::of(stream.get_ref().1);
    let established = Connection::establish(stream, &client_info, &credentials, ConnectionOptions::default(), &timeouts).await;
    let (mut connection, outcome) = match established {
        Ok(result) => result,
        Err(e) => return failed(e.into()),
    };
    tracing::debug!("handshake complete, session {}", outcome.session);

    let logged_in_with = carried.tokens.clone();
    carried.remember_waiting(&connection_commands);
    if carried.tokens != logged_in_with {
        // A failed send also ends the connection just below, which reports it.
        if let Err(e) = connection.send_access_tokens(carried.tokens.as_slice()).await {
            tracing::warn!("failed to send the changed access tokens: {e}");
        }
    }

    let voice_setup = VoiceSetup { peer };
    let connected_at = ClockInstant::now();
    let cause = drive_connection(connection, outcome, events, connection_commands, Some(voice_setup), carried, audio).await;
    Attempt::Ended { cause, uptime: connected_at.elapsed() }
}

/// The prompt event of a refusal inside the TLS handshake (WP-R03 §1.7.3 step 3). `pins` are the ones read
/// before connecting (never `mismatch.expected()`, which is empty when there are no roots).
fn untrusted_event(
    mismatch: &CertificatePinMismatch,
    pins: Vec<CertificatePin>,
    roots: Option<&Arc<RootCertStore>>,
    retry: ConnectParams,
) -> NetEvent {
    let pinned = !pins.is_empty();
    let reason = untrusted_reason(mismatch.pkix_error(), pinned, roots.is_some(), &retry.host);
    let presented = mismatch.presented_certificate();
    // The refusal carries only the leaf: true only for a leaf issued directly under a root. A public leaf
    // with intermediates gets `false`; its pin is then stored and removed by step 4 at the next connection.
    let presented_is_valid = pinned
        && roots.is_some_and(|roots| {
            chain_validates(roots, std::slice::from_ref(presented), &retry.host)
        });
    tracing::warn!(
        host = %retry.host, port = retry.port,
        "server certificate refused ({}{})",
        if pinned { "different from the pinned one" } else { "does not validate" },
        if presented_is_valid { ", the new one is publicly valid" } else { "" }
    );
    NetEvent::CertificateUntrusted {
        presented_cert_der: presented.to_vec(),
        presented_pin: mismatch.presented_pin(PinAlgorithm::Sha256),
        previous_pin: pins.into_iter().next(),
        reason,
        presented_is_valid,
        retry,
    }
}

/// Curates a handshake failure into a message fit for the chat log — mirrors `MainWindow::msgReject`'s
/// `switch` (`mumble/src/mumble/Messages.cpp`) for the reject types it special-cases (wrong password,
/// invalid/taken username, unverifiable account); every other case — a `Reject` type the original
/// doesn't special-case either, or a non-`Reject` framing/decode failure — falls back to the reject's own
/// `reason` field or the error's own `Display`, same as the original's `default:` branch falling back to
/// `msg.reason()`.
///
/// **The bug this exists to fix**: before this, a wrong password (or any other handshake rejection)
/// wasn't shown to the user *at all* — `main.rs`'s `NetEvent::ServerDisconnected` handling discarded
/// `reason` entirely (`{ .. }`), and even the string this produces was a bare Rust-`Debug`-formatted
/// `Reject { type: Some(WrongServerPw), reason: Some("...") }` blob, not something a user reading it
/// would recognize as "wrong password". Diagnosed by reading `HandshakeError`'s `Display` impl and
/// `Connection::from_stream`'s error propagation directly (`librumble/crates/mumble-client/src/
/// handshake.rs`) rather than guessing from the symptom alone.
fn describe_handshake_error(error: &HandshakeError) -> String {
    let HandshakeError::Rejected(reject) = error else {
        return error.to_string();
    };
    let reason = match reject.kind {
        RejectKind::InvalidUsername => {
            "According to the server's configuration, your username is considered invalid.".to_string()
        }
        RejectKind::UsernameInUse => "Username in use.".to_string(),
        RejectKind::WrongUserPassword => "Wrong certificate or password.".to_string(),
        RejectKind::WrongServerPassword => "Wrong password.".to_string(),
        RejectKind::AuthenticatorFail => {
            "Your account information can not be verified currently. Please try again later.".to_string()
        }
        _ => reject.reason.clone().unwrap_or_else(|| "Connection rejected by the server.".to_string()),
    };
    format!("Server connection rejected: {reason}")
}

/// Reports the connection as established, replays the handshake's initial channel/user roster burst
/// (§6.1 point 3 — `HandshakeOutcome::channel_states`/`user_states`), then loops on the ongoing event
/// stream (periodic keepalive `Ping`, `Connection::next_event`, and incoming `ConnectionCommand`s) until
/// the server closes the connection, an error occurs, or the task is aborted by a `Disconnect` command.
/// Generic over the transport so it's testable with `tokio::io::duplex` instead of a real socket, unlike
/// `run_connection`'s TCP+TLS setup.
async fn drive_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut connection: Connection<S>,
    mut outcome: HandshakeOutcome,
    events: &async_channel::Sender<NetEvent>,
    connection_commands: async_channel::Receiver<ConnectionCommand>,
    voice_setup: Option<VoiceSetup>,
    carried: &mut Carried,
    audio: AudioHandles,
) -> DisconnectCause {
    let Carried { options: voice_options, self_audio, transport: transport_start, held, .. } = carried.clone();
    // STEP 9.21: where the previous connection to this server left the user, if this one replaces it.
    let return_to = carried.channel.take();
    let listen_to = std::mem::take(&mut carried.listened);
    let mut own_channels = OwnChannels::default();
    // Set by a kick or ban, which the server follows by closing the connection.
    let mut removed: Option<DisconnectCause> = None;
    let mut ban_questions = BanQuestions::default();
    let mut rules_questions = RulesQuestions::default();
    let my_session = outcome.session;
    let mut server_facts = ServerFacts::new(outcome.server_version.as_ref(), outcome.max_bandwidth);
    let peer = voice_setup.as_ref().map(|setup| setup.peer);
    let (mut tcp_latency, mut udp_latency) = (Latency::default(), Latency::default());
    // The server's count of the voice packets that reached it.
    let mut received_by_server = PacketCount::default();
    let _ = events.send(NetEvent::ServerConnected { session: my_session }).await;
    // Bugfix: `HandshakeOutcome::welcome_text` was already decoded by `librumble` (`ServerSync.
    // welcome_text`) but never read — see `NetEvent::WelcomeText`'s doc.
    if let Some(welcome_text) = outcome.welcome_text.as_deref().filter(|text| !text.is_empty()) {
        let _ = events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
    }

    // A `uint64` here only: every permission fits in the 32 bits `PermissionQuery` uses.
    if let Some(bits) = outcome.permissions {
        let permissions = Permissions::from_bits((bits & u64::from(u32::MAX)) as u32);
        let _ = events.send(NetEvent::PermissionsGranted { channel_id: 0, permissions }).await;
    }

    // STEP 6b: built from `&outcome` before the roster-burst replay below moves `outcome.channel_states`/
    // `user_states` out by value. `voice_setup` is `None` for every `tokio::io::duplex`-based test
    // below and whenever `run_connection` didn't ask for voice at all — `udp_socket`/`voice_path` then
    // stay `None` for the connection's whole lifetime, and every `select!` branch below that touches
    // them is gated on `.is_some()` so it's simply never polled (`tokio::select!`'s `if` guard), not
    // merely a no-op.
    // STEP 7.5: the capture ring's channel count (`1` mono, `2` stereo — real or duplicated-from-mono,
    // see `audio::capture::CaptureChannels`'s doc) is a stream-level fact read once here, the same way
    // `playback_channels` is read just below for `Mixer` — `1` when there's no audio device at all
    // (`voice_path` still starts in that case; it just never gets fed any real capture, same as before
    // this STEP), never a `VoiceOptions` field (see `VoicePath::update_options`'s doc for why).
    let capture_channels = audio
        .endpoints
        .as_ref()
        .map(|endpoints| endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner).capture_channels)
        .unwrap_or(1);
    // STEP 9.9 (WP-R03 D-7): the handshake's `CryptSetup` carries the voice key and nonces. It is taken
    // out of `outcome` into a local that lends it to `VoicePath::start` and is dropped (and the copy
    // zeroed) at the end of this block, on every path: started, failed, or no voice at all. Since STEP
    // 9.12 the value is librumble's `SecretCryptSetup`, which wipes itself on drop (WP-L07), so the
    // `Zeroizing` guard of STEP 9.9 is gone; the `take()` stays so the key does not live on in
    // `outcome` for the whole connection.
    let (udp_socket, mut voice_path): (Option<UdpSocket>, Option<VoicePath>) = {
        let crypt_setup = outcome.crypt_setup.take();
        match voice_setup {
            Some(setup) => match VoicePath::start(
                &setup,
                crypt_setup.as_ref(),
                outcome.server_version.as_ref(),
                voice_options.within_bandwidth(server_facts.max_bandwidth()),
                audio.level_stats.clone(),
                capture_channels,
                &transport_start,
            )
            .await
            {
                Ok((socket, path)) => (Some(socket), Some(path)),
                Err(e) => {
                    let reason = e.to_string();
                    tracing::warn!("voice path unavailable: {reason}");
                    let _ = events.send(NetEvent::VoiceUnavailable { reason }).await;
                    (None, None)
                }
            },
            None => (None, None),
        }
    };
    // Review M9: the voice path starts in the user's self-mute state (deafened implies muted, as in the
    // official client) before its first pump tick, and capture audio buffered while disconnected is
    // dropped, so nothing recorded before this connection (or while muted) is ever transmitted.
    if let Some(path) = voice_path.as_mut() {
        path.set_self_mute(self_audio.mute || self_audio.deaf);
        path.set_push_to_mute(held.push_to_mute);
        if held.whisper {
            // The users have new sessions. What was meant for a few must not reach the channel until the key's audience
            // is known again.
            path.start_with_nobody();
        }
        if let Some(endpoints) = audio.endpoints.as_ref() {
            let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let dropped = crate::audio::capture::discard_buffered(&mut guard.capture, capture_channels);
            tracing::debug!(dropped, "stale capture samples dropped at voice start");
        }
    }
    // WP-R02 part 2: the voice transport the connection starts with (UDP, the tunnel for a server
    // remembered as UDP-broken, or Force TCP), reported once now and then on every change.
    let server = transport_start.server;
    let mut reported_transport: Option<VoiceTransportState> = None;
    let mut reported_limit = None;
    if let Some(path) = voice_path.as_ref() {
        report_transport(path.transport_state(), &mut reported_transport, None, &server, events).await;
        report_voice_limit(&voice_options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
    }
    let mut udp_recv_buf = [0u8; 2048];
    // Servers older than Mumble 1.5 only accept the legacy voice format, which librumble does not send by
    // design (`LegacySendingNotSupported`; owner decision recorded in PLAN.md). The first refusal shows one
    // notice and stops outgoing voice for this connection; receiving voice, chat and the roster keep working.
    let mut outgoing_voice_refused = false;

    // STEP 6b: `Mixer` is sized from the output device's own channel count (`audio::AudioController`'s
    // doc) — `None` whenever no voice I/O was available at startup, in which case the pump tick below
    // simply never touches capture/playback (same "state stays None, branch does nothing" pattern as
    // `voice_path`/`udp_socket` above).
    let mut mixer = audio.endpoints.as_ref().map(|endpoints| {
        let channels = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner).playback_channels;
        crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES, channels)
    });
    let mut playback_block: Vec<f32> = Vec::new();
    // STEP 6c phase 3: reused across ticks like `playback_block` -- the far-end reference signal fed
    // to `VoicePath::process_render`, converted from `Mixer::last_rendered_mono`'s `f32` to the `i16`
    // the DSP pipeline works in.
    let mut far_end_scratch: Vec<i16> = Vec::new();
    // The packets one pump tick captured, reused across ticks (CLAUDE.md hot-path rule).
    let mut outgoing = voice::OutgoingFrames::default();
    let mut ptt_down = held.push_to_talk;
    let mut self_deaf = self_audio.deaf;
    // STEP 6c: the local user's last-reported `NetEvent::TalkingChanged` value, so the pump tick
    // below only sends on an actual edge — mirrors how the jitter buffer only reports remote
    // speakers' talk-spurt *boundaries*, not their steady-state per tick.
    let mut reported_local_talking = None;
    let mut voice_targets = VoiceTargets::default();
    // It forgets a session on `UserRemove`, since the server recycles session ids: upstream PR #7402.
    let mut levels = VoiceLevels::default();

    // The server keeps no mute state across sessions: tell it right away, before the roster burst, so
    // other users never see this user unmuted. A failed send also breaks `next_event` below, which
    // reports the disconnect.
    if self_audio.mute || self_audio.deaf {
        let user_state = UserState {
            session: Some(my_session),
            self_mute: Some(self_audio.mute || self_audio.deaf),
            self_deaf: Some(self_audio.deaf),
            ..Default::default()
        };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to send the initial self-mute state: {e}");
        }
    }

    for channel_state in outcome.channel_states {
        own_channels.channel_state(&channel_state);
        let _ = events.send(NetEvent::ChannelState(channel_state)).await;
    }
    // STEP 9.9 (WP-R03 D-5): the users the handshake announced are the sessions whose voice plays.
    if let Some(path) = voice_path.as_mut() {
        for session in outcome
            .user_states
            .iter()
            .filter_map(|user_state| user_state.session)
        {
            path.add_known_session(session);
        }
    }
    for user_state in outcome.user_states {
        if user_state.session == Some(my_session) {
            own_channels.user_state(&user_state);
        }
        note_priority(&mut levels, &user_state);
        let _ = events.send(NetEvent::UserState(user_state)).await;
    }
    let _ = events.send(NetEvent::InitialSyncComplete).await;
    if let Some(last) = return_to.filter(|last| own_channels.should_return_to(last)) {
        let user_state = UserState { session: Some(my_session), channel_id: Some(last.id), ..Default::default() };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the previous channel: {e}");
        }
    }
    if let Some(listening) = own_channels.listen_again(&listen_to) {
        let user_state = UserState { session: Some(my_session), ..listening };
        if let Err(e) = connection.send_raw(MessageType::UserState, &user_state).await {
            tracing::warn!("failed to ask for the listened channels: {e}");
        }
    }

    // Keep-alive and dead-connection detection, librumble's `ping::KeepAlive` (WP-L03): a TCP `Ping`
    // every 5 s, the first one 5 s from now; a tick that finds 4 unanswered (`ping::MAX_IN_FLIGHT_PINGS`,
    // the original client's `iMaxInFlightTCPPings`, checked in `ServerHandler::sendPingInternal`) ends the
    // connection. Catches a peer that vanished without closing the socket, which the OS would otherwise
    // only notice after its own (minutes-long) TCP retransmission timeout. A late tick (stalled process)
    // is delayed, not burst, so a stall cannot count several pings at once and drop a healthy server.
    // WP-R02 part 2: the same tick also sends the voice pings the transport policy asks for (a UDP ping
    // unless Force TCP is on, a tunnelled one while voice is on the tunnel), replacing rumble's own 1 s
    // UDP ping timer; every TCP pong feeds the policy.
    let mut keepalive = ping::KeepAlive::new(&Timeouts::default());
    let mut timestamp: u64 = 0;

    // STEP 6b: drains capture, encodes+sends whatever's ready, and refills the playback ring, every
    // `audio::FRAME_MS`. Ticks even with no voice path (`if voice_path.is_some()` below gates whether
    // it does anything).
    let mut voice_pump_timer = tokio::time::interval(std::time::Duration::from_millis(crate::audio::FRAME_MS));
    voice_pump_timer.tick().await;

    let reason = 'connection: loop {
        let interface_is_behind = events.len() >= MAX_WAITING_EVENTS;
        if interface_is_behind {
            // A pong could be among what is not read now: its absence says nothing about the server.
            keepalive.on_pong();
        }
        // `biased;`: the arms are polled in the order written, not at random. The two periodic voice
        // timers come first: each is ready at most once per period, so they cannot starve the others,
        // and a busy TCP stream can no longer delay the 20 ms voice pump. `next_event` comes before the
        // keep-alive tick, so a pong that has already arrived is counted before a tick that would
        // otherwise find it missing (librumble's `ping` docs). Both arms are cancel-safe.
        tokio::select! {
            biased;
            _ = voice_pump_timer.tick(), if voice_path.is_some() => {
                let path = voice_path.as_mut().unwrap();

                // STEP 6b: capture drain + playback render both happen here, synchronously, while
                // holding the `VoiceEndpoints` mutex guard -- `drain_capture`/`Mixer::render` never
                // await, so the guard is dropped before the `socket.send` below, never held across an
                // `.await` (a `std::sync::Mutex` guard must not be). The playback refill only happens
                // if there's room for a full block: the ring's own fill level *is* the playback
                // device's consumption clock, observed from this safe (non-realtime-thread) side, so
                // skipping a render when the ring is already full enough makes this pump's refill rate
                // converge on the device rate by itself (see `net::voice`'s and `audio::playback`'s
                // module docs).
                // STEP 7.2: while the echo test uses the rings, this connection's own capture-drain/send
                // *and* incoming-audio render both stand down (one physical ring pair, one user at a time).
                outgoing.clear();
                if let Some(endpoints) = audio.endpoints.as_ref() {
                    let mut guard = endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    if guard.echo_test {
                        path.stop_speaking(&mut outgoing);
                    } else {
                        path.drain_capture(&mut guard.capture, ptt_down, ClockInstant::now().into_std(), &mut outgoing);
                    }

                    if let Some(mixer) = mixer.as_mut().filter(|_| !guard.echo_test) {
                        let block_len = guard.playback_channels * crate::audio::FRAME_SAMPLES;
                        if guard.playback.slots() >= block_len {
                            let i_talk_first = carried.options.lower_others_with_priority && path.is_transmitting() && levels.has_priority(my_session);
                            levels.set_lowered_by_me(i_talk_first);
                            levels.set_lower_listened(carried.options.lower_listened_channels);
                            levels.set_whispers_only_from_friends(carried.options.whispers_only_from_friends);
                            mixer.render(path.jitter_mut(), ClockInstant::now().into_std(), &mut playback_block, &levels, audio.output.value());
                            // Deafened: still render (so the jitter buffer keeps draining normally
                            // and remote speakers still correctly report talking/not-talking) but
                            // discard the mixed audio instead of pushing it to the device -- silence,
                            // without letting each speaker's queue build up a backlog while deaf.
                            if !self_deaf {
                                let _ = guard.playback.push_partial_slice(&playback_block);

                                // STEP 6c phase 3: feeds the AEC's render-side pipeline with exactly
                                // what was just pushed to the device -- the mono pre-interleave mix
                                // (`Mixer::last_rendered_mono`'s doc explains why that tap point, not
                                // the per-device-channel expansion). Only when actually played: a
                                // self-deafened block never reaches the speaker, so there's no real
                                // echo to model and feeding it as one would misinform the estimate.
                                far_end_scratch.clear();
                                far_end_scratch
                                    .extend(mixer.last_rendered_mono().iter().map(|&s| crate::audio::convert::saturate_to_i16(s)));
                                path.process_render(&far_end_scratch);

                                // Delay estimate: `sonora`'s own doc defines this as
                                // `(t_render - t_analyze) + (t_process - t_capture)`, approximated
                                // here by how much audio waits in the two rings plus a fixed margin for
                                // device I/O latency neither ring accounts for. Recomputed every tick
                                // -- it's not a constant, it tracks the actual buffered depth, which
                                // drifts with device/scheduling jitter.
                                const DEVICE_IO_MARGIN_MS: f64 = 20.0;
                                path.set_echo_delay_ms((guard.buffered_ms() + DEVICE_IO_MARGIN_MS).round() as i32);
                            }
                        }
                    }
                }

                let socket = udp_socket.as_ref().unwrap();
                if outgoing_voice_refused {
                    outgoing.clear();
                }
                for (pcm, is_terminator) in outgoing.iter() {
                    // Bugfix: this used to always go straight to the UDP socket regardless of
                    // confirmed state, so voice silently stopped working entirely whenever real UDP
                    // was lost (e.g. a restrictive NAT/firewall) — even though the TCP `UDPTunnel`
                    // fallback (`Connection::send_udp_tunnel`) has existed since STEP 6b for exactly
                    // this case, nothing ever routed through it.
                    // WP-R02 part 2: librumble's transport policy decides per frame (`path.route()`);
                    // the keep-alive tick keeps probing UDP while voice is on the tunnel, so voice
                    // returns to UDP on its own once UDP works again. A dropped UDP datagram stays
                    // best-effort (never fatal, matching real-world UDP semantics); a failed tunnel
                    // write is a broken TCP stream — same fatal treatment as every other `connection.*`
                    // call in this loop, since a partial write corrupts the frame boundary for
                    // everything sent after it.
                    // WP-R02: the tunnel carries the plaintext packet, so the frame is encoded for the
                    // transport chosen here rather than once for both.
                    if path.route() == VoiceRoute::Udp {
                        match path.encode_frame(pcm, is_terminator) {
                            Ok(packet) => {
                                let _ = socket.send(packet).await;
                            }
                            Err(e) => {
                                if refuse_outgoing_voice(&e, &mut outgoing_voice_refused, events).await {
                                    break;
                                }
                                tracing::warn!("voice encode failed: {e}");
                            }
                        }
                        continue;
                    }
                    let payload = match path.encode_tunnel_frame(pcm, is_terminator) {
                        Ok(payload) => payload,
                        Err(e) => {
                            if refuse_outgoing_voice(&e, &mut outgoing_voice_refused, events).await {
                                break;
                            }
                            tracing::warn!("voice encode failed: {e}");
                            continue;
                        }
                    };
                    // Murmur silently drops tunnel payloads above 1024 bytes (ADR-0015 D-L9); the Opus cap
                    // keeps every frame below it, so this only guards against a future regression.
                    if payload.len() > voice::MAX_UDP_PACKET_SIZE {
                        tracing::warn!(len = payload.len(), "tunnelled voice frame exceeds MAX_UDP_PACKET_SIZE, dropped");
                        continue;
                    }
                    if let Err(e) = connection.send_udp_tunnel(payload).await {
                        // A locally refused frame never reached the wire: drop it, as UDP would.
                        if !e.is_fatal() {
                            tracing::warn!("tunnelled voice frame refused locally: {e}");
                            continue;
                        }
                        // Labeled: this `break` is inside the `for` loop above, not directly inside
                        // the outer `'connection: loop` — an unlabeled `break` here would only exit
                        // the `for`, silently continuing the connection with a broken TCP stream.
                        break 'connection Some(e.to_string());
                    }
                }

                // STEP 6c: the local user's talking indicator now follows `VoicePath`'s actual
                // transmit decision (`ptt_down` under `TransmitMode::Ptt`, the VAD gate under
                // `Voice`, always-on under `Continuous`) rather than the raw PTT key edge -- those
                // stopped being the same thing the moment `Voice`/`Continuous` existed. Only sent on
                // an actual change, same "edge, not steady-state" precedent as the remote-speaker
                // loop just below.
                let now_talking = path.talking_as();
                if now_talking != reported_local_talking {
                    reported_local_talking = now_talking;
                    let _ = events.send(NetEvent::TalkingChanged { session: my_session, talking: now_talking }).await;
                }

                // Remote speakers' talk-spurt boundaries -- accumulated by `JitterBuffer::push`
                // independently of whether a render happened to run this tick (see its own doc), so
                // this drains every tick regardless of the `voice_endpoints`/`mixer` branch above.
                // They wait there while the interface is behind.
                if !interface_is_behind {
                    for (session, talking) in path.jitter_mut().take_talking_changes() {
                        let _ = events.send(NetEvent::TalkingChanged { session, talking }).await;
                    }
                }
            }
            () = tokio::time::sleep(CATCH_UP_POLL), if interface_is_behind => {}
            event = connection.next_event(), if !interface_is_behind => match event {
                Ok(Event::Message(message)) => match *message {
                    Message::ChannelState(channel_state) => {
                        own_channels.channel_state(&channel_state);
                        let _ = events.send(NetEvent::ChannelState(channel_state)).await;
                    }
                    Message::ChannelRemove(channel_remove) => {
                        own_channels.channel_removed(channel_remove.channel_id);
                        let _ = events.send(NetEvent::ChannelRemove(channel_remove)).await;
                    }
                    Message::UserState(user_state) => {
                        if user_state.session == Some(my_session) {
                            own_channels.user_state(&user_state);
                        }
                        // STEP 9.9 (WP-R03 D-5): a user the server announces (new or updated) is a
                        // session whose voice plays; `UserRemove` below forgets it again.
                        if let (Some(path), Some(session)) = (voice_path.as_mut(), user_state.session) {
                            path.add_known_session(session);
                        }
                        note_priority(&mut levels, &user_state);
                        let _ = events.send(NetEvent::UserState(user_state)).await;
                    }
                    Message::UserRemove(user_remove) => {
                        if user_remove.session == my_session {
                            removed = Some(DisconnectCause::Removed { ban: user_remove.ban() });
                        }
                        // A departed user's `session` is exactly the `sender_session` their voice
                        // packets carried — drop their jitter buffer now instead of waiting out
                        // `SPURT_TIMEOUT` on a stream that will never receive its terminator.
                        // The Opus decoder goes too: a recycled session id must not inherit its state.
                        // STEP 9.9: and the session is no longer announced, so its voice stops playing.
                        if let Some(path) = voice_path.as_mut() {
                            path.forget_sender(user_remove.session);
                        }
                        // The server hands this session id to the next user who connects — Local
                        // Mute/Volume must not carry over to them.
                        levels.forget_session(user_remove.session);
                        let _ = events.send(NetEvent::UserRemove(user_remove)).await;
                    }
                    Message::PermissionQuery(answer) => {
                        // One message can carry both: "forget everything", then the channel asked about last.
                        if answer.flush() {
                            let _ = events.send(NetEvent::PermissionsDropped).await;
                        }
                        if let (Some(channel_id), Some(bits)) = (answer.channel_id, answer.permissions) {
                            let permissions = Permissions::from_bits(bits);
                            let _ = events.send(NetEvent::PermissionsGranted { channel_id, permissions }).await;
                        }
                    }
                    Message::BanList(present) => {
                        match ban_questions.answered(present) {
                            BanAnswer::Outdated => {}
                            BanAnswer::List(bans) => {
                                let _ = events.send(NetEvent::BanList(bans)).await;
                            }
                            BanAnswer::Update { list, kicks } => {
                                let mut sent = connection.send_raw(MessageType::BanList, &list).await;
                                for (session, reason) in kicks {
                                    if sent.is_ok() {
                                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                                        sent = connection.send_raw(MessageType::UserRemove, &user_remove).await;
                                    }
                                }
                                // The server does not say what it made of the list.
                                if sent.is_ok() {
                                    sent = connection.send_raw(MessageType::BanList, &ban_questions.ask()).await;
                                }
                                if let Err(e) = sent {
                                    break Some(e.to_string());
                                }
                            }
                        }
                    }
                    Message::Acl(present) => match rules_questions.answered(present) {
                        Ok(answer) => {
                            let _ = events.send(NetEvent::AccessRules(answer)).await;
                        }
                        Err([change, question]) => {
                            let mut sent = connection.send_raw(MessageType::Acl, &change).await;
                            if sent.is_ok() {
                                sent = connection.send_raw(MessageType::Acl, &question).await;
                            }
                            if let Err(e) = sent {
                                break Some(e.to_string());
                            }
                        }
                    },
                    Message::QueryUsers(answer) => {
                        let names = answer.ids.into_iter().zip(answer.names).collect();
                        let _ = events.send(NetEvent::RegisteredNames(names)).await;
                    }
                    Message::UserList(list) => {
                        let users = list.users.into_iter().map(RegisteredUser::from).collect();
                        let _ = events.send(NetEvent::RegisteredUsers(users)).await;
                    }
                    Message::UserStats(answer) => {
                        if let Some(session) = answer.session {
                            let stats = Box::new(UserStats::from(&answer));
                            let _ = events.send(NetEvent::UserStats { session, stats }).await;
                        }
                    }
                    Message::PermissionDenied(permission_denied) => {
                        if permission_denied.permission == Some(Permissions::BAN.bits()) {
                            ban_questions.refused();
                        }
                        if permission_denied.permission == Some(Permissions::WRITE.bits()) {
                            rules_questions.refused(permission_denied.channel_id);
                        }
                        let _ = events.send(NetEvent::PermissionDenied(permission_denied)).await;
                    }
                    Message::TextMessage(text_message) => {
                        let _ = events.send(NetEvent::TextMessage(text_message)).await;
                    }
                    Message::ServerConfig(server_config) => {
                        tracing::debug!(allow_html = ?server_config.allow_html, "server config received");
                        let limit = server_facts.max_bandwidth();
                        server_facts.apply(&server_config);
                        if server_facts.max_bandwidth() != limit {
                            let limited = carried.options.within_bandwidth(server_facts.max_bandwidth());
                            if let Some(path) = voice_path.as_mut() {
                                if limited != carried.options.within_bandwidth(limit) {
                                    path.update_options(limited);
                                }
                                report_voice_limit(&carried.options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
                            }
                        }
                        // Bugfix: `ServerConfig.welcome_text` is the other place the original client
                        // reads the welcome text from (`MainWindow::msgServerConfig`, alongside
                        // `msgServerSync`) — see `NetEvent::WelcomeText`'s doc for why both matter.
                        if let Some(welcome_text) = server_config.welcome_text.as_deref().filter(|text| !text.is_empty()) {
                            let _ = events.send(NetEvent::WelcomeText(welcome_text.to_string())).await;
                        }
                        let _ = events.send(NetEvent::ServerConfig(server_config)).await;
                    }
                    // §6.1 point 4 shapes 2/3 arriving over the *ongoing* connection (shape 1, the
                    // initial key exchange, was already consumed by `Connection::from_stream`). Shape
                    // 3 (`UnexpectedShape`) requires a reply carrying our own current encrypt IV
                    // (`Messages.cpp:1096-1098`).
                    Message::CryptSetup(crypt_setup) => {
                        // STEP 9.9 (WP-R03 D-7): this copy of the key material is wiped when the arm
                        // ends, also without a voice path and on the `break` below. Since STEP 9.12 it
                        // is librumble's self-wiping `SecretCryptSetup` (WP-L07), so no guard is needed.
                        if let Some(path) = voice_path.as_mut() {
                            match path.apply_crypt_setup_update(&crypt_setup) {
                                Ok(CryptSetupUpdate::UnexpectedShape) => {
                                    let reply = path.build_decrypt_iv_reply();
                                    if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                        break Some(e.to_string());
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => tracing::warn!("bad CryptSetup: {e}"),
                            }
                        }
                    }
                    // Incoming tunnelled voice: a plaintext voice packet (WP-R02), decoded without
                    // decryption by `VoicePath::handle_incoming`, so it never triggers a resync request.
                    Message::UdpTunnel(payload) => {
                        if let Some(path) = voice_path.as_mut() {
                            let resend_resync = handle_voice_incoming(path, &payload, Transport::Tunnel, &mut udp_latency);
                            if resend_resync {
                                let reply = voice::build_resync_request();
                                if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                    break Some(e.to_string());
                                }
                            }
                        }
                    }
                    // A Ping reply proves the server is still there (`ServerHandler::message`
                    // resets `iInFlightTCPPings` the same way). WP-R02 part 2: its `good` count (the
                    // server's count of our UDP datagrams) and ours feed the transport policy; a
                    // fallback sends one tunnelled ping at once, so that the server moves our incoming
                    // voice to TCP too (ADR-0052 D-10).
                    Message::Ping(ping) => {
                        keepalive.on_pong();
                        tcp_latency.answered(ping.timestamp(), ClockInstant::now());
                        received_by_server = PacketCount { good: ping.good(), late: ping.late(), lost: ping.lost() };
                        if let Some(path) = voice_path.as_mut() {
                            let transition = path.on_tcp_pong(&ping, ClockInstant::now());
                            if matches!(transition, Some(TransportTransition::FellBack { .. })) && path.ping_plan().tunnel {
                                if let Err(e) = send_tunnel_ping(&mut connection, path, timestamp).await {
                                    break Some(e.to_string());
                                }
                            }
                            if let Some(broken) = transition.and_then(TransportTransition::memory_update) {
                                carried.transport.udp_known_broken = broken;
                            }
                            report_transport(path.transport_state(), &mut reported_transport, transition, &server, events).await;
                        }
                    }
                    // Version/Authenticate/Reject/ServerSync only matter during the handshake
                    // (already consumed by `Connection::from_stream`). Everything else here is now
                    // decoded by `librumble` (STEP 5.7's dependency — see `mumble_client::message`'s
                    // doc) but not yet something `rumble` itself has a use for:
                    // `ContextAction(Modify)`/`VoiceTarget`/`RequestBlob`/
                    // `SuggestConfig`/`PluginDataTransmission` are all later-STEP admin/plugin
                    // territory, `CodecVersion` has no current consumer
                    // either. `Other` is any wire type outside the known catalog.
                    Message::Version(_)
                    | Message::Authenticate(_)
                    | Message::Reject(_)
                    | Message::ServerSync(_)
                    | Message::ContextActionModify(_)
                    | Message::ContextAction(_)
                    | Message::VoiceTarget(_)
                    | Message::CodecVersion(_)
                    | Message::RequestBlob(_)
                    | Message::SuggestConfig(_)
                    | Message::PluginDataTransmission(_)
                    | Message::Other(_) => {}
                },
                Ok(Event::Closed) => break None,
                Err(e) => break Some(e.to_string()),
            },
            tick = keepalive.tick() => match tick {
                ping::Tick::Ping => {
                    timestamp += 1;
                    // The voice pings go first, so the reply to this TCP ping usually counts them.
                    if let (Some(path), Some(socket)) = (voice_path.as_mut(), udp_socket.as_ref()) {
                        let plan = path.ping_plan();
                        if plan.tunnel {
                            if let Err(e) = send_tunnel_ping(&mut connection, path, timestamp).await {
                                break Some(e.to_string());
                            }
                        }
                        if plan.udp {
                            udp_latency.sent(timestamp, ClockInstant::now());
                            if let Err(e) = path.send_udp_ping(socket, timestamp).await {
                                tracing::warn!("voice ping failed: {e}");
                            }
                        }
                    }
                    let stats = voice_path.as_ref().map(VoicePath::ping_stats).unwrap_or_default();
                    tcp_latency.sent(timestamp, ClockInstant::now());
                    if let Err(e) = connection.send_ping(timestamp, &stats).await {
                        break Some(e.to_string());
                    }
                }
                ping::Tick::Dead { unanswered } => {
                    tracing::warn!(unanswered, "server stopped answering TCP pings");
                    break Some("Server is not responding to TCP pings.".to_string());
                }
            },
            result = async { udp_socket.as_ref().unwrap().recv(&mut udp_recv_buf).await }, if udp_socket.is_some() => {
                match result {
                    Ok(n) => {
                        let path = voice_path.as_mut().unwrap();
                        let resend_resync = handle_voice_incoming(path, &udp_recv_buf[..n], Transport::Udp, &mut udp_latency);
                        if resend_resync {
                            let reply = voice::build_resync_request();
                            if let Err(e) = connection.send_raw(MessageType::CryptSetup, &reply).await {
                                break Some(e.to_string());
                            }
                        }
                    }
                    // A UDP error is never fatal to the connection — the TCP control channel is
                    // unaffected.
                    Err(e) => tracing::warn!("UDP recv failed: {e}"),
                }
            }
            command = connection_commands.recv() => {
                let Ok(command) = command else { continue };
                carried.remember(&command);
                let result = match command {
                    ConnectionCommand::SetAutoReconnect(_) | ConnectionCommand::ReconnectNow => Ok(()),
                    ConnectionCommand::SetAccessTokens(tokens) => connection.send_access_tokens(tokens.as_slice()).await,
                    ConnectionCommand::DescribeConnection(answer) => {
                        let received = voice_path.as_ref().map(VoicePath::ping_stats).unwrap_or_default();
                        let report = ConnectionReport {
                            address: peer,
                            voice_bandwidth: voice_path.as_ref().map(|_| carried.options.within_bandwidth(server_facts.max_bandwidth()).network_bandwidth()),
                            transport: voice_path.as_ref().and_then(VoicePath::transport_state),
                            udp: udp_latency.ping(),
                            tcp: tcp_latency.ping(),
                            packets: Packets {
                                from_client: received_by_server,
                                to_client: PacketCount { good: received.good, late: received.late, lost: received.lost },
                            },
                            encryption: carried.encryption.clone(),
                            ..server_facts.report()
                        };
                        // Nobody waits for it any more if this fails.
                        let _ = answer.try_send(report);
                        Ok(())
                    }
                    ConnectionCommand::AddChannel(channel) => connection.send_raw(MessageType::ChannelState, &channel.into_message()).await,
                    ConnectionCommand::EditChannel { channel_id, edit } => {
                        connection.send_raw(MessageType::ChannelState, &edit.into_message(channel_id)).await
                    }
                    ConnectionCommand::RemoveChannel(channel_id) => {
                        connection.send_raw(MessageType::ChannelRemove, &ChannelRemove { channel_id }).await
                    }
                    ConnectionCommand::LinkChannels { channel_id, other } => {
                        let state = ChannelState { channel_id: Some(channel_id), links_add: vec![other], ..Default::default() };
                        connection.send_raw(MessageType::ChannelState, &state).await
                    }
                    ConnectionCommand::UnlinkChannels { channel_id, others } => {
                        let state = ChannelState { channel_id: Some(channel_id), links_remove: others, ..Default::default() };
                        connection.send_raw(MessageType::ChannelState, &state).await
                    }
                    ConnectionCommand::MoveToChannel(channel_id) => {
                        let user_state =
                            UserState { session: Some(my_session), channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetSelfMute(mute) => {
                        // Bugfix: this used to only ever reach the server — see `VoicePath::self_mute`'s
                        // doc for why a self-muted user kept actually transmitting.
                        if let Some(path) = voice_path.as_mut() {
                            path.set_self_mute(mute);
                        }
                        let user_state = UserState { session: Some(my_session), self_mute: Some(mute), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetSelfDeaf(deaf) => {
                        self_deaf = deaf;
                        let user_state = UserState { session: Some(my_session), self_deaf: Some(deaf), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SendTextMessage { channel_id, html } => {
                        let text_message = TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SetPushToTalk(down) => {
                        // STEP 6c: no longer sends `NetEvent::TalkingChanged` directly -- under
                        // `TransmitMode::Ptt` the very next `voice_pump_timer` tick (at most
                        // `FRAME_MS` away) reports the real edge once `drain_capture` observes it;
                        // under `Voice`/`Continuous` this flag doesn't drive transmission at all, so
                        // reporting it here would have been misleading.
                        ptt_down = down;
                        Ok(())
                    }
                    ConnectionCommand::SetPushToMute(held) => {
                        if let Some(path) = voice_path.as_mut() {
                            path.set_push_to_mute(held);
                        }
                        Ok(())
                    }
                    ConnectionCommand::SetAudience(audience) => match voice_path.as_mut() {
                        Some(path) => {
                            let (destination, message) = destination_for(audience, &mut voice_targets);
                            // The server hears about the target before the voice for it.
                            let told = match message {
                                Some(message) => connection.send_raw(MessageType::VoiceTarget, &message).await,
                                None => Ok(()),
                            };
                            path.set_destination(if told.is_ok() { destination } else { Destination::Nobody });
                            told
                        }
                        None => Ok(()),
                    },
                    ConnectionCommand::UpdateVoiceOptions(options) => {
                        // A no-op if no voice path is active (e.g. no audio device was opened at
                        // startup) — same "settings apply where they can, silently skip where they
                        // can't" precedent as every other `ConnectionCommand` while disconnected.
                        if let Some(path) = voice_path.as_mut() {
                            path.update_options(options.within_bandwidth(server_facts.max_bandwidth()));
                            report_voice_limit(&options, server_facts.max_bandwidth(), &mut reported_limit, events).await;
                        }
                        Ok(())
                    }
                    ConnectionCommand::KickUser { session, reason } => {
                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(false), ..Default::default() };
                        connection.send_raw(MessageType::UserRemove, &user_remove).await
                    }
                    ConnectionCommand::MoveUserToChannel { session, channel_id } => {
                        let user_state = UserState { session: Some(session), channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::BanUser { session, reason } => {
                        let user_remove = UserRemove { session, reason: Some(reason), ban: Some(true), ..Default::default() };
                        connection.send_raw(MessageType::UserRemove, &user_remove).await
                    }
                    ConnectionCommand::RequestBanList => connection.send_raw(MessageType::BanList, &ban_questions.ask()).await,
                    ConnectionCommand::ChangeBans(change) => {
                        ban_questions.change(change);
                        connection.send_raw(MessageType::BanList, &ban_questions.ask()).await
                    }
                    ConnectionCommand::RequestAccessRules(channel_id) => connection.send_raw(MessageType::Acl, &rules_questions.ask(channel_id)).await,
                    ConnectionCommand::ChangeAccessRules { channel_id, change } => {
                        connection.send_raw(MessageType::Acl, &rules_questions.change(channel_id, change)).await
                    }
                    ConnectionCommand::FindRegisteredUser(name) => {
                        connection.send_raw(MessageType::QueryUsers, &QueryUsers { names: vec![name], ..Default::default() }).await
                    }
                    // An empty list is the question.
                    ConnectionCommand::RequestRegisteredUsers => connection.send_raw(MessageType::UserList, &UserList::default()).await,
                    ConnectionCommand::ChangeRegistration(change) => {
                        let sent = connection.send_raw(MessageType::UserList, &UserList::from(change)).await;
                        // The server does not say what it made of the change.
                        if sent.is_ok() { connection.send_raw(MessageType::UserList, &UserList::default()).await } else { sent }
                    }
                    ConnectionCommand::RegisterUser(session) => {
                        let user_state = UserState { session: Some(session), user_id: Some(0), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RemoveContent { session, content } => {
                        let mut user_state = UserState { session: Some(session), ..Default::default() };
                        match content {
                            UserContent::Comment => user_state.comment = Some(String::new()),
                            UserContent::Avatar => user_state.texture = Some(Vec::new()),
                        }
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::QueryPermissions(channel_id) => {
                        let query = PermissionQuery { channel_id: Some(channel_id), ..Default::default() };
                        connection.send_raw(MessageType::PermissionQuery, &query).await
                    }
                    ConnectionCommand::SetMyAvatar(image) => {
                        let user_state = UserState { session: Some(my_session), texture: Some(image), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetMyComment(html) => {
                        let user_state = UserState { session: Some(my_session), comment: Some(html), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RegisterMyself => {
                        // Any number means "register"; the server chooses the real one. Zero as in the official client.
                        let user_state = UserState { session: Some(my_session), user_id: Some(0), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::RequestContent(request) => {
                        connection.send_raw(MessageType::RequestBlob, &RequestBlob::from(request)).await
                    }
                    ConnectionCommand::RequestUserStats { session, scope } => {
                        let stats_only = (scope == StatsScope::Counters).then_some(true);
                        let request = tcp::UserStats { session: Some(session), stats_only, ..Default::default() };
                        connection.send_raw(MessageType::UserStats, &request).await
                    }
                    ConnectionCommand::SetUserMute { session, change } => {
                        let (mute, suppress) = change.wire_fields();
                        let user_state = UserState { session: Some(session), mute, suppress, ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetUserDeaf { session, deafened } => {
                        let user_state = UserState { session: Some(session), deaf: Some(deafened), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetPrioritySpeaker { session, enabled } => {
                        let user_state = UserState { session: Some(session), priority_speaker: Some(enabled), ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::ToggleChannelListening { channel_id, listening } => {
                        let user_state = if listening {
                            UserState { session: Some(my_session), listening_channel_add: vec![channel_id], ..Default::default() }
                        } else {
                            UserState { session: Some(my_session), listening_channel_remove: vec![channel_id], ..Default::default() }
                        };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SetListeningVolume { channel_id, volume } => {
                        let adjustment = vec![listening_volume(channel_id, volume)];
                        let user_state = UserState { session: Some(my_session), listening_volume_adjustment: adjustment, ..Default::default() };
                        connection.send_raw(MessageType::UserState, &user_state).await
                    }
                    ConnectionCommand::SendPrivateMessage { sessions, html } => {
                        let text_message = TextMessage { session: sessions, message: html, ..Default::default() };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SendChannelMessage { channel_id, html, recursive } => {
                        let text_message = if recursive {
                            TextMessage { tree_id: vec![channel_id], message: html, ..Default::default() }
                        } else {
                            TextMessage { channel_id: vec![channel_id], message: html, ..Default::default() }
                        };
                        connection.send_text_message(&text_message).await
                    }
                    ConnectionCommand::SetLocalMute { session, muted } => {
                        levels.set_mute(session, muted);
                        Ok(())
                    }
                    ConnectionCommand::SetFriend { session, friend } => {
                        levels.set_friend(session, friend);
                        Ok(())
                    }
                    ConnectionCommand::SetLocalVolume { session, volume } => {
                        levels.set_volume(session, volume);
                        Ok(())
                    }
                    ConnectionCommand::SetForceTcp(force_tcp) => match voice_path.as_mut() {
                        Some(path) => {
                            let plan = path.set_force_tcp(force_tcp, ClockInstant::now());
                            report_transport(path.transport_state(), &mut reported_transport, None, &server, events).await;
                            if plan.tunnel {
                                send_tunnel_ping(&mut connection, path, timestamp).await
                            } else {
                                Ok(())
                            }
                        }
                        None => Ok(()),
                    },
                };
                if let Err(e) = result {
                    if e.is_fatal() {
                        break Some(e.to_string());
                    }
                    // A rejected send never reached the wire and the connection is intact: report it
                    // the way the server's own `TextTooLong` denial is reported and carry on.
                    tracing::warn!("send refused locally: {e}");
                    let denied = PermissionDenied {
                        r#type: Some(permission_denied::DenyType::TextTooLong as i32),
                        ..Default::default()
                    };
                    let _ = events.send(NetEvent::PermissionDenied(denied)).await;
                }
            }
        }
    };

    tracing::debug!("disconnected: {}", reason.as_deref().unwrap_or("clean disconnect"));
    carried.channel = own_channels.last();
    carried.listened = own_channels.listened();
    removed.unwrap_or(DisconnectCause::Lost(reason))
}

/// Keeps who is a priority speaker, for whom the others are lowered.
fn note_priority(levels: &mut VoiceLevels, user_state: &UserState) {
    if let (Some(session), Some(priority)) = (user_state.session, user_state.priority_speaker) {
        levels.set_priority(session, priority);
    }
}

/// Tells once that the server's limit lowers the quality the user chose: `reported` is the last limit and bitrate told.
async fn report_voice_limit(
    options: &VoiceOptions,
    limit: Option<u32>,
    reported: &mut Option<(u32, u32)>,
    events: &async_channel::Sender<NetEvent>,
) {
    let limited = options.within_bandwidth(limit);
    let bitrate = limited.effective_bitrate_and_frame_ms().0.unsigned_abs();
    let now = limit.filter(|_| limited != *options).map(|limit| (limit, bitrate));
    if let Some((limit, bitrate)) = now.filter(|_| now != *reported) {
        let _ = events.send(NetEvent::VoiceLimited { limit, bitrate }).await;
    }
    *reported = now;
}

/// Sends `NetEvent::VoiceTransportChanged` for an automatic transition, or when the shown state (the
/// policy's state and its "UDP confirmed" hint, `VoicePath::transport_state`) differs from the last one
/// reported. Nothing at all for a legacy session (`state` is `None`, STEP 9.8).
async fn report_transport(
    state: Option<VoiceTransportState>,
    reported: &mut Option<VoiceTransportState>,
    transition: Option<TransportTransition>,
    server: &str,
    events: &async_channel::Sender<NetEvent>,
) {
    let Some(state) = state else {
        return;
    };
    if transition.is_none() && *reported == Some(state) {
        return;
    }
    *reported = Some(state);
    match transition {
        Some(transition) => tracing::info!(?transition, ?state, "voice transport changed"),
        None => tracing::debug!(?state, "voice transport state"),
    }
    let _ = events.send(NetEvent::VoiceTransportChanged { server: server.to_owned(), state, transition }).await;
}

/// Sends one plaintext ping through the TCP tunnel (ADR-0052 D-10: Murmur drops it, but it moves this
/// client's incoming voice to TCP). Nothing is sent on a legacy session, which cannot encode it; a
/// locally refused send is logged and dropped. Only a fatal send error is returned.
async fn send_tunnel_ping<S: AsyncRead + AsyncWrite + Unpin>(
    connection: &mut Connection<S>,
    path: &mut VoicePath,
    timestamp: u64,
) -> Result<(), mumble_client::connection::SendError> {
    let payload = match path.encode_tunnel_ping(timestamp) {
        Ok(payload) => payload,
        Err(e) => {
            tracing::debug!("no tunnelled ping: {e}");
            return Ok(());
        }
    };
    match connection.send_udp_tunnel(payload).await {
        Err(e) if e.is_fatal() => Err(e),
        Err(e) => {
            tracing::warn!("tunnelled ping refused locally: {e}");
            Ok(())
        }
        Ok(()) => Ok(()),
    }
}

/// Decrypts and dispatches one incoming voice packet (a real UDP datagram, or an unwrapped
/// `Message::UdpTunnel` payload). `path.handle_incoming` already fed any `Audio` event straight into
/// its jitter buffer (rendered by the pump tick, see `drive_connection`'s `voice_pump_timer` arm) —
/// this just logs. Returns whether the caller should now send `voice::build_resync_request()` over the
/// TCP control channel (librumble's `ResyncRule`, inside `handle_incoming`) — left to the caller since
/// only it holds the `Connection` to send on.
fn handle_voice_incoming(path: &mut VoicePath, packet: &[u8], transport: Transport, udp_latency: &mut Latency) -> bool {
    let now = ClockInstant::now();
    match path.handle_incoming(packet, transport, now) {
        voice::IncomingOutcome::Audio { sender_session, frame_number, samples, is_terminator } => {
            tracing::debug!(sender_session, frame_number, samples, is_terminator, "voice frame received");
            false
        }
        voice::IncomingOutcome::Ping { timestamp } => {
            tracing::debug!(timestamp, ?transport, "voice ping received");
            // Through the tunnel it would measure TCP.
            if transport == Transport::Udp {
                udp_latency.answered(timestamp, now);
            }
            false
        }
        // `mumble-client`'s `legacy-udp` feature is on by default and not disabled by `rumble`'s
        // dependency declaration, so this variant is always compiled in here.
        voice::IncomingOutcome::UnsupportedLegacyCodec { sender_session, codec } => {
            tracing::debug!(sender_session, ?codec, "unsupported legacy voice codec");
            false
        }
        voice::IncomingOutcome::MalformedTunnelPacket => {
            tracing::debug!("malformed tunnelled voice packet ignored");
            false
        }
        voice::IncomingOutcome::UnknownSender { sender_session } => {
            tracing::debug!(
                sender_session,
                ?transport,
                "voice from a session the server has not announced ignored"
            );
            false
        }
        voice::IncomingOutcome::MalformedUdpPacket => {
            tracing::debug!("undecodable voice datagram ignored");
            false
        }
        voice::IncomingOutcome::DecryptFailed { resend_resync_request } => {
            tracing::warn!(?transport, "voice packet decrypt failed");
            resend_resync_request
        }
    }
}


/// User-visible text of the one-time notice shown when the server only accepts legacy-format voice.
const LEGACY_SERVER_VOICE_NOTICE: &str =
    "This server runs a Mumble version older than 1.5. Rumble cannot send voice to it; you can still hear others and use chat.";

/// Whether `error` means the server needs the legacy voice format, which librumble does not send.
fn is_legacy_voice_refusal(error: &mumble_client::voice::VoiceSessionError) -> bool {
    matches!(error, mumble_client::voice::VoiceSessionError::LegacySendingNotSupported)
}

/// On the first legacy-format refusal: marks outgoing voice as refused for this connection and tells the UI
/// once. Returns whether `error` was such a refusal, so the caller stops encoding frames.
async fn refuse_outgoing_voice(
    error: &mumble_client::voice::VoiceSessionError,
    refused: &mut bool,
    events: &async_channel::Sender<NetEvent>,
) -> bool {
    if !is_legacy_voice_refusal(error) {
        return false;
    }
    if !*refused {
        *refused = true;
        tracing::info!("server needs legacy-format voice; outgoing voice disabled for this connection");
        let _ = events.send(NetEvent::VoiceUnavailable { reason: LEGACY_SERVER_VOICE_NOTICE.to_owned() }).await;
    }
    true
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::BanList;

    use super::*;
    use crate::net::{NewBan, Token};
    use mumble_client::mumble_proto::tcp::reject::RejectType;

    #[test]
    fn only_the_legacy_sending_error_refuses_outgoing_voice() {
        use mumble_client::voice::VoiceSessionError;
        assert!(is_legacy_voice_refusal(&VoiceSessionError::LegacySendingNotSupported));
        assert!(!is_legacy_voice_refusal(&VoiceSessionError::UnrecognizedPacket));
    }

    #[tokio::test]
    async fn a_legacy_refusal_notifies_the_ui_once() {
        use mumble_client::voice::VoiceSessionError;
        let (tx, rx) = async_channel::unbounded();
        let mut refused = false;
        for _ in 0..3 {
            assert!(refuse_outgoing_voice(&VoiceSessionError::LegacySendingNotSupported, &mut refused, &tx).await);
        }
        assert!(refused);
        assert_eq!(rx.len(), 1);
        assert!(matches!(rx.try_recv(), Ok(NetEvent::VoiceUnavailable { .. })));
        assert!(!refuse_outgoing_voice(&VoiceSessionError::UnrecognizedPacket, &mut refused, &tx).await);
    }

    fn test_client_info() -> handshake::ClientInfo {
        handshake::ClientInfo { release: "rumble-test".into(), os: "Linux".into(), os_version: "6.0".into(), ..Default::default() }
    }

    fn test_credentials() -> handshake::Credentials {
        handshake::Credentials::new("rumble-test")
    }

    fn rejected(reject_type: Option<RejectType>, reason: Option<&str>) -> HandshakeError {
        HandshakeError::Rejected(mumble_client::handshake::Reject::from(
            mumble_client::mumble_proto::tcp::Reject {
                r#type: reject_type.map(|t| t as i32),
                reason: reason.map(String::from),
            },
        ))
    }

    #[test]
    fn wrong_server_password_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::WrongServerPw), None)),
            "Server connection rejected: Wrong password."
        );
    }

    #[test]
    fn wrong_user_password_or_certificate_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::WrongUserPw), None)),
            "Server connection rejected: Wrong certificate or password."
        );
    }

    #[test]
    fn username_in_use_produces_a_recognizable_message() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::UsernameInUse), None)),
            "Server connection rejected: Username in use."
        );
    }

    #[test]
    fn unrecognized_reject_type_falls_back_to_the_servers_own_reason() {
        assert_eq!(
            describe_handshake_error(&rejected(Some(RejectType::ServerFull), Some("come back later"))),
            "Server connection rejected: come back later"
        );
    }

    #[test]
    fn unrecognized_reject_type_with_no_reason_falls_back_to_a_generic_message() {
        assert_eq!(
            describe_handshake_error(&rejected(None, None)),
            "Server connection rejected: Connection rejected by the server."
        );
    }

    /// STEP 9.12 (WP-L07): a typed `Reject` built by the library maps the same way as one read off the
    /// wire, and the two new handshake failures (no session in `ServerSync`, too much state before it)
    /// are shown with the library's own text, like every other non-`Reject` failure.
    #[test]
    fn typed_rejects_and_the_new_handshake_failures_are_described() {
        use mumble_client::handshake::{HandshakeLimit, Reject};
        let typed = HandshakeError::Rejected(Reject::new(
            RejectKind::WrongServerPassword,
            Some("ignored".into()),
        ));
        assert_eq!(
            describe_handshake_error(&typed),
            "Server connection rejected: Wrong password."
        );
        for error in [
            HandshakeError::MissingSession,
            HandshakeError::LimitExceeded(HandshakeLimit::Users { limit: 65_536 }),
        ] {
            assert_eq!(describe_handshake_error(&error), error.to_string());
        }
    }

    /// A commands receiver with its sender kept alive for the test's duration — `drive_connection`'s
    /// `select!` would otherwise see an immediately-`Err` `recv()` on a closed channel and spin.
    fn test_connection_commands() -> (async_channel::Sender<ConnectionCommand>, async_channel::Receiver<ConnectionCommand>)
    {
        async_channel::unbounded()
    }

    fn disconnected(cause: DisconnectCause) -> NetEvent {
        NetEvent::ServerDisconnected { cause, retry_in: None }
    }

    /// One connection as [`keep_connected`] runs it without reconnection: the cause as the last event.
    async fn drive_connection<S: AsyncRead + AsyncWrite + Unpin>(
        connection: Connection<S>,
        outcome: HandshakeOutcome,
        events: &async_channel::Sender<NetEvent>,
        commands: async_channel::Receiver<ConnectionCommand>,
        voice_setup: Option<VoiceSetup>,
        mut carried: Carried,
        audio: AudioHandles,
    ) {
        let cause = super::drive_connection(connection, outcome, events, commands, voice_setup, &mut carried, audio).await;
        events.send(disconnected(cause)).await.unwrap();
    }

    /// One attempt as the user starts it, its failure as an event.
    async fn attempt_with_deadline(
        params: ConnectParams,
        mut carried: Carried,
        trust: TrustInputs,
        events: async_channel::Sender<NetEvent>,
        commands: async_channel::Receiver<ConnectionCommand>,
        audio: AudioHandles,
        overall: std::time::Duration,
    ) {
        let attempt = connect_once_with_deadline(&params, &mut carried, trust, &events, commands, audio, overall).await;
        if let Attempt::Failed(cause) | Attempt::Ended { cause, .. } = attempt {
            events.send(disconnected(cause)).await.unwrap();
        }
    }

    fn test_carried() -> Carried {
        Carried { options: VoiceOptions::default(), auto_reconnect: false, ..Carried::test() }
    }

    fn no_audio() -> AudioHandles {
        AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }
    }

    /// A temporary pin store (review R3-03): no test reads or moves the developer's own trust file.
    struct TempTrust(crate::net::trust_store::tests::TestPath);

    impl TempTrust {
        fn new() -> Self {
            Self(crate::net::trust_store::tests::TestPath::new())
        }

        fn location(&self) -> TrustStoreLocation {
            self.0.location()
        }

        fn inputs(&self, roots: Option<Arc<RootCertStore>>) -> TrustInputs {
            TrustInputs {
                store: self.location(),
                roots,
                pending: None,
            }
        }

        /// The inputs of the attempt that follows an Accept with `decision`.
        fn after_accept(
            &self,
            roots: Option<Arc<RootCertStore>>,
            decision: TrustDecision,
        ) -> TrustInputs {
            TrustInputs {
                pending: Some(decision),
                ..self.inputs(roots)
            }
        }
    }

    /// X3: a server that accepts TCP but never speaks TLS used to leave the client "connecting"
    /// forever. The connect deadline must turn that into an ordinary disconnect with a reason.
    #[tokio::test]
    async fn run_connection_times_out_when_the_server_never_answers_the_tls_handshake() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let silent_server = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(std::time::Duration::from_secs(30)).await; // hold it open, say nothing
            drop(socket);
        });

        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let temp_trust = TempTrust::new();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let started = Instant::now();
        attempt_with_deadline(
            params,
            test_carried(),
            temp_trust.inputs(None),
            events_tx,
            commands_rx,
            no_audio(),
            std::time::Duration::from_millis(300),
        )
        .await;

        assert!(started.elapsed() < std::time::Duration::from_secs(10), "must give up at the deadline, not hang");
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(reason), .. } => {
                assert!(reason.contains("timed out"), "{reason}");
                assert!(reason.contains("TLS handshake"), "{reason}");
            }
            other => panic!("expected a ServerDisconnected with a reason, got {other:?}"),
        }
        silent_server.abort();
    }

    /// WP-L03: a refused TCP connect (nothing listens on the port) keeps STEP 9.2's text, now reported
    /// by librumble's `connect_host`.
    #[tokio::test]
    async fn run_connection_reports_a_refused_tcp_connect() {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        }; // dropped: the port is closed again
        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let temp_trust = TempTrust::new();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        attempt_with_deadline(
            params,
            test_carried(),
            temp_trust.inputs(None),
            events_tx,
            commands_rx,
            no_audio(),
            std::time::Duration::from_secs(10),
        )
        .await;
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(reason), .. } => {
                assert!(reason.starts_with(&format!("TCP connect to 127.0.0.1:{port} failed: ")), "{reason}");
            }
            other => panic!("expected a ServerDisconnected with a reason, got {other:?}"),
        }
    }

    /// WP-L03: a timeout names its stage; the time shown is rumble's overall promise when the overall
    /// deadline ended the stage, and the stage's own bound otherwise (the 25 s handshake bound).
    #[test]
    fn a_connect_timeout_names_the_stage_and_the_time_it_had() {
        let overall = std::time::Duration::from_secs(30);
        let by_deadline = ConnectError::TimedOut {
            stage: connect::ConnectStage::TlsHandshake,
            after: std::time::Duration::from_millis(29_990),
            overall: true,
        };
        assert_eq!(
            describe_connect_error("example.org", 64738, &by_deadline, overall),
            "Connection to example.org:64738 timed out (TLS handshake, no answer within 30 s)."
        );
        let handshake_bound = ConnectError::from(mumble_client::connection::EstablishError::TimedOut {
            after: Timeouts::default().handshake_bound(),
            overall: false,
        });
        assert_eq!(
            describe_connect_error("example.org", 64738, &handshake_bound, overall),
            "Connection to example.org:64738 timed out (Mumble handshake, no answer within 25 s)."
        );
        let resolve = ConnectError::TimedOut { stage: connect::ConnectStage::Resolve, after: overall, overall: false };
        assert_eq!(
            describe_connect_error("example.org", 64738, &resolve, overall),
            "Connection to example.org:64738 timed out (host name resolution, no answer within 30 s)."
        );
    }

    /// The non-timeout failures keep their STEP 5.4/9.2 texts; a handshake rejection still goes through
    /// `describe_handshake_error`.
    #[test]
    fn connect_failures_keep_their_texts() {
        let overall = std::time::Duration::from_secs(30);
        let refused = ConnectError::Tcp(std::io::Error::new(std::io::ErrorKind::ConnectionRefused, "refused"));
        assert_eq!(describe_connect_error("h", 1, &refused, overall), "TCP connect to h:1 failed: refused");
        let tls = ConnectError::Tls(std::io::Error::other("bad record"));
        assert_eq!(describe_connect_error("h", 1, &tls, overall), "TLS handshake failed: bad record");
        let rejected = ConnectError::Handshake(rejected(Some(RejectType::WrongServerPw), None));
        assert_eq!(describe_connect_error("h", 1, &rejected, overall), "Server connection rejected: Wrong password.");
        assert_eq!(describe_connect_error("h", 1, &ConnectError::NoAddress, overall), "Could not resolve h: no address found.");
    }

    /// Dead-connection detection: a server that keeps the socket open but stops answering TCP pings is
    /// dropped after `ping::MAX_IN_FLIGHT_PINGS` unanswered pings, like the original client. Runs on
    /// tokio's paused clock, so the ~25 s of ping intervals take no real time.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_disconnects_when_tcp_pings_go_unanswered() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            // Swallow every ping without answering, until the client hangs up.
            let mut pings = 0u32;
            while mumble_client::tcp::read_frame(&mut server_io).await.is_ok() {
                pings += 1;
            }
            pings
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, no_audio()).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(
            events_rx.recv().await.unwrap(),
            disconnected(DisconnectCause::Lost(Some("Server is not responding to TCP pings.".to_string())))
        );
        assert_eq!(server.await.unwrap(), ping::MAX_IN_FLIGHT_PINGS);
    }

    /// The other half of the keep-alive rule: a server that answers every ping stays connected well past
    /// the 25 s at which a silent one is dropped (`KeepAlive::on_pong` on every received `Ping`). Paused
    /// clock, like the test above.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_stays_connected_while_the_server_answers_pings() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            // Answer 12 pings (one minute of keep-alive), then hang up cleanly.
            let mut answered = 0u32;
            while answered < 12 {
                let frame = mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
                if frame.type_id == mumble_client::tcp::MessageType::Ping as u16 {
                    mumble_client::message::write_message(
                        &mut server_io,
                        mumble_client::tcp::MessageType::Ping,
                        &mumble_client::mumble_proto::tcp::Ping::default(),
                    )
                    .await
                    .unwrap();
                    answered += 1;
                }
            }
            answered
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, no_audio()).await;

        assert_eq!(server.await.unwrap(), 12);
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_replies_to_an_unexpected_crypt_setup_shape_over_tcp() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate

            // The handshake's initial key exchange (§6.1 point 4 shape 1) -- must arrive before
            // `ServerSync` to be captured into `HandshakeOutcome::crypt_setup` (`handshake.rs`'s own
            // read loop only accumulates state before that point).
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup {
                    key: Some(vec![1u8; 16]),
                    client_nonce: Some(vec![2u8; 16]),
                    server_nonce: Some(vec![3u8; 16]),
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            // §6.1 point 4 shape 3: neither `key`+`client_nonce`+`server_nonce` nor just
            // `server_nonce` -- an all-empty `CryptSetup` classifies as `UnexpectedShape`, which the
            // client should answer with its own current encrypt IV as `client_nonce`.
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup::default(),
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::CryptSetup(reply) => {
                    assert!(reply.key().is_none());
                    assert!(reply.server_nonce().is_none());
                    assert_eq!(reply.client_nonce().map(<[u8]>::len), Some(16));
                }
                other => panic!("expected a CryptSetup reply, got {other:?}"),
            }

            drop(server_io);
        });

        // Deliberately *not* awaited here: the server task blocks on reading the client's reply,
        // which only `drive_connection` below produces -- awaiting it now (before that runs) would
        // deadlock. `tokio::spawn` already started it running concurrently in the background; it's
        // joined below, once `drive_connection` has actually had a chance to react.
        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let voice_setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // WP-R02 part 2: the voice path reports the transport it starts on.
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::VoiceTransportChanged { server: String::new(), state: VoiceTransportState::Udp { confirmed: false }, transition: None }
        );
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 9.9 (WP-R03 D-5), end to end through `drive_connection`: voice plays only from sessions the
    /// server announced. Session 5 comes with the handshake, session 10 with a later `UserState`; session
    /// 9 is never announced; after `UserRemove` of 5, its voice no longer plays. Only announced sessions
    /// produce `TalkingChanged`.
    #[tokio::test]
    async fn drive_connection_plays_voice_only_from_announced_sessions() {
        use mumble_client::codec::{Encoder, Preset};
        use mumble_client::message::write_message;
        use mumble_client::mumble_proto::tcp::{CryptSetup, ServerSync, UserRemove, UserState};
        use mumble_client::mumble_proto::udp::{audio::Header, Audio};
        use mumble_client::tcp::MessageType;
        use tokio::io::DuplexStream;

        async fn announce(io: &mut DuplexStream, session: u32) {
            let user = UserState {
                session: Some(session),
                name: Some(format!("u{session}")),
                ..Default::default()
            };
            write_message(io, MessageType::UserState, &user)
                .await
                .unwrap();
        }
        async fn voice(
            io: &mut DuplexStream,
            encoder: &mut Encoder,
            sender_session: u32,
            frame: u64,
        ) {
            let pcm = vec![1000i16; crate::audio::FRAME_SAMPLES];
            let mut opus = vec![0u8; 960];
            let len = encoder.encode_i16(&pcm, &mut opus).unwrap();
            opus.truncate(len);
            let frame_number = frame * crate::audio::FRAME_NUMBER_STEP;
            let header = Some(Header::Context(0));
            let audio = Audio {
                header,
                sender_session,
                frame_number,
                opus_data: opus,
                ..Default::default()
            };
            let payload = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(audio));
            mumble_client::tcp::write_frame(io, MessageType::UdpTunnel as u16, &payload)
                .await
                .unwrap();
        }

        let (client_io, mut io) = tokio::io::duplex(64 * 1024);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut io).await.unwrap(); // Authenticate
            let key = |byte: u8| Some(vec![byte; 16]);
            let crypt = CryptSetup {
                key: key(1),
                client_nonce: key(2),
                server_nonce: key(3),
            };
            write_message(&mut io, MessageType::CryptSetup, &crypt)
                .await
                .unwrap();
            announce(&mut io, 5).await;
            announce(&mut io, 7).await;
            let sync = ServerSync {
                session: Some(7),
                ..Default::default()
            };
            write_message(&mut io, MessageType::ServerSync, &sync)
                .await
                .unwrap();

            let mut encoder = Encoder::new(
                mumble_client::codec::Channels::Mono,
                crate::audio::SAMPLE_RATE,
                Preset::Voip,
            )
            .unwrap();
            voice(&mut io, &mut encoder, 9, 0).await;
            voice(&mut io, &mut encoder, 5, 0).await;
            announce(&mut io, 10).await;
            voice(&mut io, &mut encoder, 10, 0).await;
            let remove = UserRemove {
                session: 5,
                ..Default::default()
            };
            write_message(&mut io, MessageType::UserRemove, &remove)
                .await
                .unwrap();
            voice(&mut io, &mut encoder, 5, 1).await;
            voice(&mut io, &mut encoder, 9, 1).await;
            // Several 20 ms pump ticks, so the talking changes are drained before the connection ends.
            tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            drop(io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials())
                .await
                .unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        let voice_setup = VoiceSetup {
            peer: "127.0.0.1:9".parse().unwrap(),
        };
        let mut local = test_carried();
        local.options.aec_enabled = false;
        local.transport.force_tcp = true;
        drive_connection(
            connection,
            outcome,
            &events_tx,
            commands_rx,
            Some(voice_setup),
            local,
            no_audio(),
        )
        .await;
        server.await.unwrap();

        let mut talking = Vec::new();
        while let Ok(event) = events_rx.try_recv() {
            if let NetEvent::TalkingChanged {
                session,
                talking: now_talking,
            } = event
            {
                talking.push((session, now_talking));
            }
        }
        let of = |wanted: u32| {
            talking
                .iter()
                .filter(|(session, _)| *session == wanted)
                .map(|(_, t)| *t)
                .collect::<Vec<_>>()
        };
        assert!(of(9).is_empty(), "never announced: {talking:?}");
        assert_eq!(
            of(5),
            vec![Some(HeardAs::Speech), None],
            "plays, stops at its UserRemove, and stays silent after it"
        );
        assert_eq!(
            of(10).first(),
            Some(&Some(HeardAs::Speech)),
            "announced by a later UserState: {talking:?}"
        );
    }

    #[tokio::test]
    async fn drive_connection_reports_connect_then_clean_disconnect() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io); // clean EOF
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// Bugfix: `ServerSync.welcome_text` (already decoded by `librumble` into `HandshakeOutcome`, never
    /// read by `rumble` before this) must surface as a `NetEvent::WelcomeText`, right after
    /// `ServerConnected`.
    #[tokio::test]
    async fn drive_connection_reports_a_nonempty_welcome_text_from_the_handshake() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync {
                    session: Some(7),
                    welcome_text: Some("<b>hi</b>".to_string()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::WelcomeText("<b>hi</b>".to_string()));
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// An empty (but present, `Some("")`) welcome text must not produce a `NetEvent::WelcomeText` at
    /// all — mirrors the original client's own `!str.isEmpty()` guard (`Messages.cpp:137`/`202`).
    #[tokio::test]
    async fn drive_connection_does_not_report_an_empty_welcome_text() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), welcome_text: Some(String::new()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // No WelcomeText in between — straight to InitialSyncComplete.
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// `ServerConfig.welcome_text` (arriving over the ongoing connection, not just the handshake) must
    /// also surface — the original client reads it from both places (`msgServerSync`/`msgServerConfig`).
    #[tokio::test]
    async fn drive_connection_reports_a_welcome_text_arriving_via_server_config() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerConfig,
                &mumble_client::mumble_proto::tcp::ServerConfig { welcome_text: Some("hello".to_string()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::WelcomeText("hello".to_string()));
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerConfig(config) => assert_eq!(config.welcome_text.as_deref(), Some("hello")),
            other => panic!("expected ServerConfig, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_reports_disconnect_with_a_reason_on_stream_error() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync {
                    session: Some(1),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            // A frame tagged as a known, decoded type (`Ping`) whose payload isn't valid protobuf:
            // triggers `MessageError::Decode`, unlike a mid-frame EOF (which `next_event` treats as a
            // clean `Closed`, not an error).
            mumble_client::tcp::write_frame(&mut server_io, mumble_client::tcp::MessageType::Ping as u16, &[0xFF, 0xFF])
                .await
                .unwrap();
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::ServerConnected { session: 1 }
        );
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::InitialSyncComplete
        );
        match events_rx.recv().await.unwrap() {
            NetEvent::ServerDisconnected { cause: DisconnectCause::Lost(Some(_)), .. } => {}
            other => panic!("expected ServerDisconnected with a reason, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn drive_connection_replays_the_initial_handshake_roster_burst() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ChannelState,
                &mumble_client::mumble_proto::tcp::ChannelState {
                    channel_id: Some(0),
                    name: Some("Root".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserState,
                &mumble_client::mumble_proto::tcp::UserState {
                    session: Some(7),
                    name: Some("alice".into()),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        match events_rx.recv().await.unwrap() {
            NetEvent::ChannelState(cs) => assert_eq!(cs.name.as_deref(), Some("Root")),
            other => panic!("expected ChannelState, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::UserState(us) => assert_eq!(us.name.as_deref(), Some("alice")),
            other => panic!("expected UserState, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    #[tokio::test]
    async fn drive_connection_forwards_live_roster_and_permission_denied_updates() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserState,
                &mumble_client::mumble_proto::tcp::UserState { session: Some(9), channel_id: Some(3), ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::UserRemove,
                &mumble_client::mumble_proto::tcp::UserRemove { session: 9, ..Default::default() },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ChannelRemove,
                &mumble_client::mumble_proto::tcp::ChannelRemove { channel_id: 3 },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::PermissionDenied,
                &mumble_client::mumble_proto::tcp::PermissionDenied { reason: Some("no".into()), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        server.await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = test_connection_commands();
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        match events_rx.recv().await.unwrap() {
            NetEvent::UserState(us) => assert_eq!(us.channel_id, Some(3)),
            other => panic!("expected UserState, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::UserRemove(ur) => assert_eq!(ur.session, 9),
            other => panic!("expected UserRemove, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::ChannelRemove(cr) => assert_eq!(cr.channel_id, 3),
            other => panic!("expected ChannelRemove, got {other:?}"),
        }
        match events_rx.recv().await.unwrap() {
            NetEvent::PermissionDenied(pd) => assert_eq!(pd.reason.as_deref(), Some("no")),
            other => panic!("expected PermissionDenied, got {other:?}"),
        }
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    enum ServerAnswer {
        Permissions(PermissionQuery),
        Stats(Box<tcp::UserStats>),
        Bans(BanList),
        Rules(tcp::Acl),
        Names(tcp::QueryUsers),
        Users(UserList),
        Denied(PermissionDenied),
    }

    /// Runs a connection against a server that sends `sync`, reads one message per command in `commands`, sends
    /// `answers`, and hangs up. Returns what the server read and the events the UI got.
    async fn exchange(
        sync: mumble_client::mumble_proto::tcp::ServerSync,
        commands: Vec<ConnectionCommand>,
        answers: Vec<ServerAnswer>,
    ) -> (Vec<Message>, Vec<NetEvent>) {
        exchange_and_follow_up(sync, commands, answers, 0).await
    }

    /// Like [`exchange`], but the server waits for `followed_up` more messages after its answers.
    async fn exchange_and_follow_up(
        sync: mumble_client::mumble_proto::tcp::ServerSync,
        commands: Vec<ConnectionCommand>,
        answers: Vec<ServerAnswer>,
        followed_up: usize,
    ) -> (Vec<Message>, Vec<NetEvent>) {
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let expected = commands.len();
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let mut read = Vec::new();
            for _ in 0..expected {
                read.push(mumble_client::message::read_message(&mut server_io).await.unwrap());
            }
            for answer in answers {
                match answer {
                    ServerAnswer::Permissions(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::PermissionQuery, &answer).await.unwrap();
                    }
                    ServerAnswer::Stats(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::UserStats, &*answer).await.unwrap();
                    }
                    ServerAnswer::Bans(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::BanList, &answer).await.unwrap();
                    }
                    ServerAnswer::Rules(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::Acl, &answer).await.unwrap();
                    }
                    ServerAnswer::Names(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::QueryUsers, &answer).await.unwrap();
                    }
                    ServerAnswer::Users(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::UserList, &answer).await.unwrap();
                    }
                    ServerAnswer::Denied(answer) => {
                        mumble_client::message::write_message(&mut server_io, MessageType::PermissionDenied, &answer).await.unwrap();
                    }
                }
            }
            for _ in 0..followed_up {
                read.push(mumble_client::message::read_message(&mut server_io).await.unwrap());
            }
            read
        });

        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        for command in commands {
            commands_tx.send(command).await.unwrap();
        }
        let local = Carried {
            options: VoiceOptions { aec_enabled: false, ..Default::default() },
            self_audio: SelfAudioState::default(),
            transport: TransportStart::default(),
            auto_reconnect: false,
            ..Carried::test()
        };
        let audio = AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() };
        drive_connection(connection, outcome, &events_tx, commands_rx, None, local, audio).await;
        drop(events_tx);
        let mut events = Vec::new();
        while let Ok(event) = events_rx.recv().await {
            events.push(event);
        }
        (server.await.unwrap(), events)
    }

    #[tokio::test]
    async fn my_avatar_comment_and_registration_are_sent_about_myself() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![ConnectionCommand::SetMyAvatar(vec![1, 2]), ConnectionCommand::SetMyAvatar(Vec::new()), ConnectionCommand::SetMyComment("<b>hi</b>".into()), ConnectionCommand::RegisterMyself];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        let about_me = |state| Message::UserState(UserState { session: Some(7), ..state });
        assert_eq!(
            read,
            [
                about_me(UserState { texture: Some(vec![1, 2]), ..Default::default() }),
                about_me(UserState { texture: Some(Vec::new()), ..Default::default() }),
                about_me(UserState { comment: Some("<b>hi</b>".into()), ..Default::default() }),
                about_me(UserState { user_id: Some(0), ..Default::default() }),
            ]
        );
    }

    #[tokio::test]
    async fn a_password_joins_the_present_rules() {
        let sync = || tcp::ServerSync { session: Some(7), ..Default::default() };
        let set = || ConnectionCommand::ChangeAccessRules { channel_id: 3, change: RulesChange::Password(Token::new("word")) };
        let present = || {
            let friends = tcp::acl::ChanAcl { group: Some("friends".into()), inherited: Some(false), ..Default::default() };
            tcp::Acl { channel_id: 3, acls: vec![friends], ..Default::default() }
        };
        let (read, events) = exchange_and_follow_up(sync(), vec![set()], vec![ServerAnswer::Rules(present())], 2).await;
        let [Message::Acl(question), Message::Acl(change), Message::Acl(again)] = read.as_slice() else { panic!("{read:?}") };
        assert!(question.query() && question.acls.is_empty() && again == question);
        assert!(!change.query() && change.acls.len() == 3 && change.acls[0].group() == "friends");
        assert!(!events.iter().any(|event| matches!(event, NetEvent::AccessRules(_))), "the server has not said what it made of it");

        // Refused: the password must not join rules that arrive later.
        let denied = PermissionDenied { permission: Some(Permissions::WRITE.bits()), ..Default::default() };
        let (read, events) = exchange(sync(), vec![set()], vec![ServerAnswer::Denied(denied), ServerAnswer::Rules(present())]).await;
        assert_eq!(read.len(), 1);
        assert!(events.contains(&NetEvent::AccessRules(RulesAnswer::Present(present().into()))));
    }

    #[tokio::test]
    async fn a_registered_user_is_found_by_name() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let answer = tcp::QueryUsers { ids: vec![12], names: vec!["Bob".into()] };
        let (read, events) = exchange(sync, vec![ConnectionCommand::FindRegisteredUser("bob".into())], vec![ServerAnswer::Names(answer)]).await;
        assert_eq!(read, [Message::QueryUsers(tcp::QueryUsers { ids: Vec::new(), names: vec!["bob".into()] })]);
        assert!(events.contains(&NetEvent::RegisteredNames(vec![(12, "Bob".into())])));
    }

    #[tokio::test]
    async fn a_ban_joins_the_present_list_and_then_kicks() {
        let sync = || tcp::ServerSync { session: Some(7), ..Default::default() };
        let ban = || {
            let start = chrono::DateTime::UNIX_EPOCH;
            let ban = NewBan { address: None, certificate: Some("ab".into()), name: "bob".into(), reason: "spam".into(), start, duration: None };
            ConnectionCommand::ChangeBans(BanChange::Add { ban: ban.into(), kick: Some(4) })
        };
        let present = tcp::ban_list::BanEntry { hash: Some("cd".into()), ..Default::default() };
        let answers = vec![ServerAnswer::Bans(BanList { bans: vec![present.clone()], query: None })];
        let (read, _) = exchange_and_follow_up(sync(), vec![ban()], answers, 3).await;
        let [Message::BanList(question), Message::BanList(list), Message::UserRemove(kick), Message::BanList(again)] = read.as_slice() else { panic!("{read:?}") };
        assert!(question.query() && question.bans.is_empty() && again == question);
        assert!(!list.query() && list.bans.len() == 2 && list.bans[0] == present);
        assert_eq!((kick.session, kick.reason(), kick.ban()), (4, "spam", false));

        // Refused: the ban must not join a list that arrives later.
        let denied = PermissionDenied { permission: Some(Permissions::BAN.bits()), ..Default::default() };
        let answers = vec![ServerAnswer::Denied(denied), ServerAnswer::Bans(BanList::default()), ServerAnswer::Permissions(PermissionQuery::default())];
        let (read, events) = exchange(sync(), vec![ban()], answers).await;
        assert_eq!(read.len(), 1);
        assert!(events.contains(&NetEvent::BanList(Vec::new())));
    }

    #[tokio::test]
    async fn registered_users_are_asked_for_again_after_a_change() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let amy = tcp::user_list::User { user_id: 3, name: Some("amy".into()), ..Default::default() };
        let answers = vec![ServerAnswer::Users(UserList { users: vec![amy] })];
        let commands = vec![ConnectionCommand::ChangeRegistration(RegistrationChange::Remove(vec![4]))];
        let (client_reads, events) = exchange_and_follow_up(sync, commands, answers, 1).await;
        let [Message::UserList(change), Message::UserList(question)] = client_reads.as_slice() else { panic!("{client_reads:?}") };
        assert!(change.users.len() == 1 && question.users.is_empty());
        let amy = RegisteredUser { id: 3, name: "amy".into(), last_seen: None, last_channel: None };
        assert!(events.contains(&NetEvent::RegisteredUsers(vec![amy])));
    }

    #[tokio::test]
    async fn others_are_registered_and_lose_their_content() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![
            ConnectionCommand::RegisterUser(4),
            ConnectionCommand::RemoveContent { session: 4, content: UserContent::Comment },
            ConnectionCommand::RemoveContent { session: 4, content: UserContent::Avatar },
        ];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        let about = |state: UserState| Message::UserState(UserState { session: Some(4), ..state });
        assert_eq!(
            read,
            [
                about(UserState { user_id: Some(0), ..Default::default() }),
                about(UserState { comment: Some(String::new()), ..Default::default() }),
                about(UserState { texture: Some(Vec::new()), ..Default::default() }),
            ]
        );
    }

    #[tokio::test]
    async fn channels_are_added_edited_linked_and_removed() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let new = NewChannel { parent: 1, name: "Hall".into(), description: String::new(), position: -1, max_users: 0, temporary: true };
        let edit = ChannelEdit { parent: Some(2), position: Some(3), ..Default::default() };
        let commands = vec![
            ConnectionCommand::AddChannel(new),
            ConnectionCommand::EditChannel { channel_id: 5, edit },
            ConnectionCommand::LinkChannels { channel_id: 5, other: 1 },
            ConnectionCommand::UnlinkChannels { channel_id: 5, others: vec![1, 2] },
            ConnectionCommand::RemoveChannel(5),
        ];
        let (read, _) = exchange(sync, commands, Vec::new()).await;
        assert_eq!(
            read,
            [
                Message::ChannelState(ChannelState {
                    parent: Some(1),
                    name: Some("Hall".into()),
                    description: Some(String::new()),
                    position: Some(-1),
                    max_users: Some(0),
                    temporary: Some(true),
                    ..Default::default()
                }),
                Message::ChannelState(ChannelState { channel_id: Some(5), parent: Some(2), position: Some(3), ..Default::default() }),
                Message::ChannelState(ChannelState { channel_id: Some(5), links_add: vec![1], ..Default::default() }),
                Message::ChannelState(ChannelState { channel_id: Some(5), links_remove: vec![1, 2], ..Default::default() }),
                Message::ChannelRemove(ChannelRemove { channel_id: 5 }),
            ]
        );
    }

    #[tokio::test]
    async fn content_and_statistics_are_asked_for_and_the_statistics_reach_the_ui() {
        let sync = tcp::ServerSync { session: Some(7), ..Default::default() };
        let commands = vec![
            ConnectionCommand::RequestContent(ContentRequest::Avatars(vec![1, 2])),
            ConnectionCommand::RequestContent(ContentRequest::Comment(1)),
            ConnectionCommand::RequestContent(ContentRequest::Description(5)),
            ConnectionCommand::RequestUserStats { session: 1, scope: StatsScope::Everything },
            ConnectionCommand::RequestUserStats { session: 1, scope: StatsScope::Counters },
        ];
        // The second answer names nobody and is dropped.
        let answers = vec![
            ServerAnswer::Stats(Box::new(tcp::UserStats { session: Some(1), onlinesecs: Some(3), ..Default::default() })),
            ServerAnswer::Stats(Box::default()),
        ];
        let (read, events) = exchange(sync, commands, answers).await;
        match &read[..] {
            [Message::RequestBlob(avatars), Message::RequestBlob(comment), Message::RequestBlob(description), Message::UserStats(full), Message::UserStats(counters)] => {
                assert_eq!(*avatars, RequestBlob { session_texture: vec![1, 2], ..Default::default() });
                assert_eq!(*comment, RequestBlob { session_comment: vec![1], ..Default::default() });
                assert_eq!(*description, RequestBlob { channel_description: vec![5], ..Default::default() });
                assert_eq!((full.session, full.stats_only()), (Some(1), false));
                assert_eq!((counters.session, counters.stats_only()), (Some(1), true));
            }
            other => panic!("unexpected messages: {other:?}"),
        }
        let answers: Vec<_> = events.iter().filter(|event| matches!(event, NetEvent::UserStats { .. })).collect();
        let stats = UserStats { online: Some(std::time::Duration::from_secs(3)), ..Default::default() };
        assert_eq!(answers, [&NetEvent::UserStats { session: 1, stats: Box::new(stats) }]);
    }

    #[tokio::test]
    async fn permissions_are_asked_for_and_the_answers_reach_the_ui() {
        let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), permissions: Some(0x1_0004), ..Default::default() };
        let answers = vec![
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(3), permissions: Some(0x4), flush: None }),
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(3), permissions: Some(0x204), flush: Some(true) }),
            ServerAnswer::Permissions(PermissionQuery { channel_id: Some(4), permissions: None, flush: None }),
        ];
        let (read, events) = exchange(sync, vec![ConnectionCommand::QueryPermissions(3)], answers).await;
        match &read[..] {
            [Message::PermissionQuery(query)] => assert_eq!((query.channel_id, query.permissions, query.flush), (Some(3), None, None)),
            other => panic!("expected one PermissionQuery, got {other:?}"),
        }
        let granted = |channel_id, permissions| NetEvent::PermissionsGranted { channel_id, permissions };
        assert_eq!(
            events,
            vec![
                NetEvent::ServerConnected { session: 7 },
                granted(0, Permissions::KICK | Permissions::ENTER),
                NetEvent::InitialSyncComplete,
                granted(3, Permissions::ENTER),
                NetEvent::PermissionsDropped,
                granted(3, Permissions::ENTER | Permissions::TEXT_MESSAGE),
                disconnected(DisconnectCause::Lost(None)),
            ]
        );
    }

    /// A server that sends `channels` and `me` during the handshake; then `after`, and hangs up. Returns what the
    /// client sent after the handshake, how the connection ended, and what it left for the next one.
    async fn return_to(last: LastChannel, me: UserState, after: Option<UserRemove>) -> (Vec<Message>, DisconnectCause, Carried) {
        connect_again(Carried { channel: Some(last), ..Carried::test() }, me, after, Vec::new()).await
    }

    /// [`return_to`] with everything the last connection left, and with `commands` of the user.
    async fn connect_again(
        mut carried: Carried,
        me: UserState,
        after: Option<UserRemove>,
        commands: Vec<ConnectionCommand>,
    ) -> (Vec<Message>, DisconnectCause, Carried) {
        use mumble_client::mumble_proto::tcp::ServerSync;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            for (id, name, can_enter) in [(0, "Root", true), (3, "Lounge", true), (4, "Staff", false)] {
                let channel = ChannelState { channel_id: Some(id), name: Some(name.into()), can_enter: Some(can_enter), ..Default::default() };
                mumble_client::message::write_message(&mut server_io, MessageType::ChannelState, &channel).await.unwrap();
            }
            mumble_client::message::write_message(&mut server_io, MessageType::UserState, &me).await.unwrap();
            let sync = ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            if let Some(remove) = after {
                mumble_client::message::write_message(&mut server_io, MessageType::UserRemove, &remove).await.unwrap();
            }
            let read = tokio::time::timeout(std::time::Duration::from_millis(200), mumble_client::message::read_message(&mut server_io)).await;
            read.into_iter().map(Result::unwrap).collect::<Vec<_>>()
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        for command in commands {
            commands_tx.try_send(command).unwrap();
        }
        let cause = super::drive_connection(connection, outcome, &events_tx, commands_rx, None, &mut carried, no_audio()).await;
        (server.await.unwrap(), cause, carried)
    }

    fn channel(id: u32, name: &str) -> LastChannel {
        LastChannel { id, name: name.into() }
    }

    #[tokio::test]
    async fn a_new_connection_goes_back_to_the_last_channel_if_it_can() {
        let me = UserState { session: Some(7), name: Some("me".into()), channel_id: Some(0), ..Default::default() };
        let (sent, cause, carried) = return_to(channel(3, "Lounge"), me.clone(), None).await;
        match &sent[..] {
            [Message::UserState(state)] => assert_eq!((state.session, state.channel_id), (Some(7), Some(3))),
            other => panic!("expected one move, got {other:?}"),
        }
        assert_eq!(cause, DisconnectCause::Lost(None));
        assert_eq!(carried.channel, Some(channel(0, "Root")), "the server never confirmed the move");

        let there = UserState { channel_id: Some(3), ..me.clone() };
        let (sent, _, carried) = return_to(channel(3, "Lounge"), there, None).await;
        assert!(sent.is_empty(), "already there: {sent:?}");
        assert_eq!(carried.channel, Some(channel(3, "Lounge")));

        for last in [channel(4, "Staff"), channel(3, "Renamed"), channel(9, "Gone")] {
            let (sent, _, _) = return_to(last.clone(), me.clone(), None).await;
            assert!(sent.is_empty(), "{last:?}: {sent:?}");
        }
    }

    #[test]
    fn a_held_key_that_reaches_nobody_does_not_fall_back_to_the_channel() {
        let mut targets = VoiceTargets::default();
        assert_eq!(destination_for(None, &mut targets), (Destination::Channel, None));
        assert_eq!(destination_for(Some(Audience::default()), &mut targets), (Destination::Nobody, None));
        let anna = Audience { sessions: [5].into(), ..Default::default() };
        let (destination, message) = destination_for(Some(anna.clone()), &mut targets);
        assert_eq!(destination, Destination::Audience { number: 1, heard_as: HeardAs::Whisper });
        assert!(message.is_some());

        let mut carried = Carried::test();
        carried.remember(&ConnectionCommand::SetAudience(Some(anna)));
        assert!(carried.held.whisper, "the next connection starts silent");
        carried.remember(&ConnectionCommand::SetAudience(None));
        assert!(!carried.held.whisper);
    }

    #[tokio::test]
    async fn listened_channels_and_their_volume_reach_the_server() {
        let me = UserState { session: Some(7), name: Some("me".into()), channel_id: Some(0), listening_channel_add: vec![4], ..Default::default() };
        let listened = vec![ListenedChannel { channel: channel(3, "Lounge"), volume: 0.5 }];
        let (sent, _, carried) = connect_again(Carried { listened, ..Carried::test() }, me.clone(), None, Vec::new()).await;
        match &sent[..] {
            [Message::UserState(state)] => {
                assert_eq!((state.session, &state.listening_channel_add[..]), (Some(7), &[3][..]));
                assert_eq!(state.listening_volume_adjustment, [listening_volume(3, 0.5)]);
            }
            other => panic!("expected one request, got {other:?}"),
        }
        assert_eq!(carried.listened, [ListenedChannel { channel: channel(4, "Staff"), volume: 1.0 }], "what the server confirmed");

        let command = ConnectionCommand::SetListeningVolume { channel_id: 4, volume: 0.25 };
        let (sent, _, _) = connect_again(Carried::test(), me, None, vec![command]).await;
        match &sent[..] {
            [Message::UserState(state)] => {
                assert_eq!((state.session, &state.listening_volume_adjustment[..]), (Some(7), &[listening_volume(4, 0.25)][..]));
            }
            other => panic!("expected the volume, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn tokens_change_and_the_connection_is_described_while_it_runs() {
        use mumble_client::mumble_proto::tcp::ServerSync;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            let sync = ServerSync { session: Some(7), max_bandwidth: Some(72_000), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let message = mumble_client::message::read_message(&mut server_io).await.unwrap();
            (message, server_io)
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        let tokens = AccessTokens::from_lines("staff\nmusic");
        let (answer, answers) = async_channel::unbounded();
        commands_tx.try_send(ConnectionCommand::DescribeConnection(answer)).unwrap();
        commands_tx.try_send(ConnectionCommand::SetAccessTokens(tokens.clone())).unwrap();
        let mut carried = Carried::test();
        let running = super::drive_connection(connection, outcome, &events_tx, commands_rx, None, &mut carried, no_audio());
        let (_, report) = tokio::join!(running, async {
            let report = answers.recv().await.unwrap();
            let (message, _hang_up) = server.await.unwrap();
            let Message::Authenticate(sent) = message else { panic!("expected the tokens, got {message:?}") };
            assert_eq!((sent.tokens.len(), sent.tokens[0].as_str(), sent.username.as_deref()), (2, "staff", None));
            report
        });
        assert_eq!((report.max_bandwidth, report.voice_bandwidth, report.transport), (Some(72_000), None, None));
        assert_eq!(carried.tokens, tokens, "the next connection logs in with them");
    }

    #[tokio::test]
    async fn a_kick_is_told_from_a_lost_connection() {
        let me = UserState { session: Some(7), channel_id: Some(0), ..Default::default() };
        for (session, ban, expected) in [
            (7, Some(false), DisconnectCause::Removed { ban: false }),
            (7, Some(true), DisconnectCause::Removed { ban: true }),
            (8, Some(true), DisconnectCause::Lost(None)),
        ] {
            let kick = UserRemove { session, ban, ..Default::default() };
            let (_, cause, _) = return_to(channel(0, "Root"), me.clone(), Some(kick)).await;
            assert_eq!(cause, expected);
        }
    }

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
    fn the_next_connection_starts_with_the_choices_made_during_this_one() {
        let mut carried = Carried::test();
        for command in [
            ConnectionCommand::SetSelfMute(true),
            ConnectionCommand::SetSelfDeaf(true),
            ConnectionCommand::SetForceTcp(true),
            ConnectionCommand::SetAutoReconnect(false),
        ] {
            carried.remember(&command);
        }
        assert_eq!(carried.self_audio, SelfAudioState { mute: true, deaf: true });
        assert!(carried.transport.force_tcp);
        assert!(!carried.auto_reconnect);
    }

    /// B1 of WP-R04: a mute can be lifted, and only what silences the user is sent.
    #[tokio::test]
    async fn lifting_a_mute_sends_only_what_silences_the_user() {
        let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
        let lift = |mute, suppress| ConnectionCommand::SetUserMute { session: 9, change: MuteChange::Lift { mute, suppress } };
        let (read, _) = exchange(sync, vec![lift(true, false), lift(false, true), lift(true, true)], Vec::new()).await;
        let sent: Vec<_> = read
            .into_iter()
            .map(|message| match message {
                Message::UserState(state) => (state.session, state.mute, state.suppress),
                other => panic!("expected UserState, got {other:?}"),
            })
            .collect();
        assert_eq!(sent, vec![(Some(9), Some(false), None), (Some(9), None, Some(false)), (Some(9), Some(false), Some(false))]);
    }

    #[tokio::test]
    async fn connection_command_move_to_channel_is_sent_as_a_user_state_delta() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            // The next message the client writes should be the UserState delta `MoveToChannel` produces.
            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.channel_id, Some(12));
                    assert_eq!(user_state.self_mute, None);
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io); // ends the client's `next_event` loop with a clean EOF
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::MoveToChannel(12)).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// Review M9: a self-muted (or deafened) user's state reaches the server right after `ServerSync`,
    /// from the network thread itself, before any UI round trip.
    #[tokio::test]
    async fn the_initial_self_audio_state_is_sent_before_the_roster_burst() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.self_mute, Some(true), "deafened implies muted");
                    assert_eq!(user_state.self_deaf, Some(true));
                }
                other => panic!("expected UserState, got {other:?}"),
            }
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, _events_rx) = async_channel::unbounded();
        let (_commands_tx, commands_rx) = async_channel::unbounded();
        let self_audio = SelfAudioState { mute: false, deaf: true };
        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { self_audio, auto_reconnect: false, ..Carried::test() }, no_audio()).await;
        server.await.unwrap();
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

    #[tokio::test]
    async fn connection_command_send_text_message_is_sent_as_a_text_message() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.channel_id, vec![3]);
                    assert_eq!(text_message.message, "<b>hi</b>");
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SendTextMessage { channel_id: 3, html: "<b>hi</b>".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::KickUser` is sent as a `UserRemove` with `ban: Some(false)`.
    #[tokio::test]
    async fn connection_command_kick_user_is_sent_as_a_user_remove_with_ban_false() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserRemove(user_remove) => {
                    assert_eq!(user_remove.session, 9);
                    assert_eq!(user_remove.reason.as_deref(), Some("spamming"));
                    assert_eq!(user_remove.ban, Some(false));
                }
                other => panic!("expected UserRemove, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::KickUser { session: 9, reason: "spamming".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::MoveUserToChannel` targets the given `session`, distinct from
    /// `MoveToChannel` (which always targets `my_session`).
    #[tokio::test]
    async fn connection_command_move_user_to_channel_targets_the_given_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(9));
                    assert_eq!(user_state.channel_id, Some(0));
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::MoveUserToChannel { session: 9, channel_id: 0 }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::BanUser` is the same wire shape as `KickUser` with `ban: Some(true)`.
    #[tokio::test]
    async fn connection_command_ban_user_is_sent_as_a_user_remove_with_ban_true() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserRemove(user_remove) => {
                    assert_eq!(user_remove.session, 9);
                    assert_eq!(user_remove.ban, Some(true));
                }
                other => panic!("expected UserRemove, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::BanUser { session: 9, reason: "abuse".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SetUserMute` targets the given `session`, never `my_session` —
    /// the distinction from `SetSelfMute` that makes this an admin action on someone else.
    #[tokio::test]
    async fn connection_command_set_user_mute_targets_the_given_session_not_my_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(9));
                    assert_eq!(user_state.mute, Some(true));
                    assert_eq!(user_state.self_mute, None);
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SetUserMute { session: 9, change: MuteChange::Mute }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::ToggleChannelListening` always targets the local user's own
    /// session (`my_session`) — "I am now listening," never something done to another user.
    #[tokio::test]
    async fn connection_command_toggle_channel_listening_targets_my_session() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::UserState(user_state) => {
                    assert_eq!(user_state.session, Some(7));
                    assert_eq!(user_state.listening_channel_add, vec![12]);
                    assert!(user_state.listening_channel_remove.is_empty());
                }
                other => panic!("expected UserState, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::ToggleChannelListening { channel_id: 12, listening: true }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SendPrivateMessage` populates `TextMessage.session`, never
    /// `channel_id` — the wire-level distinction between a private message and a channel one.
    #[tokio::test]
    async fn connection_command_send_private_message_targets_sessions_not_a_channel() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.session, vec![9]);
                    assert!(text_message.channel_id.is_empty());
                    assert_eq!(text_message.message, "hi there");
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx.send(ConnectionCommand::SendPrivateMessage { sessions: vec![9], html: "hi there".into() }).await.unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 8.1: `ConnectionCommand::SendChannelMessage { recursive: true, .. }` populates `tree_id`
    /// instead of `channel_id` — the wire-level "also send to sub-channels" flag.
    #[tokio::test]
    async fn connection_command_send_channel_message_recursive_sets_tree_id() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();

            match mumble_client::message::read_message(&mut server_io).await.unwrap() {
                Message::TextMessage(text_message) => {
                    assert_eq!(text_message.tree_id, vec![3]);
                    assert!(text_message.channel_id.is_empty());
                }
                other => panic!("expected TextMessage, got {other:?}"),
            }

            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx
            .send(ConnectionCommand::SendChannelMessage { channel_id: 3, html: "hi all".into(), recursive: true })
            .await
            .unwrap();

        drive_connection(connection, outcome, &events_tx, commands_rx, None, Carried { auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    /// STEP 7.1: `ConnectionCommand::UpdateVoiceOptions` reaching a connection that actually has a live
    /// `VoicePath` (unlike every other test above, which passes `voice_setup: None`) must not error or
    /// hang the connection — proves the wiring in `drive_connection`'s `connection_commands` arm
    /// actually calls `VoicePath::update_options` instead of, say, mismatching a type and failing to
    /// compile only for the `None` path tests to hide it. `VoicePath::update_options`'s own effect on
    /// `TransmitMode`/DSP config is unit-tested directly in `net::voice`.
    #[tokio::test]
    async fn connection_command_update_voice_options_does_not_disrupt_a_live_voice_path() {
        let (client_io, mut server_io) = tokio::io::duplex(4096);

        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::CryptSetup,
                &mumble_client::mumble_proto::tcp::CryptSetup {
                    key: Some(vec![1u8; 16]),
                    client_nonce: Some(vec![2u8; 16]),
                    server_nonce: Some(vec![3u8; 16]),
                },
            )
            .await
            .unwrap();
            mumble_client::message::write_message(
                &mut server_io,
                mumble_client::tcp::MessageType::ServerSync,
                &mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() },
            )
            .await
            .unwrap();
            drop(server_io);
        });

        let (connection, outcome) =
            Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();

        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = async_channel::unbounded();
        commands_tx
            .send(ConnectionCommand::UpdateVoiceOptions(VoiceOptions { transmit_mode: TransmitMode::Continuous, ..Default::default() }))
            .await
            .unwrap();

        let voice_setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), Carried { options: VoiceOptions { transmit_mode: TransmitMode::Ptt, aec_enabled: false, ..Default::default() }, auto_reconnect: false, ..Carried::test() }, AudioHandles { endpoints: None, level_stats: std::sync::Arc::default(), output: OutputVolume::default() }).await;
        server.await.unwrap();

        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::ServerConnected { session: 7 });
        // WP-R02 part 2: the voice path reports the transport it starts on.
        assert_eq!(
            events_rx.recv().await.unwrap(),
            NetEvent::VoiceTransportChanged { server: String::new(), state: VoiceTransportState::Udp { confirmed: false }, transition: None }
        );
        assert_eq!(events_rx.recv().await.unwrap(), NetEvent::InitialSyncComplete);
        assert_eq!(events_rx.recv().await.unwrap(), disconnected(DisconnectCause::Lost(None)));
    }

    // ---------------------------------------------------------------------------------------------
    // WP-R02 part 2: the voice transport policy wired into `drive_connection` (paused clock)
    // ---------------------------------------------------------------------------------------------

    /// One scripted connection for the transport tests: a Murmur stand-in on a duplex TCP stream and a
    /// loopback UDP socket, driven on tokio's paused clock (the 5 s keep-alive ticks take no real time).
    struct TransportRig {
        /// Whether the server counts and echoes our UDP datagrams at this time since the start (it always
        /// reads them, to record what arrived).
        udp_works: fn(std::time::Duration) -> bool,
        /// When the server hangs up (and the test ends).
        end: std::time::Duration,
        force_tcp: bool,
        udp_known_broken: bool,
        /// A server older than 1.5 (legacy voice format).
        legacy_server: bool,
        /// When 100 ms of speech is captured (Continuous transmission).
        speech_at: Vec<std::time::Duration>,
        transmit_mode: TransmitMode,
        held: HeldKeys,
        echo_test: bool,
        commands: Vec<(std::time::Duration, ConnectionCommand)>,
    }

    impl Default for TransportRig {
        fn default() -> Self {
            Self {
                udp_works: |_| true,
                end: std::time::Duration::from_secs(60),
                force_tcp: false,
                udp_known_broken: false,
                legacy_server: false,
                speech_at: Vec::new(),
                transmit_mode: TransmitMode::Continuous,
                held: HeldKeys::default(),
                echo_test: false,
                commands: Vec::new(),
            }
        }
    }

    /// What the server saw and the client reported, in milliseconds since the start.
    #[derive(Debug, Default)]
    struct TransportSeen {
        tcp_pings: Vec<u64>,
        udp_datagrams: Vec<u64>,
        udp_pings: Vec<u64>,
        udp_audio: Vec<u64>,
        tunnel_pings: Vec<u64>,
        tunnel_audio: Vec<u64>,
        transport_events: Vec<(u64, VoiceTransportState, Option<TransportTransition>)>,
    }

    impl TransportSeen {
        fn count_between(times: &[u64], from_ms: u64, to_ms: u64) -> usize {
            times.iter().filter(|&&t| (from_ms..to_ms).contains(&t)).count()
        }
    }

    const RIG_KEY: [u8; 16] = [1; 16];
    const RIG_CLIENT_NONCE: [u8; 16] = [2; 16];
    const RIG_SERVER_NONCE: [u8; 16] = [3; 16];

    async fn run_transport_rig(rig: TransportRig) -> TransportSeen {
        use mumble_client::udp::{self as wire, UdpMessage};
        let start = ClockInstant::now();
        let ms = move || start.elapsed().as_millis() as u64;
        let (client_io, server_io) = tokio::io::duplex(1 << 16);
        let (mut server_read, mut server_write) = tokio::io::split(server_io);

        // The server's UDP side is a plain non-blocking std socket, drained on every server wake-up, so
        // what arrived is read at the virtual instant it was sent.
        let server_udp = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        server_udp.set_nonblocking(true).unwrap();
        let server_addr = server_udp.local_addr().unwrap();
        let legacy_server = rig.legacy_server;

        let server = tokio::spawn(async move {
            use mumble_client::tcp::MessageType;
            mumble_client::tcp::read_frame(&mut server_read).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_read).await.unwrap(); // Authenticate
            if legacy_server {
                let version = mumble_client::mumble_proto::tcp::Version { version_v1: Some(0x0001_0400), ..Default::default() };
                mumble_client::message::write_message(&mut server_write, MessageType::Version, &version).await.unwrap();
            }
            let crypt_setup = mumble_client::mumble_proto::tcp::CryptSetup {
                key: Some(RIG_KEY.to_vec()),
                client_nonce: Some(RIG_CLIENT_NONCE.to_vec()),
                server_nonce: Some(RIG_SERVER_NONCE.to_vec()),
            };
            mumble_client::message::write_message(&mut server_write, MessageType::CryptSetup, &crypt_setup).await.unwrap();
            let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_write, MessageType::ServerSync, &sync).await.unwrap();

            // Frames are read on their own task: `read_frame` is not cancel-safe inside `select!`.
            let (frames_tx, frames_rx) = async_channel::unbounded();
            tokio::spawn(async move {
                while let Ok(frame) = mumble_client::tcp::read_frame(&mut server_read).await {
                    if frames_tx.send(frame).await.is_err() {
                        break;
                    }
                }
            });

            let mut crypt = mumble_client::voice_crypto::VoiceCryptState::new(&RIG_KEY, RIG_SERVER_NONCE, RIG_CLIENT_NONCE);
            let mut good = 0u32;
            let mut seen = TransportSeen::default();
            let mut poll = tokio::time::interval(std::time::Duration::from_millis(10));
            let mut datagram = [0u8; 2048];
            loop {
                let frame = tokio::select! {
                    frame = frames_rx.recv() => frame.ok(),
                    _ = poll.tick() => None,
                };
                let now = ms();
                // UDP first: the client sends a tick's UDP ping just before its TCP ping.
                while let Ok((len, client)) = server_udp.recv_from(&mut datagram) {
                    seen.udp_datagrams.push(now);
                    let Ok(plain) = crypt.decrypt(&datagram[..len]) else { continue };
                    if !(rig.udp_works)(start.elapsed()) {
                        continue;
                    }
                    good += 1;
                    match wire::decode(&plain) {
                        Ok(UdpMessage::Ping(_)) => {
                            seen.udp_pings.push(now);
                            let echo = crypt.encrypt(&plain).unwrap();
                            let _ = server_udp.send_to(&echo, client);
                        }
                        Ok(UdpMessage::Audio(_)) => seen.udp_audio.push(now),
                        Err(_) => {}
                    }
                }
                if let Some(frame) = frame {
                    if frame.type_id == MessageType::Ping as u16 {
                        seen.tcp_pings.push(now);
                        let pong = mumble_client::mumble_proto::tcp::Ping { good: Some(good), ..Default::default() };
                        if mumble_client::message::write_message(&mut server_write, MessageType::Ping, &pong).await.is_err() {
                            break;
                        }
                    } else if frame.type_id == MessageType::UdpTunnel as u16 {
                        match wire::decode(&frame.payload) {
                            Ok(UdpMessage::Ping(_)) => seen.tunnel_pings.push(now),
                            Ok(UdpMessage::Audio(_)) => seen.tunnel_audio.push(now),
                            Err(_) => {}
                        }
                    }
                }
                if start.elapsed() >= rig.end {
                    break;
                }
            }
            drop(server_write);
            seen
        });

        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events_rx) = async_channel::unbounded();
        let (commands_tx, commands_rx) = test_connection_commands();
        let (mut capture, capture_rx) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 64);
        let (playback, _playback_rx) = rtrb::RingBuffer::<f32>::new(crate::audio::FRAME_SAMPLES * 8);
        let endpoints = crate::audio::VoiceEndpoints { playback, playback_channels: 1, capture: capture_rx, capture_channels: 1, echo_test: rig.echo_test };
        let audio = AudioHandles {
            endpoints: Some(std::sync::Arc::new(std::sync::Mutex::new(endpoints))),
            level_stats: std::sync::Arc::default(),
            output: OutputVolume::default(),
        };
        let local = Carried {
            options: VoiceOptions { transmit_mode: rig.transmit_mode, aec_enabled: false, ..Default::default() },
            held: rig.held,
            self_audio: SelfAudioState::default(),
            transport: TransportStart { server: "rig:64738".into(), force_tcp: rig.force_tcp, udp_known_broken: rig.udp_known_broken },
            auto_reconnect: false,
            ..Carried::test()
        };

        let collector = tokio::spawn(async move {
            let mut events = Vec::new();
            while let Ok(event) = events_rx.recv().await {
                if let NetEvent::VoiceTransportChanged { server, state, transition } = event {
                    assert_eq!(server, "rig:64738");
                    events.push((ms(), state, transition));
                }
            }
            events
        });
        // Speech and commands on their own timeline, next to the connection.
        let mut script: Vec<(std::time::Duration, Option<ConnectionCommand>)> =
            rig.speech_at.iter().map(|&at| (at, None)).chain(rig.commands.into_iter().map(|(at, c)| (at, Some(c)))).collect();
        script.sort_by_key(|(at, _)| *at);
        let driver = async move {
            for (at, command) in script {
                tokio::time::sleep_until(start + at).await;
                match command {
                    Some(command) => commands_tx.send(command).await.unwrap(),
                    None => {
                        for i in 0..crate::audio::FRAME_SAMPLES * 5 {
                            let _ = capture.push(((i as f32 * 0.05).sin() * 8000.0) as i16);
                        }
                    }
                }
            }
            // Keeps the command channel open until the connection ends.
            std::future::pending::<()>().await;
        };
        let voice_setup = VoiceSetup { peer: server_addr };
        tokio::select! {
            () = drive_connection(connection, outcome, &events_tx, commands_rx, Some(voice_setup), local, audio) => {}
            () = driver => unreachable!(),
        }
        drop(events_tx);
        let mut seen = server.await.unwrap();
        seen.transport_events = collector.await.unwrap();
        seen
    }

    #[tokio::test(start_paused = true)]
    async fn a_connection_starts_with_the_keys_held_and_silent_during_an_echo_test() {
        let talk = HeldKeys { push_to_talk: true, ..Default::default() };
        let mute = HeldKeys { push_to_mute: true, ..Default::default() };
        for (transmit_mode, held, echo_test, is_heard) in [
            (TransmitMode::Ptt, talk, false, true),
            (TransmitMode::Ptt, HeldKeys::default(), false, false),
            (TransmitMode::Continuous, HeldKeys::default(), false, true),
            (TransmitMode::Continuous, mute, false, false),
            (TransmitMode::Continuous, HeldKeys::default(), true, false),
            (TransmitMode::Ptt, talk, true, false),
        ] {
            let second = std::time::Duration::from_secs(1);
            let rig = TransportRig { end: 2 * second, speech_at: vec![second], transmit_mode, held, echo_test, ..Default::default() };
            let seen = run_transport_rig(rig).await;
            assert_eq!(!seen.udp_audio.is_empty(), is_heard, "{transmit_mode:?} {held:?} echo test: {echo_test}");
        }
    }

    /// The two rings of a sound card that nobody reads or writes, in the shape `command_loop` gets them.
    fn silent_audio() -> (AudioHandles, rtrb::Producer<i16>, rtrb::Consumer<f32>) {
        let (microphone, capture) = rtrb::RingBuffer::new(crate::audio::FRAME_SAMPLES * 8);
        let (playback, speakers) = rtrb::RingBuffer::new(crate::audio::FRAME_SAMPLES * 64);
        let endpoints = crate::audio::VoiceEndpoints { playback, playback_channels: 1, capture, capture_channels: 1, echo_test: false };
        let audio = AudioHandles { endpoints: Some(Arc::new(std::sync::Mutex::new(endpoints))), ..no_audio() };
        (audio, microphone, speakers)
    }

    #[tokio::test(start_paused = true)]
    async fn an_echo_test_starts_at_its_own_pace_and_leaves_nothing_recorded() {
        let (audio, mut microphone, speakers) = silent_audio();
        let endpoints = audio.endpoints.clone().unwrap();
        let echo_test = || endpoints.lock().unwrap().echo_test;
        let (commands, commands_rx) = async_channel::unbounded();
        let (events_tx, _events) = async_channel::unbounded();
        let (_connection_commands, connection_commands_rx) = test_connection_commands();
        let running = tokio::spawn(command_loop(commands_rx, events_tx, connection_commands_rx, audio, VoiceOptions::default()));
        let switch = |enabled| commands.try_send(NetCommand::SetLoopbackOptions(LoopbackOptions { enabled, ..Default::default() })).unwrap();

        tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
        switch(true);
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        assert!(echo_test());
        assert_eq!(speakers.slots() / crate::audio::FRAME_SAMPLES, 2, "one block for each 20 ms that the test has run");

        microphone.push_entire_slice(&[7; 100]).unwrap();
        switch(false);
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
        assert!(!echo_test());
        assert!(endpoints.lock().unwrap().capture.is_empty(), "a connection would send it");
        drop(commands);
        running.await.unwrap();
    }

    #[tokio::test]
    async fn a_connection_that_ends_by_itself_is_told_once() {
        // Bound and never listening: the attempt is refused at once.
        let socket = tokio::net::TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let port = socket.local_addr().unwrap().port();
        let params = ConnectParams { host: "127.0.0.1".into(), port, username: "u".into(), password: None, identity: None, udp_known_broken: false, tokens: AccessTokens::default() };
        let choices = StartChoices { self_audio: SelfAudioState::default(), force_tcp: false, auto_reconnect: false, held: HeldKeys::default() };

        let (commands, commands_rx) = async_channel::unbounded();
        let (events_tx, events) = async_channel::unbounded();
        let (_connection_commands, connection_commands_rx) = test_connection_commands();
        let running = tokio::spawn(command_loop(commands_rx, events_tx, connection_commands_rx, no_audio(), VoiceOptions::default()));
        commands.try_send(NetCommand::Connect { params, choices }).unwrap();
        let first = events.recv().await.unwrap();
        assert!(matches!(&first, NetEvent::ServerDisconnected { cause: DisconnectCause::Unreachable(_), retry_in: None }), "{first:?}");
        commands.try_send(NetCommand::Disconnect).unwrap();
        drop(commands);
        running.await.unwrap();
        assert!(events.is_empty(), "there was nothing left to disconnect: {:?}", events.try_recv());
    }

    #[tokio::test]
    async fn a_panicked_connection_is_reported_and_others_are_not() {
        let panicked = tokio::spawn(async { panic!("simulated") }).await;
        match unannounced_end(panicked) {
            Some(NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(_), retry_in: None }) => {}
            other => panic!("expected the disconnection, got {other:?}"),
        }
        assert_eq!(unannounced_end(tokio::spawn(async {}).await), None);
        let aborted = tokio::spawn(std::future::pending::<()>());
        aborted.abort();
        assert_eq!(unannounced_end(aborted.await), None);
    }

    /// While the interface does nothing, the server is held back and the connection stays up, however long it takes.
    #[tokio::test(start_paused = true)]
    async fn a_busy_interface_holds_the_server_back_and_loses_nothing() {
        const SENT: u32 = 2_000;
        let (client_io, mut server_io) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move {
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Version
            mumble_client::tcp::read_frame(&mut server_io).await.unwrap(); // Authenticate
            let sync = mumble_client::mumble_proto::tcp::ServerSync { session: Some(7), ..Default::default() };
            mumble_client::message::write_message(&mut server_io, MessageType::ServerSync, &sync).await.unwrap();
            let (mut from_client, mut to_client) = tokio::io::split(server_io);
            let read = tokio::spawn(async move {
                let mut pings = 0;
                while let Ok(frame) = mumble_client::tcp::read_frame(&mut from_client).await {
                    pings += u32::from(frame.type_id == MessageType::Ping as u16);
                }
                pings
            });
            for id in 0..SENT {
                let user = UserState { session: Some(100 + id), ..Default::default() };
                mumble_client::message::write_message(&mut to_client, MessageType::UserState, &user).await.unwrap();
            }
            tokio::io::AsyncWriteExt::shutdown(&mut to_client).await.unwrap();
            read.await.unwrap()
        });
        let (connection, outcome) = Connection::from_stream(client_io, &test_client_info(), &test_credentials()).await.unwrap();
        let (events_tx, events) = async_channel::unbounded();
        let (_commands, commands_rx) = test_connection_commands();
        let interface = async {
            tokio::time::sleep(std::time::Duration::from_secs(120)).await;
            assert_eq!(events.len(), MAX_WAITING_EVENTS);
            let mut users = 0;
            while !matches!(events.recv().await.unwrap(), NetEvent::ServerDisconnected { .. }) {
                users += 1;
                assert!(events.len() <= MAX_WAITING_EVENTS);
            }
            users - 2 // `ServerConnected` and `InitialSyncComplete`
        };
        let connected = drive_connection(connection, outcome, &events_tx, commands_rx, None, test_carried(), no_audio());
        let ((), users) = tokio::join!(connected, interface);
        assert_eq!(users, SENT);
        let pings = server.await.unwrap();
        assert!(pings >= 23, "one every 5 s of the 120 s: {pings}");
    }

    /// The UDP ping goes with the TCP keep-alive ping: one right before each TCP ping, every 5 s, and
    /// none in between (rumble's former 1 s UDP ping timer is gone). UDP works, so nothing falls back.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_sends_a_udp_ping_with_every_tcp_ping() {
        let seen = run_transport_rig(TransportRig { end: std::time::Duration::from_secs(61), ..Default::default() }).await;
        assert_eq!(seen.tcp_pings.len(), 12, "{seen:?}");
        assert_eq!(seen.udp_pings, seen.tcp_pings, "one UDP ping at each TCP ping, none in between: {seen:?}");
        assert!(seen.tcp_pings.windows(2).all(|w| w[1] - w[0] == 5_000), "{:?}", seen.tcp_pings);
        assert!(seen.tunnel_pings.is_empty());
        let states: Vec<_> = seen.transport_events.iter().map(|(_, state, transition)| (*state, *transition)).collect();
        assert_eq!(
            states,
            vec![(VoiceTransportState::Udp { confirmed: false }, None), (VoiceTransportState::Udp { confirmed: true }, None)],
            "starts on UDP, then UDP is confirmed both ways"
        );
    }

    /// Force TCP: captured voice goes through the tunnel, the UDP socket receives nothing at all, and a
    /// tunnelled ping goes with every keep-alive tick.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_force_tcp_sends_no_udp_ping_and_tunnels_voice() {
        let rig = TransportRig {
            force_tcp: true,
            end: std::time::Duration::from_secs(31),
            speech_at: vec![std::time::Duration::from_secs(2), std::time::Duration::from_secs(20)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
        assert!(seen.tunnel_audio.len() >= 8, "{seen:?}");
        assert_eq!(seen.tunnel_pings, seen.tcp_pings);
        assert_eq!(seen.transport_events, vec![(0, VoiceTransportState::Forced, None)]);
    }

    /// The server never counts our datagrams and never answers over UDP: at the TCP pong of 25 s (more
    /// than 20 s and 4 pings without a rise) voice falls back to the tunnel, the server is to be
    /// remembered, one tunnelled ping goes out at once, voice then goes through the tunnel, and UDP pings
    /// continue.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_falls_back_when_the_server_counts_nothing() {
        let rig = TransportRig {
            udp_works: |_| false,
            end: std::time::Duration::from_secs(46),
            speech_at: vec![std::time::Duration::from_secs(2), std::time::Duration::from_secs(30)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        let fell_back: Vec<_> = seen.transport_events.iter().filter(|(_, _, transition)| transition.is_some()).collect();
        assert_eq!(
            fell_back,
            vec![&(
                25_000,
                VoiceTransportState::Fallback(FallbackReason::CannotSendOrReceive),
                Some(TransportTransition::FellBack { remember: true })
            )],
            "{seen:?}"
        );
        assert_eq!(fell_back[0].2.unwrap().memory_update(), Some(true));
        // Voice before the fallback went over UDP (and was lost), after it through the tunnel.
        assert!(TransportSeen::count_between(&seen.udp_datagrams, 2_000, 2_500) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.tunnel_audio, 0, 25_000), 0);
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 30_000, 31_000) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.udp_datagrams, 30_001, 31_000), 0, "no voice over UDP on the fallback (the 30 s datagram is the ping)");
        // One tunnelled ping at the fallback, then one per tick; the UDP probe goes on.
        assert_eq!(seen.tunnel_pings, vec![25_000, 30_000, 35_000, 40_000, 45_000]);
        assert_eq!(TransportSeen::count_between(&seen.udp_datagrams, 26_000, 46_000), 4, "a UDP ping per tick on the fallback");
    }

    /// UDP is blocked for the first minute, then works: voice falls back at 25 s and returns once both
    /// directions counted 4 datagrams since the fallback; the return clears the server's mark, and voice
    /// goes over UDP again.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_returns_to_udp() {
        let rig = TransportRig {
            udp_works: |elapsed| elapsed >= std::time::Duration::from_secs(60),
            end: std::time::Duration::from_secs(101),
            speech_at: vec![std::time::Duration::from_secs(95)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        let transitions: Vec<_> = seen.transport_events.iter().filter_map(|(at, _, transition)| transition.map(|t| (*at, t))).collect();
        assert_eq!(transitions.len(), 2, "{seen:?}");
        assert_eq!(transitions[0], (25_000, TransportTransition::FellBack { remember: true }));
        let (returned_at, recovered) = transitions[1];
        assert_eq!(recovered, TransportTransition::Recovered);
        assert_eq!(recovered.memory_update(), Some(false));
        // Pings counted at 60, 65, 70, 75 s; our count of the echoes reaches 4 at the 75 s or 80 s pong.
        assert!((75_000..=80_000).contains(&returned_at), "returned at {returned_at} ms");
        assert!(TransportSeen::count_between(&seen.udp_audio, 95_000, 96_000) >= 4, "voice over UDP again: {seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.tunnel_audio, 95_000, 96_000), 0);
        assert!(seen.tunnel_pings.iter().all(|&t| t <= returned_at), "no tunnelled ping after the return");
    }

    /// A server remembered as UDP-broken: voice starts on the tunnel (`Fallback(RememberedBroken)` at the
    /// start, without a transition, so no chat line) and UDP is probed; it works here, so voice returns.
    #[tokio::test(start_paused = true)]
    async fn drive_connection_starts_on_the_tunnel_for_a_remembered_server() {
        let rig = TransportRig {
            udp_known_broken: true,
            end: std::time::Duration::from_secs(31),
            speech_at: vec![std::time::Duration::from_secs(1)],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert_eq!(seen.transport_events[0], (0, VoiceTransportState::Fallback(FallbackReason::RememberedBroken), None));
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 1_000, 2_000) >= 4, "{seen:?}");
        assert_eq!(TransportSeen::count_between(&seen.udp_audio, 0, 2_000), 0);
        assert_eq!(seen.tunnel_pings.first(), Some(&5_000), "a tunnelled ping with each tick while on the tunnel");
        assert!(!seen.udp_pings.is_empty(), "UDP is probed from the start");
        assert!(
            seen.transport_events.iter().any(|(_, _, transition)| *transition == Some(TransportTransition::Recovered)),
            "UDP works, so voice returns and the mark is cleared: {seen:?}"
        );
    }

    /// Force TCP switched during the connection applies at once: on, a tunnelled ping goes out right
    /// away, UDP pings stop and voice moves to the tunnel; off, the UDP probe restarts and voice is back
    /// on UDP. Neither change is a transition (no chat line, no memory update).
    #[tokio::test(start_paused = true)]
    async fn set_force_tcp_applies_to_the_running_connection() {
        let rig = TransportRig {
            end: std::time::Duration::from_secs(61),
            speech_at: vec![std::time::Duration::from_secs(33), std::time::Duration::from_secs(53)],
            commands: vec![
                (std::time::Duration::from_millis(31_000), ConnectionCommand::SetForceTcp(true)),
                (std::time::Duration::from_millis(41_000), ConnectionCommand::SetForceTcp(false)),
            ],
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.transport_events.iter().all(|(_, _, transition)| transition.is_none()), "{seen:?}");
        assert!(seen.transport_events.contains(&(31_000, VoiceTransportState::Forced, None)), "{seen:?}");
        assert!(seen.transport_events.contains(&(41_000, VoiceTransportState::Udp { confirmed: false }, None)), "{seen:?}");
        assert_eq!(seen.tunnel_pings, vec![31_000, 35_000, 40_000]);
        assert_eq!(TransportSeen::count_between(&seen.udp_pings, 31_000, 41_000), 0, "no UDP ping under Force TCP");
        assert_eq!(TransportSeen::count_between(&seen.udp_pings, 41_000, 61_000), 4, "the probe restarts");
        assert!(TransportSeen::count_between(&seen.tunnel_audio, 33_000, 34_000) >= 4, "{seen:?}");
        assert!(TransportSeen::count_between(&seen.udp_audio, 53_000, 54_000) >= 4, "{seen:?}");
    }

    /// A pre-1.5 server does not read the protobuf UDP ping: none is sent, so the policy counts no ping
    /// and never falls back or marks the server (librumble WP-L05 "Deviations").
    #[tokio::test(start_paused = true)]
    async fn drive_connection_sends_no_udp_ping_on_a_legacy_session() {
        let rig = TransportRig { legacy_server: true, udp_works: |_| false, end: std::time::Duration::from_secs(61), ..Default::default() };
        let seen = run_transport_rig(rig).await;
        assert_eq!(seen.tcp_pings.len(), 12);
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
        assert!(seen.tunnel_pings.is_empty());
        // STEP 9.8: no transport is reported on a legacy session, so the roster shows no icon.
        assert!(seen.transport_events.is_empty(), "{seen:?}");
    }

    /// STEP 9.8: Force TCP on a pre-1.5 server reports nothing either (the icon stays hidden there).
    #[tokio::test(start_paused = true)]
    async fn drive_connection_reports_no_transport_on_a_legacy_session_under_force_tcp() {
        let rig = TransportRig {
            legacy_server: true,
            force_tcp: true,
            udp_works: |_| false,
            end: std::time::Duration::from_secs(21),
            ..Default::default()
        };
        let seen = run_transport_rig(rig).await;
        assert!(seen.transport_events.is_empty(), "{seen:?}");
        assert!(seen.udp_datagrams.is_empty(), "{seen:?}");
    }

    // ---------------------------------------------------------------------------------------------
    // STEP 9.10: server certificate verification (WP-R03 §1.7.8), through `run_connection_with_deadline`
    // against a real TLS listener on 127.0.0.1, with certificates made by `rcgen` at test time.
    // ---------------------------------------------------------------------------------------------

    mod certificates {
        use rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
        use tokio_rustls::TlsAcceptor;

        use super::*;

        /// A certificate and its key, as a test server presents them.
        struct ServerCert {
            der: CertificateDer<'static>,
            key: rcgen::KeyPair,
        }

        impl ServerCert {
            fn pin(&self) -> CertificatePin {
                CertificatePin::of(&self.der, PinAlgorithm::Sha256)
            }
        }

        /// A test certificate authority: its certificate is the only root of `roots()`.
        struct TestCa {
            issuer: rcgen::Issuer<'static, rcgen::KeyPair>,
            der: CertificateDer<'static>,
        }

        impl TestCa {
            fn new() -> Self {
                let key = rcgen::KeyPair::generate().unwrap();
                let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
                params
                    .distinguished_name
                    .push(rcgen::DnType::CommonName, "rumble test CA");
                params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
                params.key_usages = vec![
                    rcgen::KeyUsagePurpose::KeyCertSign,
                    rcgen::KeyUsagePurpose::CrlSign,
                ];
                let der = params.self_signed(&key).unwrap().der().clone();
                Self {
                    issuer: rcgen::Issuer::new(params, key),
                    der,
                }
            }

            fn roots(&self) -> Option<Arc<RootCertStore>> {
                let mut roots = RootCertStore::empty();
                roots.add(self.der.clone()).unwrap();
                Some(Arc::new(roots))
            }

            /// A server leaf for the IP SAN `127.0.0.1`, signed by this CA; `expired` puts `not_after` in 2021.
            fn leaf(&self, expired: bool) -> ServerCert {
                let key = rcgen::KeyPair::generate().unwrap();
                let mut params = server_params();
                if expired {
                    params.not_before = rcgen::date_time_ymd(2020, 1, 1);
                    params.not_after = rcgen::date_time_ymd(2021, 1, 1);
                }
                ServerCert {
                    der: params.signed_by(&key, &self.issuer).unwrap().der().clone(),
                    key,
                }
            }
        }

        /// `CA:FALSE`, `serverAuth`, IP SAN `127.0.0.1`: what Murmur generates.
        fn server_params() -> rcgen::CertificateParams {
            let mut params = rcgen::CertificateParams::new(vec!["127.0.0.1".to_string()]).unwrap();
            params
                .distinguished_name
                .push(rcgen::DnType::CommonName, "rumble test server");
            params.is_ca = rcgen::IsCa::ExplicitNoCa;
            params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
            params
        }

        /// A self-signed server certificate: `CA:FALSE` as Murmur's, or `CA:TRUE` as `openssl req -x509`'s.
        fn self_signed(is_ca: bool) -> ServerCert {
            let key = rcgen::KeyPair::generate().unwrap();
            let mut params = server_params();
            if is_ca {
                params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            }
            ServerCert {
                der: params.self_signed(&key).unwrap().der().clone(),
                key,
            }
        }

        /// What the test server saw on one accepted TCP connection.
        #[derive(Debug, PartialEq, Eq)]
        enum Seen {
            /// The TLS handshake failed (the client refused the certificate with an alert) before any client
            /// certificate reached the server.
            TlsRefused,
            /// The TLS handshake failed after the client presented a certificate.
            TlsRefusedAfterClientCertificate,
            /// The handshake completed; the types of the first two Mumble messages and whether the client
            /// presented a certificate.
            Mumble {
                first: u16,
                second: u16,
                client_certificate: bool,
            },
        }

        /// Offers client authentication (optional, as Murmur does), accepts any client certificate, and records
        /// that one was presented; the handshake signatures are verified with the provider.
        #[derive(Debug)]
        struct RecordingClientVerifier {
            provider: Arc<rustls::crypto::CryptoProvider>,
            presented: Arc<std::sync::atomic::AtomicBool>,
        }

        impl rustls::server::danger::ClientCertVerifier for RecordingClientVerifier {
            fn offer_client_auth(&self) -> bool {
                true
            }

            fn client_auth_mandatory(&self) -> bool {
                false
            }

            fn root_hint_subjects(&self) -> &[rustls::DistinguishedName] {
                &[]
            }

            fn verify_client_cert(
                &self,
                _end_entity: &CertificateDer<'_>,
                _intermediates: &[CertificateDer<'_>],
                _now: UnixTime,
            ) -> Result<rustls::server::danger::ClientCertVerified, rustls::Error> {
                self.presented
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(rustls::server::danger::ClientCertVerified::assertion())
            }

            fn verify_tls12_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                rustls::crypto::verify_tls12_signature(
                    message,
                    cert,
                    dss,
                    &self.provider.signature_verification_algorithms,
                )
            }

            fn verify_tls13_signature(
                &self,
                message: &[u8],
                cert: &CertificateDer<'_>,
                dss: &rustls::DigitallySignedStruct,
            ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error>
            {
                rustls::crypto::verify_tls13_signature(
                    message,
                    cert,
                    dss,
                    &self.provider.signature_verification_algorithms,
                )
            }

            fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
                self.provider
                    .signature_verification_algorithms
                    .supported_schemes()
            }
        }

        /// Always presents the same certificate and signing key, which need not belong together (rustls's
        /// `CertifiedKey::new` does not check that they match): an impostor that copied someone else's
        /// certificate.
        #[derive(Debug)]
        struct FixedCert(Arc<rustls::sign::CertifiedKey>);

        impl rustls::server::ResolvesServerCert for FixedCert {
            fn resolve(
                &self,
                _hello: rustls::server::ClientHello<'_>,
            ) -> Option<Arc<rustls::sign::CertifiedKey>> {
                Some(Arc::clone(&self.0))
            }
        }

        /// A TLS listener on 127.0.0.1 presenting `cert`; it reports every accepted connection, reads the first
        /// two Mumble messages of a completed handshake and then closes the connection.
        async fn spawn_server(
            cert: &ServerCert,
        ) -> (
            u16,
            async_channel::Receiver<Seen>,
            tokio::task::JoinHandle<()>,
        ) {
            spawn_server_signing_with(cert, &cert.key).await
        }

        /// Like [`spawn_server`], but signs the handshake with `signing_key`.
        async fn spawn_server_signing_with(
            cert: &ServerCert,
            signing_key: &rcgen::KeyPair,
        ) -> (
            u16,
            async_channel::Receiver<Seen>,
            tokio::task::JoinHandle<()>,
        ) {
            let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
            let key_der =
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(signing_key.serialize_der()));
            let signer = provider.key_provider.load_private_key(key_der).unwrap();
            let certified = rustls::sign::CertifiedKey::new(vec![cert.der.clone()], signer);
            let presented = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let client_verifier = Arc::new(RecordingClientVerifier {
                provider: Arc::clone(&provider),
                presented: Arc::clone(&presented),
            });
            let config = rustls::ServerConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_client_cert_verifier(client_verifier)
                .with_cert_resolver(Arc::new(FixedCert(Arc::new(certified))));
            let acceptor = TlsAcceptor::from(Arc::new(config));
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let (seen_tx, seen_rx) = async_channel::unbounded();
            let server = tokio::spawn(async move {
                loop {
                    let Ok((socket, _)) = listener.accept().await else {
                        return;
                    };
                    presented.store(false, std::sync::atomic::Ordering::SeqCst);
                    let accepted = acceptor.accept(socket).await;
                    let client_certificate = presented.load(std::sync::atomic::Ordering::SeqCst);
                    let seen = match accepted {
                        Err(_) if client_certificate => Seen::TlsRefusedAfterClientCertificate,
                        Err(_) => Seen::TlsRefused,
                        Ok(mut tls) => {
                            let first = mumble_client::tcp::read_frame(&mut tls)
                                .await
                                .map(|f| f.type_id)
                                .unwrap_or(0);
                            let second = mumble_client::tcp::read_frame(&mut tls)
                                .await
                                .map(|f| f.type_id)
                                .unwrap_or(0);
                            Seen::Mumble {
                                first,
                                second,
                                client_certificate,
                            }
                        }
                    };
                    let _ = seen_tx.send(seen).await;
                }
            });
            (port, seen_rx, server)
        }

        /// The Mumble messages a client sends first: `Version`, then `Authenticate`.
        fn reached_the_mumble_handshake() -> Seen {
            Seen::Mumble {
                first: MessageType::Version as u16,
                second: MessageType::Authenticate as u16,
                client_certificate: false,
            }
        }

        fn store_pin(trust: &TempTrust, port: u16, pin: &CertificatePin) {
            trust
                .location()
                .open()
                .unwrap()
                .accept("127.0.0.1", port, pin)
                .unwrap();
        }

        fn stored_pins(trust: &TempTrust, port: u16) -> Vec<CertificatePin> {
            trust.location().open().unwrap().pins_for("127.0.0.1", port)
        }

        fn with_identity(params: ConnectParams) -> ConnectParams {
            let identity = crate::identity::generate_identity(
                "u",
                crate::identity::CertificateSubject::default(),
            )
            .unwrap();
            ConnectParams {
                identity: Some(identity.client_certificate()),
                ..params
            }
        }

        fn disconnect_reason(events: &[NetEvent]) -> &str {
            match events {
                [NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(reason) | DisconnectCause::Unreachable(reason), .. }] => reason,
                other => panic!("expected one ServerDisconnected with a reason, got {other:?}"),
            }
        }

        fn params(host: &str, port: u16) -> ConnectParams {
            ConnectParams {
                host: host.into(),
                port,
                username: "u".into(),
                password: Some(Zeroizing::new("secret".into())),
                identity: None,
                udp_known_broken: false,
                tokens: AccessTokens::default(),
            }
        }

        /// Runs one connection attempt and returns its events.
        async fn attempt(params: ConnectParams, trust: TrustInputs) -> Vec<NetEvent> {
            let (events_tx, events_rx) = async_channel::unbounded();
            let (_commands_tx, commands_rx) = test_connection_commands();
            attempt_with_deadline(
                params,
                test_carried(),
                trust,
                events_tx,
                commands_rx,
                no_audio(),
                std::time::Duration::from_secs(10),
            )
            .await;
            std::iter::from_fn(|| events_rx.try_recv().ok()).collect()
        }

        /// The fields of the single `CertificateUntrusted` among `events`.
        fn untrusted(
            events: &[NetEvent],
        ) -> (
            CertificatePin,
            Option<CertificatePin>,
            Option<UntrustedReason>,
            bool,
        ) {
            match events {
                [NetEvent::CertificateUntrusted {
                    presented_pin,
                    previous_pin,
                    reason,
                    presented_is_valid,
                    ..
                }] => (
                    presented_pin.clone(),
                    previous_pin.clone(),
                    reason.clone(),
                    *presented_is_valid,
                ),
                other => panic!("expected exactly one CertificateUntrusted, got {other:?}"),
            }
        }

        fn no_prompt(events: &[NetEvent]) {
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, NetEvent::CertificateUntrusted { .. })),
                "{events:?}"
            );
        }

        async fn next_seen(seen: &async_channel::Receiver<Seen>) -> Seen {
            tokio::time::timeout(std::time::Duration::from_secs(5), seen.recv())
                .await
                .expect("the server saw a connection")
                .unwrap()
        }

        /// Tests 1 and 2: a self-signed certificate, no pin: refused inside the handshake (the server reads
        /// no Mumble message, so no password left); Accept stores the pin and the next attempt reaches
        /// `Version`/`Authenticate`, still with the roots installed.
        #[tokio::test]
        async fn a_self_signed_server_asks_first_and_connects_once_accepted() {
            let ca = TestCa::new();
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(presented_pin, cert.pin());
            assert_eq!(
                (previous_pin, reason, presented_is_valid),
                (None, Some(UntrustedReason::UnknownIssuer), false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);

            let accept = TrustDecision::StorePin {
                pin: presented_pin,
                previous: None,
            };
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "Accept itself writes nothing"
            );
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(ca.roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(
                trust.location().open().unwrap().pins_for("127.0.0.1", port),
                vec![cert.pin()],
                "the pin stays"
            );
            server.abort();
        }

        /// Test 1, with an identity: the refusal comes before the client certificate is presented.
        #[tokio::test]
        async fn a_refused_server_never_gets_the_client_certificate_or_a_message() {
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            let params = with_identity(params("127.0.0.1", port));

            let events = attempt(params, trust.inputs(TestCa::new().roots())).await;
            untrusted(&events);
            assert_eq!(
                next_seen(&seen).await,
                Seen::TlsRefused,
                "no client certificate reached the server"
            );
            server.abort();
        }

        /// The counterpart of the refusal test (review of STEP 9.10, finding 3): the recording server does see
        /// the client certificate when the server is trusted, so the refusal test can fail.
        #[tokio::test]
        async fn a_trusted_server_gets_the_client_certificate() {
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events =
                attempt(with_identity(params("127.0.0.1", port)), trust.inputs(None)).await;
            no_prompt(&events);
            assert_eq!(
                next_seen(&seen).await,
                Seen::Mumble {
                    first: MessageType::Version as u16,
                    second: MessageType::Authenticate as u16,
                    client_certificate: true,
                }
            );
            server.abort();
        }

        /// Review of STEP 9.10, finding 1: the refused certificate is only bytes the peer sent. An impostor
        /// presents a copy of a publicly valid certificate but cannot sign with its key: whatever the user
        /// accepts, the next handshake fails and the original pin stays stored.
        #[tokio::test]
        async fn accepting_a_copied_certificate_whose_key_the_server_lacks_changes_nothing() {
            let ca = TestCa::new();
            let old = self_signed(false);
            let copied = ca.leaf(false);
            let impostor_key = rcgen::KeyPair::generate().unwrap();
            let (port, seen, server) = spawn_server_signing_with(&copied, &impostor_key).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, _, presented_is_valid) = untrusted(&events);
            assert_eq!(
                (presented_pin.clone(), previous_pin, presented_is_valid),
                (copied.pin(), Some(old.pin()), true)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);

            let decisions = [
                TrustDecision::RemovePin {
                    previous: old.pin(),
                },
                TrustDecision::StorePin {
                    pin: presented_pin,
                    previous: Some(old.pin()),
                },
            ];
            for decision in decisions {
                let events = attempt(
                    params("127.0.0.1", port),
                    trust.after_accept(ca.roots(), decision.clone()),
                )
                .await;
                let reason = disconnect_reason(&events);
                assert!(
                    reason.starts_with("TLS handshake failed"),
                    "{decision:?}: {reason}"
                );
                assert_eq!(next_seen(&seen).await, Seen::TlsRefused, "{decision:?}");
                assert_eq!(
                    stored_pins(&trust, port),
                    vec![old.pin()],
                    "{decision:?}: the original pin stays"
                );
            }
            server.abort();
        }

        /// Review of STEP 9.10, finding 2: a decision applies only if the pin the prompt showed is still the
        /// stored one; otherwise nothing is saved and no connection is opened.
        #[tokio::test]
        async fn a_decision_from_a_stale_prompt_changes_nothing() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let ca = TestCa::new();
            let (shown, newer) = (self_signed(false).pin(), self_signed(false).pin());
            let trust = TempTrust::new();
            store_pin(&trust, port, &newer);

            let decisions = [
                TrustDecision::RemovePin {
                    previous: shown.clone(),
                },
                TrustDecision::StorePin {
                    pin: shown.clone(),
                    previous: None,
                },
                TrustDecision::StorePin {
                    pin: shown.clone(),
                    previous: Some(shown.clone()),
                },
            ];
            for decision in decisions {
                let events = attempt(
                    params("127.0.0.1", port),
                    trust.after_accept(ca.roots(), decision.clone()),
                )
                .await;
                assert!(
                    disconnect_reason(&events)
                        .contains("changed while the certificate prompt was open"),
                    "{decision:?}"
                );
                assert_eq!(
                    stored_pins(&trust, port),
                    vec![newer.clone()],
                    "{decision:?}"
                );
            }
            let accepted =
                tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                    .await;
            assert!(accepted.is_err(), "a stale decision opens no connection");
        }

        /// Accept on a pinned server that changed to another self-signed certificate (`StorePin` with the old
        /// pin as `previous`) replaces the pin once the handshake succeeds.
        #[tokio::test]
        async fn accepting_a_changed_certificate_replaces_the_pin_after_the_handshake() {
            let old = self_signed(false);
            let new = self_signed(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let accept = TrustDecision::StorePin {
                pin: new.pin(),
                previous: Some(old.pin()),
            };
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(TestCa::new().roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(stored_pins(&trust, port), vec![new.pin()]);
            server.abort();
        }

        /// Test 3: a damaged store is reported before any connection: the listener sees no `accept()`.
        #[tokio::test]
        async fn a_damaged_store_fails_before_connecting() {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let trust = TempTrust::new();
            std::fs::write(&trust.0 .0, "\"127.0.0.1:1\" = \"not hex\"\n").unwrap();

            let events = attempt(params("127.0.0.1", port), trust.inputs(None)).await;
            match events.as_slice() {
                [NetEvent::ServerDisconnected { cause: DisconnectCause::LocalProblem(reason) | DisconnectCause::Unreachable(reason), .. }] => assert!(reason.contains("was damaged"), "{reason}"),
                other => panic!("expected the store message, got {other:?}"),
            }
            let accepted =
                tokio::time::timeout(std::time::Duration::from_millis(200), listener.accept())
                    .await;
            assert!(
                accepted.is_err(),
                "no TCP connection may be opened with a damaged store"
            );
        }

        /// Test 4: a certificate that validates for the name connects without asking and stores nothing.
        #[tokio::test]
        async fn a_publicly_valid_certificate_connects_without_asking() {
            let ca = TestCa::new();
            let (port, seen, server) = spawn_server(&ca.leaf(false)).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(trust
                .location()
                .open()
                .unwrap()
                .pins_for("127.0.0.1", port)
                .is_empty());
            server.abort();
        }

        /// Test 5 (D-2 (E)): a pinned self-signed server that now presents a publicly valid certificate asks
        /// "changed", says the new one is valid, and Accept (`RemovePin`) lets the next attempt connect.
        #[tokio::test]
        async fn a_pinned_server_presenting_a_publicly_valid_certificate_asks_and_accept_removes_the_pin(
        ) {
            let ca = TestCa::new();
            let old = self_signed(false);
            let new = ca.leaf(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!((presented_pin, previous_pin), (new.pin(), Some(old.pin())));
            assert_eq!((reason, presented_is_valid), (None, true));
            assert_eq!(
                next_seen(&seen).await,
                Seen::TlsRefused,
                "strict: no silent acceptance of a valid certificate"
            );

            let accept = TrustDecision::RemovePin {
                previous: old.pin(),
            };
            let events = attempt(
                params("127.0.0.1", port),
                trust.after_accept(ca.roots(), accept),
            )
            .await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "removed once the handshake proved the key and the chain validated"
            );
            server.abort();
        }

        /// The "changed" prompt toward another certificate that does not validate: not `presented_is_valid`.
        #[tokio::test]
        async fn a_pinned_server_presenting_another_self_signed_certificate_asks_changed() {
            let ca = TestCa::new();
            let old = self_signed(false);
            let new = self_signed(false);
            let (port, seen, server) = spawn_server(&new).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &old.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(
                (presented_pin, previous_pin, reason, presented_is_valid),
                (new.pin(), Some(old.pin()), None, false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);
            server.abort();
        }

        /// Test 6: a pin from before STEP 9.10 whose certificate validates: connects, and the pin is removed.
        #[tokio::test]
        async fn a_legacy_pin_of_a_publicly_valid_certificate_is_removed_after_connecting() {
            let ca = TestCa::new();
            let cert = ca.leaf(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert!(
                trust
                    .location()
                    .open()
                    .unwrap()
                    .pins_for("127.0.0.1", port)
                    .is_empty(),
                "the pin is no longer needed"
            );
            server.abort();
        }

        /// Test 7: a pinned self-signed server presenting its pinned certificate connects; the pin stays.
        #[tokio::test]
        async fn a_pinned_server_with_the_same_certificate_connects_and_keeps_its_pin() {
            let ca = TestCa::new();
            let cert = self_signed(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();
            store_pin(&trust, port, &cert.pin());

            let events = attempt(params("127.0.0.1", port), trust.inputs(ca.roots())).await;
            no_prompt(&events);
            assert_eq!(next_seen(&seen).await, reached_the_mumble_handshake());
            assert_eq!(
                trust.location().open().unwrap().pins_for("127.0.0.1", port),
                vec![cert.pin()]
            );
            server.abort();
        }

        /// Test 8: no roots and no pin: every server is refused (`tls::refuse_server_certificate`), with the
        /// no-authorities reason and no previous pin.
        #[tokio::test]
        async fn without_roots_every_unpinned_server_asks_with_the_no_authorities_reason() {
            let ca = TestCa::new();
            let cert = ca.leaf(false);
            let (port, seen, server) = spawn_server(&cert).await;
            let trust = TempTrust::new();

            let events = attempt(params("127.0.0.1", port), trust.inputs(None)).await;
            let (presented_pin, previous_pin, reason, presented_is_valid) = untrusted(&events);
            assert_eq!(presented_pin, cert.pin());
            assert_eq!(
                (previous_pin, reason, presented_is_valid),
                (None, Some(UntrustedReason::NoTrustedAuthorities), false)
            );
            assert_eq!(next_seen(&seen).await, Seen::TlsRefused);
            server.abort();
        }

        /// Test 9: an expired CA-signed leaf says "expired"; a `CA:TRUE` self-signed leaf gets a reason of the
        /// table (rustls reports `CaUsedAsEndEntity` as `Other`), not a `Debug` string.
        #[tokio::test]
        async fn an_expired_or_ca_certificate_gets_a_reason_of_the_table() {
            let ca = TestCa::new();
            let (port, _seen, server) = spawn_server(&ca.leaf(true)).await;
            let events = attempt(
                params("127.0.0.1", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            assert_eq!(untrusted(&events).2, Some(UntrustedReason::Expired));
            server.abort();

            let (port, _seen, server) = spawn_server(&self_signed(true)).await;
            let events = attempt(
                params("127.0.0.1", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            match untrusted(&events).2 {
                Some(UntrustedReason::Unverifiable { detail }) => {
                    assert!(detail.contains("CaUsedAsEndEntity"), "{detail}")
                }
                other => panic!("unexpected reason {other:?}"),
            }
            server.abort();
        }

        /// Test 10: a CA-signed leaf reached by a name it does not carry (`localhost`, IP-only SAN).
        #[tokio::test]
        async fn a_certificate_for_another_name_says_so() {
            let ca = TestCa::new();
            let (port, _seen, server) = spawn_server(&ca.leaf(false)).await;
            let events = attempt(
                params("localhost", port),
                TempTrust::new().inputs(ca.roots()),
            )
            .await;
            assert_eq!(
                untrusted(&events).2,
                Some(UntrustedReason::NotValidForName {
                    name: "localhost".into()
                })
            );
            server.abort();
        }
    }

    /// R3-05: every row of the reason table, including the `…Context` variants rustls 0.23 produces.
    #[test]
    fn certificate_errors_map_to_the_reasons_of_the_table() {
        use rustls::CertificateError as E;
        let map = |e: E| {
            untrusted_reason(
                Some(&rustls::Error::InvalidCertificate(e)),
                false,
                true,
                "example.org",
            )
        };
        let t = UnixTime::since_unix_epoch(std::time::Duration::from_secs(1));
        assert_eq!(map(E::UnknownIssuer), Some(UntrustedReason::UnknownIssuer));
        assert_eq!(map(E::Expired), Some(UntrustedReason::Expired));
        assert_eq!(
            map(E::ExpiredContext {
                time: t,
                not_after: t
            }),
            Some(UntrustedReason::Expired)
        );
        assert_eq!(map(E::NotValidYet), Some(UntrustedReason::NotValidYet));
        assert_eq!(
            map(E::NotValidYetContext {
                time: t,
                not_before: t
            }),
            Some(UntrustedReason::NotValidYet)
        );
        assert_eq!(
            map(E::NotValidForName),
            Some(UntrustedReason::NotValidForName {
                name: "example.org".into()
            })
        );
        let expected = ServerName::try_from("mumble.example.org").unwrap();
        assert_eq!(
            map(E::NotValidForNameContext {
                expected,
                presented: vec![]
            }),
            Some(UntrustedReason::NotValidForName {
                name: "mumble.example.org".into()
            })
        );
        assert_eq!(map(E::InvalidPurpose), Some(UntrustedReason::NotForServers));
        assert_eq!(map(E::Revoked), Some(UntrustedReason::Revoked));
        assert!(matches!(
            map(E::BadSignature),
            Some(UntrustedReason::Unverifiable { .. })
        ));
        assert!(matches!(
            untrusted_reason(Some(&rustls::Error::General("x".into())), false, true, "h"),
            Some(UntrustedReason::Unverifiable { .. })
        ));
        // No PKIX error: a pinned server (the headline says it), or the no-roots refuse-all config.
        assert_eq!(untrusted_reason(None, true, true, "h"), None);
        assert_eq!(untrusted_reason(None, true, false, "h"), None);
        assert_eq!(
            untrusted_reason(None, false, false, "h"),
            Some(UntrustedReason::NoTrustedAuthorities)
        );
    }
}
