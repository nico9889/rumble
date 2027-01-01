//! What the network thread tells the interface.

use mumble_client::mumble_proto::tcp::{ChannelRemove, ChannelState, PermissionDenied, ServerConfig, TextMessage, UserRemove, UserState};
use mumble_client::permissions::Permissions;
use mumble_client::tls::CertificatePin;

use crate::audio::levels::HeardAs;
use crate::net::access_rules::RulesAnswer;
use crate::net::bans::Ban;
use crate::net::reconnect::DisconnectCause;
use crate::net::registered_users::RegisteredUser;
use crate::net::server_trust::UntrustedReason;
use crate::net::start::ConnectParams;
use crate::net::user_stats::UserStats;
use crate::net::voice::{TransportTransition, VoiceTransportState};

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
    /// A recording began or ended.
    Recording(crate::recording::News),
    /// There is no recording, for this reason.
    RecordingRefused(String),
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
    /// [`NetworkBridge::query_permissions`](crate::net::NetworkBridge::query_permissions) or when the server sees them change.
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
    /// The answer to [`NetworkBridge::request_user_stats`](crate::net::NetworkBridge::request_user_stats).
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
    /// The local user speaks and nobody hears it, because they are muted. Sent again while it goes on.
    SpeakingWhileMuted,
    /// Bugfix (user-reported: "connecting to a server never shows its welcome message"): the server's
    /// welcome text, from whichever of `ServerSync.welcome_text` (handshake, `HandshakeOutcome` —
    /// already decoded by `librumble`, just never read by `rumble`) or `ServerConfig.welcome_text`
    /// (may arrive instead/again shortly after, same as the original client's own `MainWindow::
    /// msgServerSync`/`msgServerConfig`, both of which log it if present) actually carries a non-empty
    /// value first. Admins often put rich HTML in this field, so `event_loop.rs` sanitizes it the same way an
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
