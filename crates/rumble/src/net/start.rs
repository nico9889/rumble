//! What a connection starts with: the server and the login, the choices the interface made before it, and what a dropped
//! connection hands to the next one.

use zeroize::Zeroizing;

use crate::audio::levels::OutputVolume;
use crate::audio::position::PositionalAudio;
use crate::identity::ClientCertificate;
use crate::net::command::ConnectionCommand;
use crate::net::connection_report::Encryption;
use crate::net::recorder::Recorder;
use crate::net::reconnect::{LastChannel, ListenedChannel};
use crate::net::voice::{TransportStart, VoiceOptions};
use crate::servers::AccessTokens;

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
    pub(super) push_to_talk: bool,
    pub(super) push_to_mute: bool,
    /// A whisper or shout key.
    pub(super) whisper: bool,
}

/// The choices `NetworkBridge` stamps into every connect.
#[derive(Debug, Clone, Copy)]
pub struct StartChoices {
    pub(super) self_audio: SelfAudioState,
    pub(super) force_tcp: bool,
    pub(super) auto_reconnect: bool,
    pub(super) held: HeldKeys,
}

/// What one connection starts with and hands to the next when it drops (STEP 9.21): the voice/DSP options, the
/// self-mute/deafen state, the voice transport's start (Force TCP, the server's remembered UDP mark and its memory
/// key), whether to reconnect, the channels the user was in and listened to, and the keys held.
#[derive(Debug)]
pub(super) struct Carried {
    pub(super) options: VoiceOptions,
    pub(super) self_audio: SelfAudioState,
    pub(super) transport: TransportStart,
    pub(super) auto_reconnect: bool,
    pub(super) channel: Option<LastChannel>,
    pub(super) listened: Vec<ListenedChannel>,
    pub(super) tokens: AccessTokens,
    /// How the running connection is protected. Set anew by each one.
    pub(super) encryption: Option<Encryption>,
    pub(super) held: HeldKeys,
    /// A recording goes on across connections.
    pub(super) recorder: Recorder,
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
            recorder: Recorder::default(),
        }
    }

    /// A copy to look at later. There is only one recorder.
    #[cfg(test)]
    pub(super) fn without_recorder(&self) -> Self {
        Self {
            options: self.options,
            self_audio: self.self_audio,
            transport: self.transport.clone(),
            auto_reconnect: self.auto_reconnect,
            channel: self.channel.clone(),
            listened: self.listened.clone(),
            tokens: self.tokens.clone(),
            encryption: self.encryption.clone(),
            held: self.held,
            recorder: Recorder::default(),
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
            // Told to the server by the connection, if there is one.
            ConnectionCommand::StopRecording => self.recorder.stop(),
            _ => {}
        }
    }

    /// Keeps the choices made while there was no connection, and drops the commands for the one before.
    pub(super) fn remember_waiting(&mut self, commands: &async_channel::Receiver<ConnectionCommand>) {
        while let Ok(command) = commands.try_recv() {
            self.remember(&command);
        }
    }
}

/// Bundles the two live audio-thread handles every connection-level function below needs — both always
/// sourced together from the same `audio::AudioController` (`main.rs`'s construction, `NetworkBridge::
/// spawn`'s own parameters) and passed downward unchanged from there. Grouped into one value to
/// keep the parameter lists on the way to `VoicePath::start` short.
/// `Clone` is cheap: an `Option<Arc<_>>` and an `Arc<_>`, never a deep copy.
#[derive(Clone)]
pub(super) struct AudioHandles {
    pub(super) endpoints: Option<std::sync::Arc<std::sync::Mutex<crate::audio::VoiceEndpoints>>>,
    pub(super) level_stats: std::sync::Arc<crate::audio::meter::LevelStats>,
    pub(super) output: OutputVolume,
    pub(super) positional: PositionalAudio,
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
