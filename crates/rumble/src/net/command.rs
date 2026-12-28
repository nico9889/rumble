//! What the interface asks of the network thread and of the connection that runs.

use mumble_client::mumble_proto::tcp::RequestBlob;

use crate::audio::loopback::LoopbackOptions;
use crate::net::access_rules::RulesChange;
use crate::net::bans::BanChange;
use crate::net::channel_edit::{ChannelEdit, NewChannel};
use crate::net::connection_report::ConnectionReport;
use crate::net::registered_users::RegistrationChange;
use crate::net::server_trust::TrustDecision;
use crate::net::server_watch::{ServerAddress, ServerStatus};
use crate::net::start::{ConnectParams, StartChoices};
use crate::net::voice::VoiceOptions;
use crate::net::voice_targets::Audience;
use crate::recording::Plan;
use crate::servers::AccessTokens;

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
    pub(super) fn wire_fields(self) -> (Option<bool>, Option<bool>) {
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
/// these (`mumble-client`'s §10 design keeps that type free of business logic),
/// so `net::connection` builds and sends the `UserState` deltas itself via `Connection::send_raw`.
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
    /// Records what is said, once the server has told everybody. The answer is a [`NetEvent::Recording`] or a
    /// [`NetEvent::RecordingRefused`].
    StartRecording(Plan),
    StopRecording,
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
    /// focus — gpui has no global-hotkey API, so this only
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
    /// server, not this client, enforces the `Kick|Ban|Write` ACL permission this requires; a rejected
    /// action shows as an error in the chat, like every `PermissionDenied`.
    KickUser { session: u32, reason: String },
    /// STEP 8.1: "Move Here" — moves *another* user (`session`) into `channel_id` (in practice, always
    /// the local user's own current channel). Distinct from `MoveToChannel`, which only ever targets
    /// `my_session`; this needs its own variant since the target session differs from the sender.
    /// Requires the `Move` ACL permission, which the server enforces as for every other admin action here.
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
    /// this is "I am now listening," never something done to another user).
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
    /// `net::connection` is the single owner of the `JitterBuffer`/`Mixer` this needs to reach — see
    /// PLAN.md's STEP 8.1 entry on why this is a plain `HashSet<u32>` here, not a new `Arc<Mutex<_>>`).
    SetLocalMute { session: u32, muted: bool },
    /// Whether `session` is a friend, who may whisper even with "Whispers only from friends".
    SetFriend { session: u32, friend: bool },
    /// STEP 8.1: Local Volume — scales `session`'s incoming voice for this client only, same purely-local
    /// category as `SetLocalMute` (no wire message, `net::connection`-owned state). `volume`'s meaningful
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
