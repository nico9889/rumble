//! The voice transport glue (STEP 6b): owns the `tokio::net::UdpSocket` and `mumble_client::voice::
//! VoiceSession`, plus librumble's sans-IO transport policy and resync rule (`transport::
//! TransportPolicy`, `voice::ResyncRule`; WP-L05, WP-R02 part 2), and the outgoing `frame_number`
//! sequence. Driven entirely from the `select!` loop of `net::connection` — this module has no event loop
//! of its own.
//!
//! **Phase 1** proved the crypto/UDP wiring against a real server before any audio device was
//! touched (outgoing audio was a synthetic test tone; incoming was only logged). **Phase 2** added
//! real jitter-buffered playback: incoming `VoiceEvent::Audio` feeds a per-connection [`JitterBuffer`],
//! rendered by `net::connection`'s pump tick through a `Mixer` into the playback ring. **Phase 3** replaces
//! the synthetic tone with real microphone capture, gated by push-to-talk: [`VoicePath::drain_capture`]
//! is synchronous on purpose (see its own doc) so the caller can run it while holding the
//! `VoiceEndpoints` mutex guard, then encode+send the frames it returns via [`VoicePath::encode_frame`]
//! only *after* releasing that guard — a `std::sync::Mutex` guard must never be held across an
//! `.await`.

use std::collections::HashSet;
use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::BytesMut;
use mumble_client::codec::{Bitrate, Channels, Encoder, InbandFec, OpusError, Preset, Vbr};
use mumble_client::message::SecretCryptSetup;
use mumble_client::mumble_proto::tcp::{CryptSetup, Version};
use mumble_client::mumble_proto::tcp::Ping as TcpPing;
use mumble_client::transport::{FallbackCause, PingPlan, TransportChange, TransportMode, TransportPolicy, TransportState, VoiceRoute};
use mumble_client::voice::{self, CryptSetupUpdate, DecodedVoice, LossConcealment, ResyncRule, VoiceSession, VoiceSessionError, WireFormat};
use serde::{Deserialize, Serialize};
use tokio::net::UdpSocket;
// The clock of the transport policy and the resync rule: tokio's, so the bridge tests run them on the
// paused clock (WP-L05 D-4). The audio side (capture, jitter buffer) keeps `std::time::Instant`.
use tokio::time::Instant as ClockInstant;

use crate::audio::capture::CaptureDrain;
use crate::audio::convert::append_as_stereo;
use crate::audio::dsp::{MultiChannelDsp, NoiseOptions};
use crate::audio::jitter::{JitterBuffer, JitterConfig};
use crate::audio::levels::{HeardAs, PacketLevel};
use crate::audio::meter::{peak_amplitude, LevelStats};
use crate::audio::vad::VoiceActivation;
use crate::audio::{SAMPLE_RATE, SAMPLES_PER_10MS};

/// Re-exported so `net::connection` can write `voice::build_resync_request()` against this module (which it
/// already imports for `VoicePath`/`VoiceSetup`/`Transport`) instead of also importing
/// `mumble_client::voice` under a distinct name.
pub use mumble_client::voice::{build_resync_request, MAX_UDP_PACKET_SIZE};

/// How long [`VoicePath::drain_capture`] waits without a single capture frame before it treats the
/// input device as gone and ends the current spurt. Upstream Mumble PR #7134 ends the spurt on the
/// device-loss notification itself; cpal has no such notification, so a gap ten capture frames long
/// stands in for it (normal capture delivers a frame every 20 ms).
const CAPTURE_STALL_TIMEOUT: Duration = Duration::from_millis(200);

/// How received voice is decoded. Opus gives mono speech on both sides alike.
const DECODE_CHANNELS: Channels = Channels::Stereo;

/// Capacity of [`VoicePath::decode_scratch`]: the largest Opus frame (120 ms), and as much for lost ones before it. With it,
/// `decode_packet_into` never grows the buffer.
const DECODED_PCM_CAPACITY: usize = 2 * voice::MAX_FRAME_SAMPLES_PER_CHANNEL * DECODE_CHANNELS.count();

/// How many percent of the packets Opus is told to expect to get lost. The server counts what gets lost on the way to it, but
/// nobody the losses from there to each listener, so this is an assumption. With 0 there would be no copies; in measurements
/// (`planning/WP-R25-lost-packets.md`) 10 made hardly a difference for speech, and it harms music.
const EXPECTED_LOSS_PERCENT: u8 = 5;

/// How voice encoded with `preset` is protected against lost packets. Opus has no copies for low delay, where expecting losses
/// only costs quality.
fn loss_protection(preset: Preset) -> (InbandFec, u8) {
    match preset {
        Preset::LowDelay => (InbandFec::Off, 0),
        Preset::Voip | Preset::Audio => (InbandFec::On, EXPECTED_LOSS_PERCENT),
    }
}

/// The Opus layout of a capture ring with `count` interleaved channels: stereo for 2, mono otherwise
/// (the ring carries only 1 or 2, `audio::capture::CaptureChannels::count`). STEP 9.12: librumble's
/// `Encoder::new` takes `codec::Channels` instead of a count since WP-L07.
fn opus_channels(count: usize) -> Channels {
    if count == 2 {
        Channels::Stereo
    } else {
        Channels::Mono
    }
}

/// How many per-sender Opus decoders (and jitter streams) a connection keeps: 64, below librumble's
/// `DEFAULT_MAX_DECODERS` of 256. Owner decision D-4 (C) of `planning/WP-R03-librumble-review-
/// alignment.md` (2026-12-12): less memory held against a server that invents senders (about 18 KB per
/// mono decoder, so about 1.2 MB instead of 5-7 MB).
///
/// The churn concern was checked (WP-R03 §1.4): a decoder is dropped only when a new sender arrives
/// while 64 are held, so alternating speakers never rebuild one; churn needs more than 64 distinct
/// speakers taking turns, and a rebuilt decoder costs what upstream pays on every talk spurt (upstream
/// destroys a speaker's `AudioOutputSpeech`, and its decoder, when the speaker's buffer runs dry).
const VOICE_MAX_DECODERS: NonZeroUsize = NonZeroUsize::new(64).unwrap();

/// Where to point the voice UDP socket: the exact address the TCP control connection reached (the
/// address `connect::connect_host` returns), not a fresh resolution of the hostname. A second lookup
/// could pick a different address than the one the TCP connection used (round-robin DNS, an AAAA vs. A
/// answer), and
/// the socket must be bound in that address's family — upstream's `ServerHandler` binds `AnyIPv6` for
/// an IPv6 TCP peer for the same reason (PR #7345's UDP path).
#[derive(Debug, Clone, Copy)]
pub struct VoiceSetup {
    pub peer: std::net::SocketAddr,
}

/// The wildcard local address to bind the voice socket on for `peer`'s address family. Binding
/// `0.0.0.0` (the old behavior) made `connect` fail for any IPv6 server, which left the whole
/// connection without voice, not even the receive-only TCP tunnel.
pub(super) fn udp_bind_addr_for(peer: std::net::SocketAddr) -> std::net::SocketAddr {
    match peer {
        std::net::SocketAddr::V4(_) => (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
        std::net::SocketAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    }
}

/// How a connection decides whether a captured frame is actually sent. `Ptt`/`Continuous` are
/// content-independent (the key edge, or always); `Voice` gates on [`crate::audio::vad::Vad`]'s
/// per-frame speech probability (against [`VoiceOptions::vad_threshold`]) through a [`crate::audio::vad::VadGate`],
/// ignored by the other two variants. STEP 7.1: settable from the "Voice" settings page
/// (`state::settings::Settings`, `Serialize`/`Deserialize` for persistence) instead of the retired
/// `RUMBLE_TRANSMIT_MODE`/`RUMBLE_VAD_THRESHOLD` env vars; `#[default]` matches those env vars' own
/// former default.
///
/// STEP 7.6: `Voice` no longer carries the threshold as a payload — see [`VoiceOptions::vad_threshold`]'s
/// doc for the real bug this fixes (the threshold was silently un-editable outside `Voice` mode).
///
/// `Deserialize` is hand-written, not derived, to still accept the older shape of this value in `settings.toml`
/// (`{ Voice = <threshold> }`): one value that cannot be read would set the whole file back to the defaults. The
/// threshold in it is dropped (falls back to `VoiceOptions::vad_threshold`'s own default).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum TransmitMode {
    #[default]
    Ptt,
    Voice,
    Continuous,
}

impl<'de> Deserialize<'de> for TransmitMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // The current shape (a bare string, since none of the three variants carry data anymore) and
        // the legacy `Voice(f32)` shape (an inline table with one key, `Voice`) are mutually exclusive
        // TOML shapes for the same field — `untagged` tries the current, more specific shape first and
        // only falls back to the legacy one if that fails, rather than the other way around, so a
        // current-shape file never pays for the fallback path at all.
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Repr {
            Current(CurrentShape),
            LegacyVoice {
                #[serde(rename = "Voice")]
                _threshold: f32,
            },
        }
        #[derive(Deserialize)]
        enum CurrentShape {
            Ptt,
            Voice,
            Continuous,
        }

        Ok(match Repr::deserialize(deserializer)? {
            Repr::Current(CurrentShape::Ptt) => TransmitMode::Ptt,
            Repr::Current(CurrentShape::Voice) => TransmitMode::Voice,
            Repr::Current(CurrentShape::Continuous) => TransmitMode::Continuous,
            Repr::LegacyVoice { .. } => TransmitMode::Voice,
        })
    }
}

/// The original client's three voice quality/latency presets — mirrors `AudioWizard::
/// on_qrbQualityLow/Balanced/Ultra_clicked` (READ-ONLY reference, `mumble/src/mumble/AudioWizard.cpp:
/// 742-764`) exactly: each is a fixed (bitrate, packet duration) pair, replacing this app's former
/// hardcoded 40000bps/20ms. `Custom` has no fixed pair of its own — it reads `VoiceOptions::
/// custom_bitrate_bps`/`custom_frame_duration_ms` instead (see `VoiceOptions::
/// effective_bitrate_and_frame_ms`). `#[default]` is `Balanced`, matching this app's own pre-STEP-7.3
/// behavior exactly, same as [`TransmitMode`]'s own `#[default]` note above.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum QualityPreset {
    Low,
    #[default]
    Balanced,
    Ultra,
    Custom,
}

impl QualityPreset {
    /// `Some((bitrate_bps, frame_duration_ms))` for the three fixed presets, `None` for `Custom` (the
    /// caller falls back to the custom fields). The Settings window shows them in the locked custom fields.
    pub(crate) fn fixed_values(self) -> Option<(i32, u64)> {
        match self {
            QualityPreset::Low => Some((16_000, 60)),
            QualityPreset::Balanced => Some((40_000, 20)),
            QualityPreset::Ultra => Some((72_000, 10)),
            QualityPreset::Custom => None,
        }
    }
}

/// The Opus frame sizes valid as a *single* frame at this app's fixed 48kHz mono encoding — libopus
/// itself only accepts 2.5/5/10/20/40/60ms per `encode_i16` call; 2.5/5ms are excluded here as not
/// aligned to [`crate::audio::SAMPLES_PER_10MS`], this app's own base unit (and finer than any of the
/// three presets, which use exactly `10`/`20`/`60` — `40` is only reachable via `Custom`). Referenced by
/// [`normalize_frame_duration_ms`].
const VALID_FRAME_DURATIONS_MS: [u64; 4] = [10, 20, 40, 60];

/// Snaps an arbitrary `Custom` frame-duration value to the nearest one libopus actually accepts as a
/// single frame (see [`VALID_FRAME_DURATIONS_MS`]) — a stray value (a hand-edited `settings.toml`, or a
/// `NumberInput` step briefly landing on 30/50) would otherwise make `Encoder::encode_i16` return an
/// `OpusError` outright instead of just picking an audibly-close duration.
fn normalize_frame_duration_ms(ms: u64) -> u64 {
    *VALID_FRAME_DURATIONS_MS.iter().min_by_key(|&&valid| (valid as i64 - ms as i64).abs()).expect("non-empty")
}

/// Shared by [`VoiceOptions::vad_threshold`]'s `#[serde(default = ...)]` and `VoiceOptions::default`'s own
/// struct literal, so the "field absent from disk" and "field never persisted at all" cases can never
/// drift to two different fallback values.
fn default_vad_threshold() -> f32 {
    0.5
}

/// Bundles the voice options threaded through the connection-setup call chain (`NetworkBridge::spawn`
/// -> `command_loop` -> `run_connection` -> `drive_connection` -> `VoicePath::start`) — keeps that
/// chain's parameter count from growing every time a new toggle is added. STEP 7.1: no longer read
/// once from env vars at startup — persisted in `state::settings::Settings` and hot-applied to a live
/// `VoicePath` via [`VoicePath::update_options`] (see `ConnectionCommand::
/// UpdateVoiceOptions`), so this type deliberately stays a plain `Copy` value passed over the existing
/// command channels rather than wrapped in `Arc<Mutex<_>>` — nothing here needs shared *mutable* state,
/// only a fresh value delivered to whoever is listening.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct VoiceOptions {
    pub transmit_mode: TransmitMode,
    /// STEP 7.6: split out of `TransmitMode::Voice`'s former `f32` payload — see [`TransmitMode`]'s own
    /// doc for the bug this fixes. Always present and always editable, regardless of the current
    /// `transmit_mode` (mirroring how the "Voice activation threshold" field already always *renders* on
    /// the settings page, "significant only under `Voice` mode" per its own description text, which stays
    /// true) — only actually consulted by [`VoicePath::start`]/[`VoicePath::update_options`] when
    /// `transmit_mode` is [`TransmitMode::Voice`].
    ///
    /// STEP 7.6 hotfix: `#[serde(default = "default_vad_threshold")]` because this key is *absent*, not
    /// just differently-shaped, in any settings.toml written before this field existed — without a
    /// default here, `TransmitMode`'s own legacy-shape `Deserialize` fix (see that type's doc) would still
    /// leave the whole `VoiceOptions` struct failing to parse on a missing-field error instead, defeating
    /// the point. `default_vad_threshold` returns the same `0.5` as `VoiceOptions::default()`'s own
    /// value, not `f32::default()`'s `0.0` — a silently-mute VAD gate would be a much worse landing spot
    /// for an upgrading user than this field's normal default.
    #[serde(default = "default_vad_threshold")]
    pub vad_threshold: f32,
    pub aec_enabled: bool,
    #[serde(flatten)]
    pub noise: NoiseOptions,
    pub agc_enabled: bool,
    pub agc_max_gain_db: f32,
    /// STEP 7.2: the rumble equivalent of the original client's `Settings::iJitterBufferSize`
    /// (`AudioOutputSpeech.cpp:134-136`, a 1-5 slider in 10ms units that floors Speex's adaptive jitter
    /// buffer margin). rumble's own jitter buffer (`audio::jitter::JitterBuffer`, not Speex) has no
    /// margin concept — this instead seeds `JitterConfig::target_samples`, the starting per-speaker
    /// buffer depth before its own underrun-driven adaptation takes over (still capped at
    /// `JITTER_MAX_TARGET_SAMPLES` exactly as before). Unlike every other field here, this one is
    /// **not** hot-applied by `VoicePath::update_options` — see that method's doc for why.
    pub jitter_buffer_margin_ms: u32,
    /// STEP 7.3: voice quality/latency preset — see [`QualityPreset`]'s own doc. Unlike every field
    /// above, this and the three fields below are **not** hot-applied by [`VoicePath::update_options`]
    /// at all (not even the "seeds a starting value, no adaptation restart" partial hot-apply
    /// `jitter_buffer_margin_ms` gets) — see that method's doc for the concrete reason why.
    pub quality_preset: QualityPreset,
    /// Only consulted when `quality_preset` is [`QualityPreset::Custom`] (see
    /// [`VoiceOptions::effective_bitrate_and_frame_ms`]) — otherwise inert, kept around so a value
    /// entered while another preset is active survives switching to `Custom` later, same "always
    /// show, doesn't hurt" precedent `ui::settings`'s VAD threshold field already established.
    pub custom_bitrate_bps: i32,
    /// Same inertness caveat as `custom_bitrate_bps`, normalized to a real Opus frame size on read —
    /// see [`normalize_frame_duration_ms`].
    pub custom_frame_duration_ms: u64,
    /// The original client's "Allow low delay mode" checkbox (default: on) — see
    /// [`VoiceOptions::resolved_preset`]'s doc for the one condition (>= 64000bps) it actually changes
    /// anything under.
    pub low_delay_mode: bool,
    /// Upstream's `bAttenuateUsersOnPrioritySpeak`: the others play lower while the local user talks as a
    /// priority speaker.
    #[serde(default)]
    pub lower_others_with_priority: bool,
    /// Whether listened channels play lower while somebody is heard without listening.
    #[serde(default)]
    pub lower_listened_channels: bool,
    /// Whether whispers from anybody but friends are left out, as upstream's `bWhisperFriends`.
    #[serde(default)]
    pub whispers_only_from_friends: bool,
    /// Whether positional audio is on, which has its own settings: each packet can then take a position along.
    #[serde(skip)]
    pub with_position: bool,
}

impl VoiceOptions {
    /// What the voice activation compares with, if it decides what is sent.
    pub fn voice_activation_threshold(&self) -> Option<f32> {
        (self.transmit_mode == TransmitMode::Voice).then_some(self.vad_threshold)
    }

    /// Resolves `quality_preset`/`custom_*` into the (bitrate bps, frame duration ms) pair
    /// [`VoicePath::start`] builds the encoder and packetizer from — the one seam the preset table and
    /// the custom fields both go through, so nothing downstream needs to know about that split.
    pub fn effective_bitrate_and_frame_ms(&self) -> (i32, u64) {
        match self.quality_preset.fixed_values() {
            Some(pair) => pair,
            None => (self.custom_bitrate_bps, normalize_frame_duration_ms(self.custom_frame_duration_ms)),
        }
    }

    /// The bits per second that speaking takes on the network, headers included, estimated as the official client does
    /// (`AudioInput::getNetworkBandwidth`). It is what the server compares with its limit.
    pub fn network_bandwidth(&self) -> u32 {
        /// IPv4, UDP, the encryption header, and the fields before the audio.
        const HEADERS: u64 = 20 + 8 + 4 + 1 + 2;
        let (bitrate, frame_ms) = self.effective_bitrate_and_frame_ms();
        /// Three numbers, their type and their length.
        const POSITION: u64 = 14;
        let headers = HEADERS + if self.with_position { POSITION } else { 0 };
        // One more byte for each 10 ms of audio.
        let overhead = (headers + frame_ms / 10) * 8 * 1000 / frame_ms.max(1);
        u32::try_from(overhead).unwrap_or(u32::MAX).saturating_add(bitrate.max(0).unsigned_abs())
    }

    /// These options within what the server lets one user take, in bits per second, changed only as far as needed: the
    /// server drops the voice above its limit. The steps are those of the official client
    /// (`AudioInput::adjustBandwidth`), which does not go below 8 kbit/s whatever the limit.
    pub fn within_bandwidth(self, limit: Option<u32>) -> Self {
        const LOWEST_BITRATE: i32 = 8_000;
        let Some(limit) = limit.filter(|limit| self.network_bandwidth() > *limit) else { return self };
        let (bitrate, frame_ms) = self.effective_bitrate_and_frame_ms();
        let frame_ms = match frame_ms {
            ..=40 if limit <= 32_000 => 40,
            10 if limit <= 64_000 => 20,
            20 if limit <= 48_000 => 40,
            other => other,
        };
        let mut limited =
            Self { quality_preset: QualityPreset::Custom, custom_bitrate_bps: bitrate, custom_frame_duration_ms: frame_ms, ..self };
        while limited.custom_bitrate_bps > LOWEST_BITRATE && limited.network_bandwidth() > limit {
            limited.custom_bitrate_bps = (limited.custom_bitrate_bps - 1_000).max(LOWEST_BITRATE);
        }
        limited
    }

    /// Mirrors `AudioInput::AudioInput`'s three-way `opusState` selection (READ-ONLY reference,
    /// `AudioInput.cpp:228-241`) exactly: low delay only kicks in at >= 64000bps *and* only when
    /// `low_delay_mode` allows it; below that, >= 32000bps still gets the quality-over-delay `Audio`
    /// application; below *that*, `Voip`. So the checkbox is a no-op below 64000bps — matching the
    /// original's own behavior, not a rumble simplification.
    pub fn resolved_preset(&self) -> Preset {
        let (bitrate_bps, _) = self.effective_bitrate_and_frame_ms();
        if self.low_delay_mode && bitrate_bps >= 64_000 {
            Preset::LowDelay
        } else if bitrate_bps >= 32_000 {
            Preset::Audio
        } else {
            Preset::Voip
        }
    }
}

impl Default for VoiceOptions {
    /// Matches this app's pre-STEP-7.1 hardcoded/env-var-default behavior exactly: PTT, AEC on, NS
    /// `High`, AGC on with `sonora`'s own default `max_gain_db` (50.0). STEP 7.2 adds
    /// `jitter_buffer_margin_ms`, defaulted to the pre-existing hardcoded `JITTER_TARGET_SAMPLES` (40ms).
    /// STEP 7.3 adds the quality preset (`Balanced`, this app's own pre-STEP-7.3 hardcoded 40000bps/20ms
    /// — see `QualityPreset`'s doc), the custom fields (seeded with `Balanced`'s own values, a sane
    /// starting point the first time a user opens `Custom`), and `low_delay_mode` (on, matching the
    /// original client's own default).
    fn default() -> Self {
        Self {
            transmit_mode: TransmitMode::default(),
            // STEP 7.6: matches this app's own former fallback (the `vad_threshold_field` getter used to
            // read `0.5` whenever `transmit_mode` wasn't already `Voice`, since the threshold had nowhere
            // else to live) — see `TransmitMode`'s doc for why that fallback is now this field's own,
            // always-present default instead. Shares `default_vad_threshold` with this field's own
            // `#[serde(default = ...)]` so the two can never drift apart.
            vad_threshold: default_vad_threshold(),
            aec_enabled: true,
            noise: NoiseOptions::default(),
            agc_enabled: true,
            agc_max_gain_db: 50.0,
            jitter_buffer_margin_ms: 40,
            quality_preset: QualityPreset::default(),
            custom_bitrate_bps: 40_000,
            custom_frame_duration_ms: 20,
            low_delay_mode: true,
            lower_others_with_priority: false,
            lower_listened_channels: false,
            whispers_only_from_friends: false,
            with_position: false,
        }
    }
}

/// Why `VoicePath::start` couldn't build a voice session for this connection. Never fatal to the
/// surrounding connection — the caller degrades to text/roster-only and reports this as
/// [`crate::net::NetEvent::VoiceUnavailable`].
#[derive(Debug)]
pub enum VoiceStartError {
    /// The handshake carried no `CryptSetup` at all — without it there is no key material to build a
    /// session from.
    NoCryptSetup,
    Opus(OpusError),
    Session(VoiceSessionError),
    Io(std::io::Error),
}

impl std::fmt::Display for VoiceStartError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VoiceStartError::NoCryptSetup => write!(f, "server sent no CryptSetup during the handshake"),
            VoiceStartError::Opus(e) => write!(f, "could not build the Opus encoder: {e}"),
            VoiceStartError::Session(e) => write!(f, "could not build the voice session: {e}"),
            VoiceStartError::Io(e) => write!(f, "could not open a UDP socket: {e}"),
        }
    }
}

impl std::error::Error for VoiceStartError {}

/// Which transport delivered an incoming voice packet. Only a datagram from the real UDP socket is
/// decrypted, and only its decryption result feeds the resync rule ([`ResyncRule`]); the tunnel carries
/// plaintext.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Transport {
    Udp,
    /// The TCP `UDPTunnel` fallback (`Message::UdpTunnel`). Its payload is the *plaintext* voice packet
    /// (the TLS stream already protects it; the server neither expects nor sends OCB2 inside it).
    Tunnel,
}

/// How this connection's voice is sent, as rumble shows it (WP-R02 part 2): librumble's
/// `transport::TransportState` plus its `udp_confirmed` hint, converted here at the `net` boundary so
/// the UI never names a librumble type (CLAUDE.md).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VoiceTransportState {
    /// Voice goes over UDP; `confirmed` once both directions counted a datagram since the start, the
    /// last return to UDP or the last Force TCP change.
    Udp { confirmed: bool },
    /// Voice goes through the TCP tunnel because UDP does not work (or did not, last time); UDP is still
    /// probed and voice returns to it on its own.
    Fallback(FallbackReason),
    /// Voice goes through the TCP tunnel because Force TCP mode is on.
    Forced,
}

/// Why voice fell back to the tunnel. `Other` stands for a cause a later librumble adds
/// (`FallbackCause` is `#[non_exhaustive]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FallbackReason {
    RememberedBroken,
    CannotSend,
    CannotReceive,
    CannotSendOrReceive,
    Other,
}

impl VoiceTransportState {
    fn from_policy(state: TransportState, confirmed: bool) -> Self {
        match state {
            TransportState::Udp => Self::Udp { confirmed },
            TransportState::Forced => Self::Forced,
            TransportState::Fallback { cause } => Self::Fallback(match cause {
                FallbackCause::RememberedBroken => FallbackReason::RememberedBroken,
                FallbackCause::CannotSend => FallbackReason::CannotSend,
                FallbackCause::CannotReceive => FallbackReason::CannotReceive,
                FallbackCause::CannotSendOrReceive => FallbackReason::CannotSendOrReceive,
                _ => FallbackReason::Other,
            }),
        }
    }
}

/// An automatic move between UDP and the tunnel (librumble's `TransportChange`, converted at the
/// boundary). Entering or leaving Force TCP and the start of a connection are not transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportTransition {
    /// Voice moved to the tunnel; `remember`: mark the server as having no working UDP (a direction never
    /// worked in this connection, upstream's condition).
    FellBack { remember: bool },
    /// Voice moved back to UDP; the mark is cleared.
    Recovered,
}

impl TransportTransition {
    fn from_change(change: TransportChange) -> Self {
        match change {
            TransportChange::FellBack { remember, .. } => Self::FellBack { remember },
            TransportChange::Recovered => Self::Recovered,
        }
    }

    /// What to store for the server: `Some(true)` mark it, `Some(false)` clear the mark, `None` leave it
    /// (librumble's `TransportChange::memory_update`).
    pub fn memory_update(self) -> Option<bool> {
        match self {
            Self::FellBack { remember: true } => Some(true),
            Self::FellBack { remember: false } => None,
            Self::Recovered => Some(false),
        }
    }
}

/// What a connection starts its voice transport with: the user's Force TCP choice and this server's
/// remembered "UDP did not work" mark (`state::Settings::udp_broken_servers`), plus the server's memory
/// key (`host:port` as typed, R-D3), carried back in every `NetEvent::VoiceTransportChanged`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TransportStart {
    pub server: String,
    pub force_tcp: bool,
    pub udp_known_broken: bool,
}

fn transport_mode(force_tcp: bool) -> TransportMode {
    if force_tcp { TransportMode::ForceTcp } else { TransportMode::Auto }
}

/// One received voice event, classified enough for `net::connection` to log/act on without reaching
/// back into `VoiceSession`/`JitterBuffer` itself. `Audio`'s `pcm` is deliberately not carried here —
/// `handle_incoming` already fed it to the jitter buffer, so this is just enough to log.
#[derive(Debug)]
pub enum IncomingOutcome {
    /// `samples` for each side.
    Audio { sender_session: u32, frame_number: u64, samples: usize, is_terminator: bool },
    Ping { timestamp: u64 },
    UnsupportedLegacyCodec { sender_session: u32, codec: mumble_client::udp::legacy::LegacyVoiceCodec },
    /// A UDP datagram the decryption rejected (or one too short to hold a header);
    /// `resend_resync_request` is `true` exactly when [`ResyncRule`] says to send
    /// `voice::build_resync_request()` on the TCP control channel now.
    DecryptFailed { resend_resync_request: bool },
    /// A UDP datagram that decrypted but did not parse as a voice packet. Counts as decrypted for the
    /// resync rule (the keys are fine).
    MalformedUdpPacket,
    /// A plaintext `UDPTunnel` payload that does not parse as a voice packet. Never touches the resync
    /// rule: no crypto is involved, so a resync cannot help.
    MalformedTunnelPacket,
    /// STEP 9.9 (WP-R03 D-5): audio from a session the server has not announced (no `UserState`, or
    /// removed since). Decoded, then dropped: no jitter stream, no talking change, as upstream plays
    /// nothing from a session it has no user for (`ServerHandler.cpp:315-322`).
    UnknownSender {
        sender_session: u32,
    },
}

/// The outgoing packets one [`VoicePath::drain_capture`] call produced, as `(pcm, is_terminator)`.
/// Owned by the caller and reused across pump ticks: the per-packet `Vec<i16>` buffers are kept and
/// overwritten, so a steady stream of packets allocates nothing once warmed up (CLAUDE.md hot-path rule).
#[derive(Default)]
pub struct OutgoingFrames {
    packets: Vec<Vec<i16>>,
    terminators: Vec<bool>,
    len: usize,
}

impl OutgoingFrames {
    /// Forgets the packets of the previous tick, keeping their buffers.
    pub fn clear(&mut self) {
        self.len = 0;
    }

    pub fn iter(&self) -> impl Iterator<Item = (&[i16], bool)> {
        self.packets[..self.len].iter().map(Vec::as_slice).zip(self.terminators[..self.len].iter().copied())
    }

    /// Appends one packet holding a copy of `pcm`, reusing a previous tick's buffer when there is one.
    fn push(&mut self, pcm: &[i16], is_terminator: bool) {
        if self.len == self.packets.len() {
            self.packets.push(Vec::with_capacity(pcm.len()));
            self.terminators.push(false);
        }
        let buffer = &mut self.packets[self.len];
        buffer.clear();
        buffer.extend_from_slice(pcm);
        self.terminators[self.len] = is_terminator;
        self.len += 1;
    }
}

/// Where the voice of the local user goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Destination {
    /// Their channel, when the transmit mode says so.
    #[default]
    Channel,
    /// The audience the server knows by `number`, whatever the transmit mode: a key is held.
    Audience { number: u32, heard_as: HeardAs },
    /// A key is held, but it reaches nobody.
    Nobody,
}

impl Destination {
    fn number(self) -> u32 {
        match self {
            Self::Channel | Self::Nobody => 0,
            Self::Audience { number, .. } => number,
        }
    }
}

/// Whether the local user speaks without being heard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unheard {
    Silent,
    /// The present speech began while it was heard, or the user knows that it is not.
    Known,
    /// The present speech began while muted.
    Speaks,
}

impl Unheard {
    fn next(self, speaks: bool, muted: bool) -> Self {
        match (speaks, muted, self) {
            (false, ..) => Self::Silent,
            (true, true, Self::Silent | Self::Speaks) => Self::Speaks,
            (true, false, _) | (true, true, Self::Known) => Self::Known,
        }
    }
}

/// The per-connection voice pipeline: one `VoiceSession`, librumble's transport policy and resync rule
/// (WP-L05, ADR-0052), and outgoing `frame_number` sequencing. Does not
/// own the `UdpSocket`, which `net::connection` keeps next to it — so its `select!` can wait on the socket.
pub struct VoicePath {
    session: VoiceSession,
    /// When a UDP datagram that does not decrypt asks for a crypt resync (upstream's rule: more than
    /// 5 s without one that decrypts, at most every 5 s). Fed by UDP datagrams only, never the tunnel.
    resync: ResyncRule,
    /// Which transport outgoing voice uses and which pings each keep-alive tick sends (WP-R02 part 2):
    /// start on UDP, fall back to the tunnel when a direction counted nothing for 20 s, return when both
    /// counted 4; Force TCP and the per-server memory as inputs.
    transport: TransportPolicy,
    frame_number: u64,
    /// STEP 7.3: this connection's `Audio.frame_number` step — `packet_samples`'s duration in 10ms
    /// units, replacing the fixed `audio::FRAME_NUMBER_STEP` now that a packet isn't always 20ms (see
    /// that constant's own doc). Fixed for the connection's lifetime, same as `packet_samples`.
    frame_number_step: u64,
    /// Every remote speaker's jitter buffer for this connection — reset per-connection along with
    /// everything else here, rather than persisted across reconnects. STEP 9.9: its streams are capped
    /// at the session's decoder cap ([`VoiceSession::max_decoders`]).
    jitter: JitterBuffer,
    /// The interleaved PCM of the latest packet, on its way into [`Self::jitter`].
    decode_scratch: Vec<i16>,
    /// STEP 9.9 (WP-R03 D-5): the sessions the server has announced and not removed — filled from the
    /// handshake's user states and every later `UserState`, shrunk by [`Self::forget_sender`]. Only
    /// their voice reaches [`Self::jitter`] (see [`IncomingOutcome::UnknownSender`]), so a server that
    /// invents senders creates no streams and no talking events. Bounded by the roster.
    known_sessions: HashSet<u32>,
    capture_drain: CaptureDrain,
    /// STEP 7.3: DSP'd 20ms sub-chunks (`capture_drain`/`dsp` both still operate in the fixed
    /// `audio::FRAME_SAMPLES` grain, see `drain_capture`'s doc) not yet forming one whole outgoing
    /// packet — the seam between that fixed grain and `packet_samples`, which can be smaller (Ultra: a
    /// 20ms grain splits into two packets) or larger (Low: three grains merge into one).
    packet_acc: Vec<i16>,
    /// This connection's outgoing packet size in samples — `SAMPLES_PER_10MS * (frame_duration_ms /
    /// 10)`, derived once from `VoiceOptions::effective_bitrate_and_frame_ms` at `start` and fixed for
    /// the connection's lifetime (frame-duration is "apply at next connect", see `update_options`'s
    /// doc).
    packet_samples: usize,
    /// STEP 7.5: this connection's capture channel count (`1` mono, `2` stereo — `audio::VoiceEndpoints::
    /// capture_channels` at `start` time, never changed afterward, same "connect-time only" treatment as
    /// `quality_preset`/`custom_*`/`low_delay_mode`, see `update_options`'s doc). `packet_samples` above
    /// stays a *per-channel* (time-based) sample count regardless — this is what turns it into the actual
    /// interleaved buffer length wherever `packet_acc`/`capture_drain` need one.
    channels: usize,
    /// NS/AGC on every captured frame (STEP 6c phase 2) — unconditional, unlike `voice_activation`:
    /// noise suppression and gain control benefit whatever ends up transmitted regardless of which
    /// `TransmitMode` decided to send it. STEP 7.5: `MultiChannelDsp` runs one independent `DspStage`
    /// per capture channel (see that type's own doc) — a plain `DspStage` for the pre-STEP-7.5 mono case.
    dsp: MultiChannelDsp,
    /// Whether the *previous* tick was transmitting — the edge (`true` -> `false`) is what triggers
    /// the terminator frame on release (`AudioInput.cpp:1160`'s own last-frame-of-a-spurt flag).
    /// Under [`TransmitMode::Voice`] this is the VAD gate's decision, not the raw PTT key state.
    was_talking: bool,
    /// Whether the present speech has taken any audio, so that the others must hear about its end.
    spoke: bool,
    /// When [`Self::drain_capture`] last got a capture frame (or, before the first one, when it was
    /// first called) — see [`CAPTURE_STALL_TIMEOUT`].
    last_capture_at: Option<Instant>,
    transmit_mode: TransmitMode,
    /// `Some` only under `TransmitMode::Voice` — no reason to build the RNN-VAD model otherwise.
    voice_activation: Option<VoiceActivation>,
    /// Live mic/VAD level readout (`audio::meter`'s module doc), published from [`Self::drain_capture`]/
    /// [`Self::should_transmit`] — `ui::vu_meter` polls the same `Arc` from the gpui thread.
    level_stats: Arc<LevelStats>,
    /// Bugfix (user-reported, live-tested): server-side self-mute used to only ever reach the server
    /// (`UserState.self_mute`, `net::command::ConnectionCommand::SetSelfMute`) — nothing in this pipeline
    /// knew about it, so a self-muted user kept transmitting real audio and kept lighting up the
    /// "talking" indicator. Mirrors the original client's own gate exactly (`AudioInput.cpp:993-997`:
    /// `bMute` forces `bIsSpeech = false`, unconditionally, regardless of PTT/VAD/Continuous): set via
    /// [`Self::set_self_mute`], consulted by [`Self::drain_capture`]. Deliberately does *not* also
    /// silence [`Self::level_stats`]'s raw mic-peak reading — that's still published unconditionally
    /// (see `drain_capture`'s own doc: "useful even while nothing is being sent, e.g. watching the bar
    /// react before pressing PTT"), same reasoning applies while muted.
    self_mute: bool,
    /// The server lets nobody hear the local user, who is muted or suppressed there.
    silenced_by_server: bool,
    /// The push-to-mute key is held: silent like [`Self::self_mute`], but nobody is told.
    push_to_mute: bool,
    unheard: Unheard,
    destination: Destination,
    /// What [`Self::destination`] becomes once the present speech has ended.
    next_destination: Destination,
    /// The target number of the packets of the last [`Self::drain_capture`].
    packet_target: u32,
    /// Reused output buffer of [`Self::encode_frame`], [`Self::encode_tunnel_frame`] and
    /// [`Self::encode_udp_ping`] (librumble's `_into` encoders, WP-L04), so outgoing voice (up to 100
    /// packets/s) and pings allocate nothing per packet. Each returns a slice of it that the next call
    /// overwrites. Created with room for the largest datagram, so it never grows.
    packet_scratch: BytesMut,
    /// Reused 20 ms capture frame of [`Self::drain_capture`] (CLAUDE.md hot-path rule).
    capture_scratch: Vec<i16>,
}

/// The samples of each channel in a packet of `frame_ms`, and how far it moves the frame number, which counts 10 ms.
fn packetization(frame_ms: u64) -> (usize, u64) {
    let units = frame_ms / 10;
    (SAMPLES_PER_10MS * units as usize, units)
}

impl VoicePath {
    /// Builds the session from the handshake's initial `CryptSetup` (`HandshakeOutcome::crypt_setup`)
    /// and the server's negotiated version (`HandshakeOutcome::server_version`, decides `WireFormat` —
    /// see `voice::wire_format_for`'s doc). Binds an ephemeral local UDP port in `setup.peer`'s address
    /// family and `connect()`s it to `setup.peer`, so the rest of the code can use `send`/`recv` instead
    /// of `send_to`/`recv_from`.
    ///
    /// STEP 9.9: takes the two fields rather than the whole `HandshakeOutcome`, so the caller can take
    /// the key material out of the outcome and drop it (wiped) once the session is built (WP-R03 D-7);
    /// since STEP 9.12 it is librumble's self-wiping `SecretCryptSetup` (WP-L07).
    pub async fn start(
        setup: &VoiceSetup,
        crypt_setup: Option<&SecretCryptSetup>,
        server_version: Option<&Version>,
        options: VoiceOptions,
        level_stats: Arc<LevelStats>,
        capture_channels: usize,
        transport: &TransportStart,
    ) -> Result<(UdpSocket, Self), VoiceStartError> {
        let crypt_setup: &SecretCryptSetup = crypt_setup.ok_or(VoiceStartError::NoCryptSetup)?;
        // STEP 7.5: the ring only ever carries 1 (mono) or 2 (stereo) raw interleaved channels (see
        // `audio::capture::CaptureChannels::count`) — clamp defensively rather than trust the caller's
        // arithmetic blindly, same spirit as `capture::CaptureDrain::new`'s own clamp.
        let channels = capture_channels.clamp(1, 2);
        // STEP 7.3: bitrate/preset are set on the `Encoder` before it's handed to `VoiceSession::new` —
        // `VoiceSession::set_encoder_bitrate`/`set_encoder_preset` (see `update_options`'s doc) could
        // technically set them again right after construction instead, but setting them here first is
        // simpler and avoids a redundant Opus CTL call on every connect.
        let (bitrate_bps, frame_duration_ms) = options.effective_bitrate_and_frame_ms();
        let mut encoder = Encoder::new(opus_channels(channels), SAMPLE_RATE, options.resolved_preset())
            .map_err(VoiceStartError::Opus)?;
        encoder
            .set_bitrate(Bitrate::Bits(bitrate_bps))
            .map_err(VoiceStartError::Opus)?;
        // As upstream. Packets whose size follows what is said would tell something about it in spite of the encryption.
        encoder.set_vbr(Vbr::Off).map_err(VoiceStartError::Opus)?;
        let (fec, expected_loss) = loss_protection(options.resolved_preset());
        encoder.set_expected_packet_loss(expected_loss).map_err(VoiceStartError::Opus)?;
        encoder.set_inband_fec(fec).map_err(VoiceStartError::Opus)?;
        let mut session = VoiceSession::new(crypt_setup, server_version, encoder)
            .map_err(VoiceStartError::Session)?;
        session.set_decode_channels(DECODE_CHANNELS);
        session.set_loss_concealment(LossConcealment::On);
        // STEP 9.9 (WP-R03 D-4): rumble's own decoder cap, set once per connection (it reserves room).
        session.set_max_decoders(VOICE_MAX_DECODERS);

        // Bound under Force TCP too, as upstream does: switching Force TCP off during the connection then
        // works at once, and voice the server still sends over UDP is read.
        let socket = UdpSocket::bind(udp_bind_addr_for(setup.peer)).await.map_err(VoiceStartError::Io)?;
        socket.connect(setup.peer).await.map_err(VoiceStartError::Io)?;

        let (packet_samples, frame_number_step) = packetization(frame_duration_ms);
        let transmit_mode = options.transmit_mode;
        let voice_activation = options.voice_activation_threshold().map(|threshold| VoiceActivation::new(SAMPLE_RATE, threshold));
        // `Ptt`/`Continuous` never construct a `Vad` at all -- publish "not meaningful" right away so a
        // stale probability from a previous `Voice`-mode connection (or loopback, see `audio::
        // loopback`'s doc) can't linger and read as current. See `LevelStats::vad`'s doc.
        if voice_activation.is_none() {
            level_stats.set_vad(None);
        }

        // STEP 7.2: `jitter_buffer_margin_ms` only seeds the *starting* target — see
        // `VoiceOptions::jitter_buffer_margin_ms`'s doc for why this is read here (connection
        // start) and nowhere else (not `update_options`, which never touches `jitter`).
        let mut jitter = JitterBuffer::new(JitterConfig::new(
            (options.jitter_buffer_margin_ms as usize * SAMPLES_PER_10MS) / 10,
        ));
        // STEP 9.9 (WP-R03 D-5): no more streams than the session keeps decoders, read from the session
        // so the two caps stay equal.
        jitter.set_max_speakers(session.max_decoders());

        Ok((
            socket,
            Self {
                session,
                resync: ResyncRule::new(ClockInstant::now()),
                transport: TransportPolicy::new(transport_mode(transport.force_tcp), transport.udp_known_broken, ClockInstant::now()),
                frame_number: 0,
                frame_number_step,
                jitter,
                decode_scratch: Vec::with_capacity(DECODED_PCM_CAPACITY),
                known_sessions: HashSet::new(),
                capture_drain: CaptureDrain::new(channels),
                packet_acc: Vec::new(),
                packet_samples,
                channels,
                dsp: MultiChannelDsp::new(channels, SAMPLE_RATE, options.aec_enabled, options.noise, options.agc_enabled, options.agc_max_gain_db),
                was_talking: false,
                spoke: false,
                last_capture_at: None,
                transmit_mode,
                voice_activation,
                level_stats,
                packet_scratch: BytesMut::with_capacity(MAX_UDP_PACKET_SIZE),
                capture_scratch: Vec::new(),
                self_mute: false,
                silenced_by_server: false,
                push_to_mute: false,
                unheard: Unheard::Silent,
                destination: Destination::default(),
                next_destination: Destination::default(),
                packet_target: 0,
            },
        ))
    }

    /// Bugfix: applies the local user's self-mute state — see [`Self::self_mute`]'s doc for why this
    /// needs to reach `VoicePath` at all (it used to only ever reach the server). Called from
    /// `net::connection`'s `ConnectionCommand::SetSelfMute` handler, the same command that already
    /// sends the `UserState` delta to the server.
    pub fn set_self_mute(&mut self, muted: bool) {
        self.self_mute = muted;
    }

    pub fn set_silenced_by_server(&mut self, silenced: bool) {
        self.silenced_by_server = silenced;
    }

    /// Whether the local user has begun to speak although they are muted, by themself or by the server.
    pub fn speaks_while_muted(&self) -> bool {
        self.unheard == Unheard::Speaks
    }

    /// Silences the microphone while the push-to-mute key is held.
    pub fn set_push_to_mute(&mut self, held: bool) {
        self.push_to_mute = held;
    }

    /// Sends the voice to `destination` from the next [`Self::drain_capture`] but one: the next one still sends what was
    /// recorded before to the present destination, and ends the speech there.
    pub fn set_destination(&mut self, destination: Destination) {
        self.next_destination = destination;
    }

    /// Sends nothing to anybody, from the first frame, until [`Self::set_destination`].
    pub fn start_with_nobody(&mut self) {
        (self.destination, self.next_destination) = (Destination::Nobody, Destination::Nobody);
    }

    /// STEP 7.1: applies a new [`VoiceOptions`] to this already-running connection — the hot-apply half
    /// of the settings page (the other half, a fresh connection picking up the latest options at
    /// `start` time, is `net::command_loop`'s job). Rebuilds `dsp` from scratch (cheap — no
    /// device I/O, see `DspStage`'s doc) and the VAD/gate pair if the transmit mode changed; a `Voice`
    /// mode change that only adjusts the threshold also rebuilds them, discarding the gate's hangover
    /// state — an acceptable cost for an infrequent settings change, not a hot path.
    ///
    /// STEP 7.2: deliberately leaves `self.jitter` alone. Unlike `dsp`/`vad`, the jitter buffer is
    /// long-lived per-connection state (every remote speaker's queued/adapted playback position) with
    /// no cheap "rebuild from scratch" — same reconnect-to-apply precedent already accepted for
    /// `AudioController::set_output_device`'s channel-count mismatch (PLAN.md STEP 7.1). A changed
    /// `jitter_buffer_margin_ms` only takes effect on the *next* `VoicePath::start`, even though it
    /// reaches here (and is silently ignored) exactly like every other option.
    ///
    /// STEP 7.5: same treatment for the capture channel count — `self.channels` is never touched here,
    /// only `self.dsp` is rebuilt (with `self.channels` unchanged) to pick up new AEC/NS/AGC settings.
    /// The channel count is a `VoiceEndpoints`/stream-level fact read once at `start` (the `Encoder`
    /// itself is fixed-channel for its whole life, same underlying reason `quality_preset`'s bitrate/
    /// preset can't hot-apply either — see the next paragraph), not a `VoiceOptions` field at all, so
    /// there is nothing here to even consider changing.
    ///
    /// STEP 7.3 originally left `quality_preset`/`custom_bitrate_bps`/`custom_frame_duration_ms`/
    /// `low_delay_mode` untouched entirely, for a reason stronger than `jitter_buffer_margin_ms`'s "no
    /// cheap rebuild": at the time, `mumble_client::voice::VoiceSession` (READ-ONLY reference,
    /// `librumble/crates/mumble-client/src/voice.rs`) took ownership of its Opus `Encoder` in
    /// `VoiceSession::new` with no accessor back to it, so there was no way to reach a live session's
    /// encoder at all. **Resolved for bitrate/preset**: `VoiceSession::set_encoder_bitrate`/
    /// `set_encoder_preset` now exist (a deliberate `librumble` addition, requested via this exact gap —
    /// see PLAN.md's STEP 7.3 note for the handoff), delegating straight to `Encoder::set_bitrate`/
    /// `set_preset` on the private `encoder` field. Verified independent of the OCB2 crypto state (not
    /// just assumed): `VoiceSession`'s `crypt`/`encoder`/`decoders` fields are fully independent, and
    /// `librumble`'s own test changes bitrate+preset mid-session and confirms the encrypt IV is
    /// unaffected — the "rebuilding the whole session would desync the nonce" concern below only ever
    /// applied to reconstructing `VoiceSession` wholesale, never to mutating its encoder in place.
    ///
    /// **Bugfix (live-tested — switching to the `Ultra` preset broke audio until reconnect)**: the
    /// original `set_encoder_preset` delegated straight to `opus_encoder_ctl(OPUS_SET_APPLICATION_
    /// REQUEST)` on the live encoder, which real libopus (confirmed in `opus_encoder.c`'s source)
    /// unconditionally rejects once the encoder has processed its first frame — there was no live call
    /// path this could have ever succeeded through, despite the CTL nominally targeting a live encoder.
    /// `codec::Encoder::set_preset` now rebuilds the underlying `opus::Encoder` from scratch instead
    /// (bitrate preserved across the rebuild), still without touching `crypt`/`decoders` — this
    /// `VoicePath::update_options` call site is unchanged, the fix is entirely inside `librumble`.
    ///
    /// The packet duration (STEP 9.22) needs no more than the two values that count samples and frames: whatever sits
    /// in `packet_acc` is cut at the new length.
    pub fn update_options(&mut self, options: VoiceOptions) {
        self.transmit_mode = options.transmit_mode;
        VoiceActivation::update(&mut self.voice_activation, SAMPLE_RATE, options.voice_activation_threshold());
        // Same "publish not-meaningful immediately on a mode switch" reasoning as `Self::start` — see
        // that method's doc.
        if self.voice_activation.is_none() {
            self.level_stats.set_vad(None);
        }
        self.dsp.update(options.aec_enabled, options.noise, options.agc_enabled, options.agc_max_gain_db);

        // See this method's own doc for why bitrate/preset can hot-apply (a `librumble` accessor now
        // exists) while packet duration still can't (never an `Encoder` limitation, a `VoicePath`
        // bookkeeping one). Failure is logged, not propagated: `set_encoder_bitrate`/`set_encoder_preset`
        // only fail on a genuinely invalid value (out-of-range bitrate), which `VoiceOptions`'s own
        // construction shouldn't be able to produce — same "should never happen, don't crash the call
        // over it" treatment as every other best-effort path in this module.
        let (bitrate_bps, frame_duration_ms) = options.effective_bitrate_and_frame_ms();
        (self.packet_samples, self.frame_number_step) = packetization(frame_duration_ms);
        if let Err(e) = self.session.set_encoder_bitrate(Bitrate::Bits(bitrate_bps)) {
            tracing::warn!("failed to hot-apply voice bitrate: {e}");
        }
        if let Err(e) = self.session.set_encoder_preset(options.resolved_preset()) {
            tracing::warn!("failed to hot-apply voice preset: {e}");
        }
        let (fec, expected_loss) = loss_protection(options.resolved_preset());
        if let Err(e) = self.session.set_encoder_loss_protection(fec, expected_loss) {
            tracing::warn!("failed to hot-apply the protection against lost packets: {e}");
        }
    }

    /// The jitter buffer every remote speaker's incoming audio feeds — rendered by `net::connection`'s pump
    /// tick through a `Mixer` into the playback ring, and by `Message::UserRemove` handling to drop a
    /// departed user's stream immediately instead of waiting for the spurt timeout.
    pub fn jitter_mut(&mut self) -> &mut JitterBuffer {
        &mut self.jitter
    }

    /// Lets Opus continue the voices whose next packet is late or lost, for the next `samples` that are played. Call it right
    /// before the mixer renders them.
    pub fn conceal_starved(&mut self, samples: usize, now: Instant) {
        let Self { jitter, session, decode_scratch, .. } = self;
        jitter.conceal_starved(samples, now, |sender, missing, pcm| {
            decode_scratch.clear();
            match session.conceal_into(sender, missing, decode_scratch) {
                Ok(_) => append_as_stereo(decode_scratch, session.decode_channels().count(), pcm),
                // Not a whole number of 2.5 ms: silence for this block.
                Err(e) => tracing::debug!(sender, missing, "voice not continued: {e}"),
            }
        });
    }

    /// The server announced `session` (a `UserState` carrying it, in the handshake or later): its voice
    /// is played from now on (WP-R03 D-5, see [`Self::known_sessions`]).
    pub fn add_known_session(&mut self, session: u32) {
        self.known_sessions.insert(session);
    }

    /// A user left: drop their jitter stream and their Opus decoder, and stop playing their session's
    /// voice until the server announces it again. The server hands the session id to the next user who
    /// connects, who must start from a fresh decoder (upstream PR #7402).
    pub fn forget_sender(&mut self, session: u32) {
        self.known_sessions.remove(&session);
        self.jitter.remove_speaker(session);
        self.session.forget_sender(session);
    }

    /// Drains whatever the capture ring gives us this tick into raw PCM frames, ready to be
    /// encoded+sent by [`Self::encode_frame`] — deliberately synchronous (no socket I/O here) so the
    /// caller can run this while holding the `VoiceEndpoints` mutex guard and only await afterward,
    /// once the guard is dropped. The ring is drained unconditionally regardless of whether this
    /// tick is transmitting (so it can never overflow while transmission is off); frames are simply
    /// discarded when [`Self::should_transmit`] says no, `false` marking each as not a terminator.
    /// Fills `frames` (cleared first) with `(pcm, is_terminator)` packets — almost always zero or one
    /// per tick, occasionally more if a tick was late.
    ///
    /// `ptt_down` is only consulted by [`TransmitMode::Ptt`]; under `Voice`/`Continuous` it's still
    /// accepted (so the caller doesn't need to know which mode is active) but ignored.
    ///
    /// `Ptt`/`Continuous` need no captured audio to know the answer, so the initial `transmitting`
    /// value below is computed unconditionally — this preserves the original (pre-STEP-6c) contract
    /// exactly: `was_talking` tracks the *intended* transmit state every tick, even one where the
    /// ring didn't yet have a full frame to drain (see the `ptt`-mode tests below, which rely on
    /// this to correctly prime/fire the release-edge terminator). `Voice` has no such
    /// content-independent answer — a tick with no fresh frame carries over the previous decision
    /// unchanged, since there's no new evidence to gate on.
    ///
    /// **STEP 7.5**: `audio::FRAME_SAMPLES`/`self.packet_samples` are both *per-channel* (time-based)
    /// sample counts, unaffected by `self.channels` — the actual interleaved buffers this method pops
    /// from `capture_drain` and accumulates into `packet_acc` are `self.channels` times as long (see
    /// `capture::CaptureDrain`'s own doc), but the time-domain accounting below (`FRAME_SAMPLES`
    /// thresholds, `packet_samples` slice sizes) needs no separate stereo-aware branch anywhere in this
    /// method — only the two `* self.channels` multiplications where an interleaved buffer's actual raw
    /// length is what's needed (see the inline comment at the first one).
    ///
    /// **STEP 7.3 packetization**: `capture_drain`/`dsp` still work in the fixed `audio::FRAME_SAMPLES`
    /// (20ms) grain, unconditionally — the VAD (`should_transmit`'s `Voice` case) also still analyzes
    /// exactly one 20ms chunk per call, matching `Vad::analyze_20ms_frame`'s own contract. What varies
    /// per connection is `self.packet_samples`, this connection's actual outgoing packet size: each
    /// DSP'd 20ms chunk that passes the transmit decision is appended to `self.packet_acc`, and every
    /// full `packet_samples`-sized slice drained back off it becomes one outgoing (pcm, false) pair —
    /// this naturally covers both directions from the fixed 20ms grain: `packet_samples` a whole
    /// multiple of it (Low: 60ms, three 20ms chunks merge into one packet) or a whole divisor of it
    /// (Ultra: 10ms, one 20ms chunk splits into two packets). On PTT release, whatever's left in
    /// `capture_drain`'s own <20ms tail is zero-padded to a full 20ms chunk exactly as before, DSP'd,
    /// and appended to `packet_acc` too; whatever remains in `packet_acc` at that point is
    /// zero-padded up to `packet_samples` and sent as the one terminator packet — so the terminator is
    /// always exactly one packet at this connection's own duration, never a stray partial one. Every
    /// speech that took any audio ends with one, silent if nothing remains, as in the official client:
    /// the others would otherwise wait for more.
    ///
    /// **Capture stall** (port of upstream Mumble PR #7134's talking-indicator part): if no capture
    /// frame has arrived for [`CAPTURE_STALL_TIMEOUT`] (`now` is the caller's clock), the device is
    /// treated as gone and the spurt ends right here — a terminator packet goes out (silent, if nothing
    /// was left to pad) and [`Self::is_transmitting`] turns `false`, whatever the transmit mode or PTT
    /// key says. Without this, a microphone unplugged mid-spurt left the local talking indicator on and
    /// never sent a terminator. Transmission resumes on its own once frames flow again (e.g. after
    /// `audio::AudioController`'s device recovery splices in a fresh capture ring).
    pub fn drain_capture(&mut self, ring: &mut rtrb::Consumer<i16>, ptt_down: bool, now: Instant, frames: &mut OutgoingFrames) {
        frames.clear();
        // Taken out of `self` (no allocation: `take` leaves an empty, capacity-less `Vec`) so it can be
        // borrowed alongside `&mut self` methods, and put back at the end with its capacity intact.
        let mut scratch = std::mem::take(&mut self.capture_scratch);
        self.packet_target = self.destination.number();
        let knows_it = self.push_to_mute;
        let muted = self.self_mute || self.silenced_by_server || knows_it;
        // Stands if no frame is complete yet.
        let mut transmitting = !muted
            && match (self.destination, self.transmit_mode) {
                (Destination::Audience { .. }, _) => true,
                (Destination::Nobody, _) => false,
                (Destination::Channel, TransmitMode::Ptt) => ptt_down,
                (Destination::Channel, TransmitMode::Continuous) => true,
                (Destination::Channel, TransmitMode::Voice) => self.was_talking,
            };
        let mut got_frame = false;
        while self.capture_drain.next_frame(ring, &mut scratch) {
            got_frame = true;
            // STEP 6c phase 2: noise suppression runs on every frame, unconditionally, before the
            // transmit decision — `should_transmit`'s `Voice` case then gates on the already-denoised
            // signal. Gain control runs *only* on frames that pass that decision, deliberately: an
            // earlier single-pipeline version ran AGC before the VAD too, and live testing found its
            // adaptive gain "pumps" upward during silence, making the VAD misread an amplified
            // keyboard click as speech far more often than an unamplified one (confirmed with a
            // synthetic probe, see `audio::dsp`'s module doc). Gating AGC on the transmit decision
            // means its internal gain state only ever tracks audio that's actually being sent, so it
            // never gets a chance to ramp up across a gap in the first place.
            self.dsp.suppress_noise(&mut scratch);
            // Bugfix: self-muted always wins, regardless of what `should_transmit` would otherwise
            // decide — mirrors the original client's own `bMute` gate (see `self_mute`'s own doc).
            // Asked also while muted or when a key decides, so that the voice activation keeps following the microphone.
            let mode_allows = self.should_transmit(&scratch, ptt_down);
            let speaks = match self.destination {
                Destination::Channel => mode_allows,
                Destination::Audience { .. } => true,
                Destination::Nobody => false,
            };
            transmitting = !muted && speaks;
            // Continuous transmission does not say when somebody speaks.
            let begins = speaks && (self.transmit_mode != TransmitMode::Continuous || self.destination != Destination::Channel);
            self.unheard = self.unheard.next(begins, muted && !knows_it);
            self.dsp.remove_noise(&mut scratch);
            // Without the gain, and also while nothing is sent: a level meter is useful before pressing push-to-talk too.
            self.level_stats.set_mic_peak(peak_amplitude(&scratch));
            if transmitting {
                self.spoke = true;
                self.dsp.apply_gain(&mut scratch);
                self.packet_acc.append(&mut scratch);
                // STEP 7.5: `packet_samples` is a per-channel (time-based) sample count — the actual
                // interleaved buffer this connection encodes+sends is `packet_samples * self.channels`
                // raw `i16`s long, same as `capture_drain`'s own `FRAME_SAMPLES * channels` grain.
                let packet_len = self.packet_samples * self.channels;
                while self.packet_acc.len() >= packet_len {
                    frames.push(&self.packet_acc[..packet_len], false);
                    self.packet_acc.drain(..packet_len);
                }
            }
        }
        let stalled = if got_frame {
            self.last_capture_at = Some(now);
            false
        } else {
            let since = *self.last_capture_at.get_or_insert(now);
            now.saturating_duration_since(since) >= CAPTURE_STALL_TIMEOUT
        };
        if stalled {
            transmitting = false;
        }
        // Voice recorded for one destination must not reach the next one, so the speech ends in between.
        let leaving = self.next_destination != self.destination;
        if ((self.was_talking || self.spoke) && !transmitting) || (transmitting && leaving) {
            if self.capture_drain.flush_padded(&mut scratch) {
                self.dsp.suppress_noise(&mut scratch);
                self.dsp.remove_noise(&mut scratch);
                self.dsp.apply_gain(&mut scratch);
                self.packet_acc.append(&mut scratch);
            }
            if !self.packet_acc.is_empty() || self.spoke {
                self.push_terminator(frames);
            }
        }
        self.was_talking = transmitting && !leaving;
        self.destination = self.next_destination;
        self.capture_scratch = scratch;
    }

    /// Fills the last packet of a speech up with silence.
    fn push_terminator(&mut self, frames: &mut OutgoingFrames) {
        self.packet_acc.resize(self.packet_samples * self.channels, 0);
        frames.push(&self.packet_acc, true);
        self.packet_acc.clear();
        self.spoke = false;
    }

    /// Takes the place of [`Self::drain_capture`] while something else uses the microphone: ends the present speech, with
    /// silence instead of what was recorded and not sent yet. `frames` (cleared first) gets the last packet, if there was
    /// any speech.
    pub fn stop_speaking(&mut self, frames: &mut OutgoingFrames) {
        frames.clear();
        self.packet_target = self.destination.number();
        self.capture_drain.clear();
        self.packet_acc.clear();
        if self.spoke {
            self.push_terminator(frames);
        }
        self.was_talking = false;
        self.unheard = Unheard::Silent;
        self.destination = self.next_destination;
    }

    /// Whether this tick is actually transmitting — `false` until the first frame is evaluated by
    /// [`Self::drain_capture`]. The generalized "am I talking" signal for [`crate::net::NetEvent::
    /// TalkingChanged`]'s local-user case (STEP 6c: previously fired straight from the raw PTT key
    /// edge, which was wrong under `Voice`/`Continuous` mode — this reports the real decision).
    pub fn is_transmitting(&self) -> bool {
        self.was_talking
    }

    /// How many channels the packets of the local user's voice have, interleaved.
    pub fn channels(&self) -> usize {
        self.channels
    }

    /// How the others hear the local user, `None` while nothing is sent.
    pub fn talking_as(&self) -> Option<HeardAs> {
        self.is_transmitting().then_some(match self.destination {
            Destination::Audience { heard_as, .. } => heard_as,
            Destination::Channel | Destination::Nobody => HeardAs::Speech,
        })
    }

    /// STEP 6c phase 3: feeds the mixed far-end (playback) signal to the DSP's render-side pipeline
    /// — see `audio::dsp::DspStage::process_render`'s doc for why this doesn't change what's actually
    /// played. `net::connection`'s pump tick calls this only when a rendered block was actually pushed to
    /// the playback device (not when self-deafened and discarded — feeding a reference for audio that
    /// was never really played would misinform the echo model).
    pub fn process_render(&mut self, far_end_mono: &[i16]) {
        self.dsp.process_render(far_end_mono);
    }

    /// STEP 6c phase 3: sets the AEC delay estimate — see `net::connection`'s pump tick for how it's
    /// derived from the capture/playback ring fill levels.
    pub fn set_echo_delay_ms(&mut self, delay_ms: i32) {
        self.dsp.set_delay_ms(delay_ms);
    }

    /// One frame's transmit decision, dispatched on [`TransmitMode`]. `pcm` is only actually read
    /// under `Voice` (the VAD needs the audio content); `Ptt`/`Continuous` ignore it. `pcm` is
    /// `self.channels`-interleaved (STEP 7.5).
    fn should_transmit(&mut self, pcm: &[i16], ptt_down: bool) -> bool {
        match self.transmit_mode {
            TransmitMode::Ptt => ptt_down,
            TransmitMode::Continuous => true,
            TransmitMode::Voice => {
                let activation = self.voice_activation.as_mut().expect("Voice mode always builds its VoiceActivation");
                activation.passes(pcm, self.channels, &self.level_stats, Instant::now())
            }
        }
    }

    /// Encodes one outgoing frame (for the target of the last [`Self::drain_capture`]) as an OCB2-encrypted UDP
    /// datagram, without sending it itself. For the TCP `UDPTunnel` fallback use
    /// [`Self::encode_tunnel_frame`] instead: the tunnel carries the plaintext packet, not these bytes. Bugfix: this used to always send straight over the `UdpSocket`
    /// unconditionally, so voice stopped working entirely whenever UDP was lost, even though a TCP
    /// fallback (`Connection::send_udp_tunnel`) has existed since §5.1 for exactly this case — nothing
    /// ever routed through it. Pure encoding + no I/O now, so `net::connection` (the only place that
    /// holds both the `UdpSocket` and the TCP `Connection`) can decide which transport to use per
    /// [`Self::route`] and send the result itself. The returned slice borrows a
    /// scratch buffer that the next encode overwrites (STEP 9.6: no allocation per packet).
    pub fn encode_frame(&mut self, pcm: &[i16], is_terminator: bool) -> Result<&[u8], VoiceSessionError> {
        self.packet_scratch.clear();
        self.session.encode_audio_frame_into(pcm, self.packet_target, self.frame_number, is_terminator, &mut self.packet_scratch)?;
        self.frame_number += self.frame_number_step;
        Ok(&self.packet_scratch)
    }

    /// Where the next frames say that the local user is.
    pub fn set_position(&mut self, position: Option<[f32; 3]>) {
        self.session.set_position(position);
    }

    /// Encodes one outgoing frame as a plaintext `UDPTunnel` payload (WP-R02): the TCP fallback used
    /// while [`Self::route`] says so. Shares [`Self::encode_frame`]'s `frame_number` sequence, so a switch
    /// between transports mid-burst keeps the numbering continuous. The returned slice borrows a
    /// scratch buffer that the next call overwrites. The OCB2 state is not touched.
    pub fn encode_tunnel_frame(&mut self, pcm: &[i16], is_terminator: bool) -> Result<&[u8], VoiceSessionError> {
        self.packet_scratch.clear();
        self.session.encode_tunnel_audio_frame_into(pcm, self.packet_target, self.frame_number, is_terminator, &mut self.packet_scratch)?;
        self.frame_number += self.frame_number_step;
        Ok(&self.packet_scratch)
    }

    /// Sends the UDP ping of a keep-alive tick (just before the TCP `Ping`, so the server's reply
    /// usually counts it) and tells the transport policy it was attempted, whatever the send result.
    /// Sends nothing on a legacy (pre-1.5) session: such a server does not read the protobuf ping, so the
    /// policy must never count one there and never falls back (librumble WP-L05 "Deviations").
    /// STEP 9.12: no `now` parameter any more; it only fed `on_udp_ping_sent`, which librumble WP-L07
    /// no longer takes.
    pub async fn send_udp_ping(
        &mut self,
        udp: &UdpSocket,
        timestamp: u64,
    ) -> Result<(), VoiceSessionError> {
        if self.session.format() != WireFormat::Protobuf {
            return Ok(());
        }
        let packet = self.encode_udp_ping(timestamp)?;
        let _ = udp.send(packet).await;
        self.transport.on_udp_ping_sent();
        Ok(())
    }

    /// Encodes one encrypted UDP ping into the scratch buffer [`Self::encode_frame`] uses.
    fn encode_udp_ping(&mut self, timestamp: u64) -> Result<&[u8], VoiceSessionError> {
        self.packet_scratch.clear();
        self.session.encode_ping_into(timestamp, &mut self.packet_scratch)?;
        Ok(&self.packet_scratch)
    }

    /// Encodes one plaintext ping for the TCP tunnel into the same scratch buffer: sent while voice is on
    /// the tunnel, so that Murmur moves this client's incoming voice to TCP as well (ADR-0052 D-10).
    /// Refused on a legacy session (`LegacySendingNotSupported`).
    pub fn encode_tunnel_ping(&mut self, timestamp: u64) -> Result<&[u8], VoiceSessionError> {
        self.packet_scratch.clear();
        self.session.encode_tunnel_ping_into(timestamp, &mut self.packet_scratch)?;
        Ok(&self.packet_scratch)
    }

    /// Where the next outgoing voice frame goes ([`Self::encode_frame`] for UDP,
    /// [`Self::encode_tunnel_frame`] for the tunnel).
    pub fn route(&self) -> VoiceRoute {
        self.transport.route()
    }

    /// Which pings the keep-alive tick sends besides the TCP `Ping`.
    pub fn ping_plan(&self) -> PingPlan {
        self.transport.ping_plan()
    }

    /// The transport state to show (roster icon, tooltip), or `None` on a legacy (pre-1.5) session: no
    /// UDP ping goes there, so the state would stay "UDP, checking" for the whole connection although
    /// outgoing voice is refused there (AR-03a). STEP 9.8: nothing is reported, and no icon is shown.
    pub fn transport_state(&self) -> Option<VoiceTransportState> {
        if self.session.format() != WireFormat::Protobuf {
            return None;
        }
        Some(VoiceTransportState::from_policy(self.transport.state(), self.transport.udp_confirmed()))
    }

    /// A TCP `Ping` reply arrived: feeds the server's count of our datagrams (`good`) and ours of its
    /// datagrams to the transport policy. `Some` on an automatic fallback or return; on a fallback the
    /// caller sends one tunnelled ping at once ([`Self::ping_plan`]'s `tunnel` is then set).
    pub fn on_tcp_pong(&mut self, ping: &TcpPing, now: ClockInstant) -> Option<TransportTransition> {
        let local_good = self.session.crypt_state().good();
        self.transport.on_tcp_pong(ping.good.unwrap_or(0), local_good, now).map(TransportTransition::from_change)
    }

    /// Force TCP switched during the connection (R-D5): applied at once. Returns the pings to send now
    /// (one tunnelled ping on entering Force TCP).
    pub fn set_force_tcp(&mut self, force_tcp: bool, now: ClockInstant) -> PingPlan {
        self.transport.set_mode(transport_mode(force_tcp), now)
    }

    /// Decodes and dispatches one incoming packet — a real UDP datagram (decrypted first), or an
    /// unwrapped `Message::UdpTunnel` payload (plaintext, never decrypted). `Audio` events feed the
    /// jitter buffer directly here (see [`Self::jitter_mut`]); a UDP datagram's decryption result feeds
    /// the resync rule: only a rejected (or too short) datagram counts as a failure, and only a rejected
    /// one can ask for a resync. `now` is the tokio clock (the resync rule's); the jitter buffer gets its
    /// `std` equivalent.
    ///
    /// STEP 9.6: decodes with librumble's `_into` decoders into a reused buffer, and queues the frame in one that the jitter
    /// buffer hands out and takes back once it is rendered, so a steady stream allocates nothing per packet.
    pub fn handle_incoming(&mut self, packet: &[u8], transport: Transport, now: ClockInstant) -> IncomingOutcome {
        self.decode_scratch.clear();
        let decoded = match transport {
            Transport::Udp => self.session.decode_packet_into(packet, &mut self.decode_scratch),
            Transport::Tunnel => self.session.decode_tunnel_packet_into(packet, &mut self.decode_scratch),
        };
        // STEP 9.12: librumble's `ResyncRule::observe_datagram` (WP-L07) classifies a UDP result the way
        // this code did by hand before: decrypted (decoded or not) is good, `Decrypt(Rejected)` is a
        // failure, a datagram dropped before decryption (`TooShort`, `TooLong`) is neither. A tunnelled
        // packet is never decrypted and never counts.
        let resend_resync_request = match transport {
            Transport::Udp => self.resync.observe_datagram(&decoded, now),
            Transport::Tunnel => false,
        };
        match decoded {
            // STEP 9.9 (WP-R03 D-5): decoded (librumble's decoder table is capped), but not queued.
            Ok(DecodedVoice::Audio { sender_session, .. })
                if !self.known_sessions.contains(&sender_session) =>
            {
                IncomingOutcome::UnknownSender { sender_session }
            }
            Ok(DecodedVoice::Audio { sender_session, frame_number, context, volume_adjustment, position, concealed_len, is_terminator, .. }) => {
                let mut pcm = self.jitter.take_pcm_buffer(voice::MAX_FRAME_SAMPLES_PER_CHANNEL);
                let channels = self.session.decode_channels().count();
                let (concealed, received) = self.decode_scratch.split_at(concealed_len);
                append_as_stereo(received, channels, &mut pcm);
                let samples = pcm.len();
                // One piece for each missing packet, taken to be as long as this one, so that a late one can still take its place.
                let missing_frames = concealed_len / channels / SAMPLES_PER_10MS;
                let mut number = frame_number - missing_frames as u64;
                for piece in concealed.rchunks((samples * channels).max(1)).rev() {
                    let mut pcm = self.jitter.take_pcm_buffer(voice::MAX_FRAME_SAMPLES_PER_CHANNEL);
                    append_as_stereo(piece, channels, &mut pcm);
                    let frames = pcm.len() / SAMPLES_PER_10MS;
                    self.jitter.push_concealed(sender_session, number, pcm);
                    number += frames as u64;
                }
                self.jitter.push(sender_session, frame_number, pcm, is_terminator, now.into_std());
                self.jitter.set_level(sender_session, PacketLevel { heard_as: HeardAs::from_context(context), volume: volume_adjustment });
                self.jitter.set_position(sender_session, position);
                IncomingOutcome::Audio { sender_session, frame_number, samples, is_terminator }
            }
            Ok(DecodedVoice::Ping { timestamp }) => IncomingOutcome::Ping { timestamp },
            Ok(DecodedVoice::UnsupportedLegacyCodec { sender_session, codec, .. }) => {
                IncomingOutcome::UnsupportedLegacyCodec { sender_session, codec }
            }
            Err(_) if transport == Transport::Tunnel => IncomingOutcome::MalformedTunnelPacket,
            // `resend_resync_request` can be true only for `Decrypt(Rejected)`; every other `Decrypt` error
            // (`TooShort`, `TooLong`, a future variant) is a datagram dropped undecrypted.
            Err(VoiceSessionError::Decrypt(_)) => IncomingOutcome::DecryptFailed {
                resend_resync_request,
            },
            Err(_) => IncomingOutcome::MalformedUdpPacket,
        }
    }

    /// Routes a `Message::CryptSetup` arriving over the *ongoing* connection (§6.1 point 4 shapes
    /// 2/3). Returns the classified shape so `net::connection` can react to `UnexpectedShape` by
    /// sending `voice::build_decrypt_iv_reply` back over TCP.
    pub fn apply_crypt_setup_update(
        &mut self,
        msg: &SecretCryptSetup,
    ) -> Result<CryptSetupUpdate, VoiceSessionError> {
        // No reset of the resync rule here: it follows time since the last datagram that decrypted, which
        // the next good datagram after the new key material updates by itself (upstream's rule).
        self.session.apply_crypt_setup_update(msg)
    }

    pub fn build_decrypt_iv_reply(&self) -> CryptSetup {
        voice::build_decrypt_iv_reply(self.session.crypt_state())
    }

    /// Wire-visible connection-quality telemetry, fed into the TCP keepalive `Ping` in place of the
    /// all-zero `PingStats::default()` used before this STEP.
    ///
    /// STEP 9.9: built by librumble's `From<&VoiceCryptState>` (WP-L06 T8), the conversion every
    /// consumer shares, so the counters follow upstream's update rule (`late`/`lost` no longer wrap
    /// to `u32::MAX`).
    pub fn ping_stats(&self) -> mumble_client::ping::PingStats {
        mumble_client::ping::PingStats::from(self.session.crypt_state())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::{NsFilter, NsLevel};
    // Only used by tests since STEP 7.3 (see the constant's own now-`#[cfg(test)]` doc in
    // `audio::mod`) — a live connection reads `VoicePath::frame_number_step` instead.
    use crate::audio::FRAME_NUMBER_STEP;
    use mumble_client::handshake::HandshakeOutcome;
    use mumble_client::voice::VoiceEvent;

    /// WP-R02 part 2: upstream's resync rule (librumble `ResyncRule`) on the UDP receive path. Datagrams
    /// that do not decrypt ask for a resync only after more than 5 s without one that decrypts, and then
    /// at most every 5 s; a tunnel payload never touches the rule.
    #[test]
    fn udp_decrypt_failures_ask_for_resync_only_after_five_quiet_seconds() {
        let (mut path, mut server) = relay_rig();
        let t0 = ClockInstant::now();
        let ping = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Ping(mumble_client::mumble_proto::udp::Ping {
            timestamp: 1,
            ..Default::default()
        }));
        let good = server.encrypt(&ping).unwrap();
        assert!(matches!(path.handle_incoming(&good, Transport::Udp, t0), IncomingOutcome::Ping { timestamp: 1 }));
        let mut corrupt = server.encrypt(&ping).unwrap();
        let last = corrupt.len() - 1;
        corrupt[last] ^= 0xff;
        let resync_at = |path: &mut VoicePath, at: ClockInstant| match path.handle_incoming(&corrupt, Transport::Udp, at) {
            IncomingOutcome::DecryptFailed { resend_resync_request } => resend_resync_request,
            _ => panic!("a corrupt datagram must fail to decrypt"),
        };
        for ms in (0..=4_000).step_by(200) {
            assert!(!resync_at(&mut path, t0 + Duration::from_millis(ms)), "no resync {ms} ms after a good datagram");
        }
        // A datagram that is too short for the header is a failure that never asks for anything.
        assert!(matches!(
            path.handle_incoming(&[0u8; 2], Transport::Udp, t0 + Duration::from_secs(6)),
            IncomingOutcome::DecryptFailed { resend_resync_request: false }
        ));
        // A tunnel payload, even an encrypted one, never touches the rule.
        assert!(matches!(path.handle_incoming(&corrupt, Transport::Tunnel, t0 + Duration::from_secs(6)), IncomingOutcome::MalformedTunnelPacket));
        assert!(resync_at(&mut path, t0 + Duration::from_millis(5_100)), "one resync request after more than 5 quiet seconds");
        assert!(!resync_at(&mut path, t0 + Duration::from_millis(5_200)), "the next one waits 5 s");
        assert!(!resync_at(&mut path, t0 + Duration::from_millis(10_000)));
        assert!(resync_at(&mut path, t0 + Duration::from_millis(10_200)));
    }

    /// WP-R03 §1.3 (librumble review L1): a crafted legacy tunnel payload must be refused, not crash
    /// the client. On a pre-1.5 session the payload `0x80` (a legacy Opus header) followed by 100 000
    /// `0xF8` varint markers made librumble's reader recurse once per marker and overflowed a 2 MiB
    /// stack (librumble `c156822`). Since `27e057e` a tunnelled payload above 1024 bytes is refused
    /// before parsing (WP-L06 T2) and the markers are read in a loop (T1). The body runs on a thread
    /// with a 2 MiB stack so the failure before the fix is deterministic (the process aborts).
    #[test]
    fn a_legacy_tunnel_payload_of_nested_varint_markers_is_refused_without_crashing() {
        let worker = std::thread::Builder::new()
            .name("l1-regression".into())
            .stack_size(2 * 1024 * 1024)
            .spawn(|| {
                let mut path = test_voice_path();
                let setup = CryptSetup {
                    key: Some(ALLOC_KEY.to_vec()),
                    client_nonce: Some(alloc_nonce(1).to_vec()),
                    server_nonce: Some(alloc_nonce(2).to_vec()),
                };
                let version = mumble_client::mumble_proto::tcp::Version {
                    version_v2: Some(mumble_client::handshake::pack_version_v2(1, 4, 0)),
                    ..Default::default()
                };
                path.session = VoiceSession::new(
                    &SecretCryptSetup::from(setup),
                    Some(&version),
                    Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap(),
                )
                .unwrap();
                assert_eq!(
                    path.session.format(),
                    WireFormat::Legacy,
                    "a 1.4 server speaks the legacy format"
                );

                let mut payload = vec![0x80u8];
                payload.resize(1 + 100_000, 0xF8);
                let outcome =
                    path.handle_incoming(&payload, Transport::Tunnel, ClockInstant::now());
                assert!(
                    matches!(outcome, IncomingOutcome::MalformedTunnelPacket),
                    "refused, got {outcome:?}"
                );
                assert_eq!(path.jitter.speaker_count(), 0, "no speaker stream");
                assert!(
                    path.jitter.take_talking_changes().is_empty(),
                    "no talking change"
                );
            })
            .unwrap();
        worker
            .join()
            .expect("the legacy payload must not crash the voice path");
    }

    #[test]
    fn the_voice_socket_binds_in_the_tcp_peers_address_family() {
        assert_eq!(udp_bind_addr_for("192.0.2.1:64738".parse().unwrap()), "0.0.0.0:0".parse().unwrap());
        assert_eq!(udp_bind_addr_for("[2001:db8::1]:64738".parse().unwrap()), "[::]:0".parse().unwrap());
    }

    /// X1: `VoicePath::start` must send to exactly `VoiceSetup::peer`, with no re-resolution and no
    /// manual re-`connect` by the caller. Returns whether a packet arrived at a server socket bound on
    /// `server_bind`, or `None` when this machine can't create a socket of that family at all.
    async fn voice_reaches_the_tcp_peer(server_bind: &str) -> Option<bool> {
        let server_socket = UdpSocket::bind(server_bind).await.ok()?;
        let crypt_setup = CryptSetup { key: Some(vec![7u8; 16]), client_nonce: Some(vec![1u8; 16]), server_nonce: Some(vec![2u8; 16]) };
        let mut outcome = HandshakeOutcome::default();
        outcome.session = 1;
        outcome.crypt_setup = Some(SecretCryptSetup::from(crypt_setup));
        outcome.server_version = Some(mumble_client::mumble_proto::tcp::Version {
            version_v2: Some(mumble_client::handshake::pack_version_v2(1, 5, 735)),
            ..Default::default()
        });
        let setup = VoiceSetup {
            peer: server_socket.local_addr().unwrap(),
        };
        let options = VoiceOptions {
            aec_enabled: false,
            ..Default::default()
        };
        let (client_socket, mut client_path) = VoicePath::start(
            &setup,
            outcome.crypt_setup.as_ref(),
            outcome.server_version.as_ref(),
            options,
            Arc::new(LevelStats::default()),
            1,
            &TransportStart::default(),
        )
        .await
        .unwrap();
        client_socket
            .send(
                client_path
                    .encode_frame(&[1i16; crate::audio::FRAME_SAMPLES], false)
                    .unwrap(),
            )
            .await
            .unwrap();

        let mut buf = [0u8; 2048];
        let received = tokio::time::timeout(std::time::Duration::from_secs(5), server_socket.recv_from(&mut buf)).await;
        Some(matches!(received, Ok(Ok((n, from))) if n > 0 && from == client_socket.local_addr().unwrap()))
    }

    /// STEP 9.9 (WP-R03 D-4, owner): every started voice session keeps at most 64 decoders, and the
    /// jitter buffer as many streams.
    #[tokio::test]
    async fn a_started_voice_path_keeps_sixty_four_decoders_and_streams() {
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let crypt_setup = CryptSetup {
            key: Some(vec![7u8; 16]),
            client_nonce: Some(vec![1u8; 16]),
            server_nonce: Some(vec![2u8; 16]),
        };
        let setup = VoiceSetup {
            peer: server_socket.local_addr().unwrap(),
        };
        let options = VoiceOptions {
            aec_enabled: false,
            ..Default::default()
        };
        let (_socket, path) = VoicePath::start(
            &setup,
            Some(&SecretCryptSetup::from(crypt_setup)),
            None,
            options,
            Arc::new(LevelStats::default()),
            1,
            &TransportStart::default(),
        )
        .await
        .unwrap();
        assert_eq!(VOICE_MAX_DECODERS.get(), 64);
        assert_eq!(path.session.max_decoders(), VOICE_MAX_DECODERS);
        assert_eq!(path.jitter.max_speakers(), Some(VOICE_MAX_DECODERS));
    }

    #[tokio::test]
    async fn voice_path_sends_to_an_ipv4_tcp_peer_address() {
        assert_eq!(voice_reaches_the_tcp_peer("127.0.0.1:0").await, Some(true));
    }

    /// The IPv6 case the old `0.0.0.0` bind broke outright. Skipped (passes vacuously, with a note on
    /// stderr) where the machine has no IPv6 loopback, e.g. this project's CI sandbox.
    #[tokio::test]
    async fn voice_path_sends_to_an_ipv6_tcp_peer_address() {
        match voice_reaches_the_tcp_peer("[::1]:0").await {
            Some(reached) => assert!(reached),
            None => eprintln!("skipped: no IPv6 loopback on this machine"),
        }
    }

    #[tokio::test]
    async fn encode_frame_then_manual_send_round_trips_over_a_real_udp_socket() {
        use mumble_client::mumble_proto::tcp::Version;

        // `mumble_crypto::{KEY_SIZE,NONCE_SIZE}` are both 16 (`voice.rs`'s own doc) — not a direct
        // dependency of `rumble`, so this test uses the literal rather than pulling it in for one
        // constant.
        const KEY_SIZE: usize = 16;
        const NONCE_SIZE: usize = 16;
        let key = vec![7u8; KEY_SIZE];
        let client_nonce = vec![1u8; NONCE_SIZE];
        let server_nonce = vec![2u8; NONCE_SIZE];
        // The client's own `CryptSetup` (as delivered in its handshake outcome) and the server's *own*
        // session must be built from swapped nonces — `VoiceSession::new` always maps
        // `client_nonce`→this side's encrypt IV and `server_nonce`→this side's decrypt IV (it has no
        // notion of "which end am I"), so a real client/server pair only decrypts each other's traffic
        // when the server's session is built from the client's `server_nonce`/`client_nonce` swapped.
        // Mirrors `mumble-client`'s own `voice::tests::session_pair` helper exactly.
        let client_crypt_setup =
            CryptSetup { key: Some(key.clone()), client_nonce: Some(client_nonce.clone()), server_nonce: Some(server_nonce.clone()) };
        let server_crypt_setup = CryptSetup { key: Some(key), client_nonce: Some(server_nonce), server_nonce: Some(client_nonce) };
        let server_version = Version { version_v2: Some(mumble_client::handshake::pack_version_v2(1, 5, 735)), ..Default::default() };
        let mut outcome = HandshakeOutcome::default();
        outcome.session = 1;
        outcome.crypt_setup = Some(SecretCryptSetup::from(client_crypt_setup));
        outcome.server_version = Some(server_version.clone());

        let setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        // `start` binds its own socket to an ephemeral port; bind a second, independent socket to
        // stand in for "the server" and connect the two to each other, mirroring `VoiceSession`'s own
        // `real_udp_socket_round_trip` test.
        let options = VoiceOptions { aec_enabled: false, ..Default::default() };
        let (client_socket, mut client_path) = VoicePath::start(&setup, outcome.crypt_setup.as_ref(), outcome.server_version.as_ref(), options, Arc::new(LevelStats::default()), 1, &TransportStart::default()).await.unwrap();
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_socket.connect(server_socket.local_addr().unwrap()).await.unwrap();
        server_socket.connect(client_socket.local_addr().unwrap()).await.unwrap();

        let server_encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let mut server_session = VoiceSession::new(
            &SecretCryptSetup::from(server_crypt_setup),
            Some(&server_version),
            server_encoder,
        )
        .unwrap();

        let pcm = vec![123i16; crate::audio::FRAME_SAMPLES];
        client_socket.send(client_path.encode_frame(&pcm, false).unwrap()).await.unwrap();

        let mut buf = [0u8; 2048];
        let n = server_socket.recv(&mut buf).await.unwrap();
        match server_session.decode_packet(&buf[..n]).unwrap() {
            VoiceEvent::Audio { frame_number, pcm, is_terminator, .. } => {
                assert_eq!(frame_number, 0);
                assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES);
                assert!(!is_terminator);
            }
            other => panic!("expected VoiceEvent::Audio, got {other:?}"),
        }

        // `frame_number` steps by `FRAME_NUMBER_STEP` per packet (10ms-frame counting, not per-packet).
        client_socket.send(client_path.encode_frame(&pcm, false).unwrap()).await.unwrap();
        let n = server_socket.recv(&mut buf).await.unwrap();
        match server_session.decode_packet(&buf[..n]).unwrap() {
            VoiceEvent::Audio { frame_number, .. } => assert_eq!(frame_number, FRAME_NUMBER_STEP),
            other => panic!("expected VoiceEvent::Audio, got {other:?}"),
        }
    }

    /// The librumble-side counterpart of this test (`VoiceSession`'s own
    /// `encoder_bitrate_and_preset_change_mid_session_without_disturbing_crypt_state`) already proves
    /// `set_encoder_bitrate`/`set_encoder_preset` don't disturb the OCB2 crypto state in isolation. This
    /// proves rumble's own wiring end to end: `VoicePath::update_options` actually calls them (not just
    /// compiles against them), and a frame sent immediately after a mid-session preset switch — the
    /// scenario `update_options`'s own doc now describes as hot-appliable — still encodes to something a
    /// real peer can decode, i.e. the live `Encoder` wasn't left in a broken state by the switch.
    #[tokio::test]
    async fn update_options_hot_applies_bitrate_and_preset_without_breaking_encoding() {
        use mumble_client::mumble_proto::tcp::Version;

        const KEY_SIZE: usize = 16;
        const NONCE_SIZE: usize = 16;
        let key = vec![9u8; KEY_SIZE];
        let client_nonce = vec![3u8; NONCE_SIZE];
        let server_nonce = vec![4u8; NONCE_SIZE];
        let client_crypt_setup =
            CryptSetup { key: Some(key.clone()), client_nonce: Some(client_nonce.clone()), server_nonce: Some(server_nonce.clone()) };
        let server_crypt_setup = CryptSetup { key: Some(key), client_nonce: Some(server_nonce), server_nonce: Some(client_nonce) };
        let server_version = Version { version_v2: Some(mumble_client::handshake::pack_version_v2(1, 5, 735)), ..Default::default() };
        let mut outcome = HandshakeOutcome::default();
        outcome.session = 1;
        outcome.crypt_setup = Some(SecretCryptSetup::from(client_crypt_setup));
        outcome.server_version = Some(server_version.clone());

        let setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        // Starts `Balanced` (this app's default), same as every other connection — the point of this
        // test is the mid-session *switch*, not the starting preset.
        let options = VoiceOptions { aec_enabled: false, ..Default::default() };
        let (client_socket, mut client_path) = VoicePath::start(&setup, outcome.crypt_setup.as_ref(), outcome.server_version.as_ref(), options, Arc::new(LevelStats::default()), 1, &TransportStart::default()).await.unwrap();
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_socket.connect(server_socket.local_addr().unwrap()).await.unwrap();
        server_socket.connect(client_socket.local_addr().unwrap()).await.unwrap();

        let server_encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let mut server_session = VoiceSession::new(
            &SecretCryptSetup::from(server_crypt_setup),
            Some(&server_version),
            server_encoder,
        )
        .unwrap();

        // Switches quality preset (bitrate + application mode) mid-session, on an already-`start`ed
        // connection — exactly the case `update_options`'s doc describes as now hot-appliable.
        client_path.update_options(VoiceOptions { quality_preset: QualityPreset::Ultra, aec_enabled: false, ..Default::default() });

        let pcm = vec![321i16; crate::audio::FRAME_SAMPLES];
        client_socket.send(client_path.encode_frame(&pcm, false).unwrap()).await.unwrap();

        let mut buf = [0u8; 2048];
        let n = server_socket.recv(&mut buf).await.unwrap();
        match server_session.decode_packet(&buf[..n]).unwrap() {
            VoiceEvent::Audio { pcm, is_terminator, .. } => {
                assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES, "packetization is unaffected by the preset switch, as documented");
                assert!(!is_terminator);
            }
            other => panic!("expected VoiceEvent::Audio, got {other:?}"),
        }
    }

    /// A peer `VoiceSession` for the tunnel tests: crypto keys are irrelevant there, since the tunnel
    /// payload is plaintext.
    fn tunnel_peer_session() -> VoiceSession {
        VoiceSession::new(
            &SecretCryptSetup::from(CryptSetup {
                key: Some(vec![5u8; 16]),
                client_nonce: Some(vec![6u8; 16]),
                server_nonce: Some(vec![7u8; 16]),
            }),
            None,
            Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap(),
        )
        .unwrap()
    }

    /// WP-R02: outgoing tunnel frames are plaintext voice packets a peer decodes without any shared
    /// crypto state, and they share `encode_frame`'s `frame_number` sequence across transport switches.
    #[test]
    fn tunnel_frames_are_plaintext_and_share_the_frame_sequence() {
        let mut path = test_voice_path();
        let mut peer = tunnel_peer_session();
        let pcm = vec![123i16; crate::audio::FRAME_SAMPLES];

        let payload = path.encode_tunnel_frame(&pcm, false).unwrap().to_vec();
        match peer.decode_tunnel_packet(&payload).unwrap() {
            VoiceEvent::Audio { frame_number, pcm, is_terminator, .. } => {
                assert_eq!(frame_number, 0);
                assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES);
                assert!(!is_terminator);
            }
            other => panic!("expected VoiceEvent::Audio, got {other:?}"),
        }

        // The encrypted UDP datagram is not a valid tunnel payload, which is what the old code sent.
        let datagram = path.encode_frame(&pcm, false).unwrap().to_vec();
        assert!(peer.decode_tunnel_packet(&datagram).is_err());

        let payload = path.encode_tunnel_frame(&pcm, true).unwrap().to_vec();
        assert!(payload.len() <= MAX_UDP_PACKET_SIZE);
        match peer.decode_tunnel_packet(&payload).unwrap() {
            VoiceEvent::Audio { frame_number, is_terminator, .. } => {
                assert_eq!(frame_number, 2 * FRAME_NUMBER_STEP);
                assert!(is_terminator);
            }
            other => panic!("expected VoiceEvent::Audio, got {other:?}"),
        }
    }

    /// WP-R02: an incoming tunnel payload is decoded as plaintext and fed to the jitter buffer; a payload
    /// that does not parse is dropped without ever counting towards a crypt resync request.
    #[test]
    fn tunnelled_voice_is_decoded_without_decryption_and_never_requests_resync() {
        let mut path = test_voice_path();
        let mut peer = tunnel_peer_session();
        let pcm = vec![321i16; crate::audio::FRAME_SAMPLES];
        let mut payload = BytesMut::new();
        peer.encode_tunnel_audio_frame_into(&pcm, 0, 0, false, &mut payload).unwrap();
        // A client-side encoder leaves `sender_session` at 0; announce it so the frame plays (STEP 9.9).
        path.add_known_session(0);

        let now = ClockInstant::now();
        match path.handle_incoming(&payload, Transport::Tunnel, now) {
            IncomingOutcome::Audio { frame_number, samples, is_terminator, .. } => {
                assert_eq!(frame_number, 0);
                assert_eq!(samples, crate::audio::FRAME_SAMPLES);
                assert!(!is_terminator);
            }
            _ => panic!("expected IncomingOutcome::Audio"),
        }
        let crypt = path.ping_stats();
        assert_eq!((crypt.good, crypt.late, crypt.lost, crypt.resync), (0, 0, 0, 0), "the tunnel must not touch the OCB2 state");

        // An encrypted datagram (what a peer would send over UDP) arriving through the tunnel, many times
        // over, well past the resync rule's 5 s.
        let datagram = peer.encode_audio_frame(&pcm, 0, 1, false).unwrap();
        for i in 0..64u64 {
            let outcome = path.handle_incoming(&datagram, Transport::Tunnel, now + Duration::from_secs(i));
            assert!(matches!(outcome, IncomingOutcome::MalformedTunnelPacket));
        }
        assert!(matches!(path.handle_incoming(&[0x20], Transport::Tunnel, now), IncomingOutcome::MalformedTunnelPacket));
    }

    #[test]
    fn drain_capture_discards_frames_while_ptt_is_off() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(1).unwrap();
        }

        let mut path = test_voice_path();
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert!(frames.is_empty(), "a full frame must be drained (so the ring can't overflow) but not transmitted");
    }

    #[test]
    fn drain_capture_returns_frames_while_ptt_is_on() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(7).unwrap();
        }

        let mut path = test_voice_path();
        let frames = drain(&mut path, &mut consumer, true, Instant::now());
        assert_eq!(frames.len(), 1);
        // STEP 6c phase 2: `DspStage::process_capture` runs unconditionally before the transmit
        // decision, so the samples are no longer a byte-for-byte echo of what went in (NS/AGC legitimately
        // changes them) — only length and the terminator flag are still exact-match testable here.
        let (pcm, is_terminator) = &frames[0];
        assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES);
        assert!(!is_terminator);
    }

    #[test]
    fn drain_capture_emits_a_padded_terminator_on_ptt_release() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..10 {
            producer.push(9).unwrap();
        }

        let mut path = test_voice_path();
        // PTT down with less than a full frame buffered: nothing to send yet, but this is the edge
        // that primes `was_talking` for the release below.
        assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty());

        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert!(is_terminator);
        // STEP 6c phase 2: NS/AGC runs on this padded frame too (for consistency -- see
        // `drain_capture`'s doc), so its samples aren't exactly "9 then zero-padding" anymore; only
        // the length is still exact-match testable.
        assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES);
    }

    /// The others wait for the end of a speech, also when it falls on the end of a packet.
    #[test]
    fn a_speech_that_ends_with_a_full_packet_is_ended_once() {
        let packets = [(SAMPLES_PER_10MS, 1, 6), (crate::audio::FRAME_SAMPLES, 2, 3), (crate::audio::FRAME_SAMPLES * 3, 6, 1)];
        for (packet_samples, step, full_packets) in packets {
            let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
            let mut path = test_voice_path_with_packetization(packet_samples, step, 1);
            producer.push_entire_slice(&[5; crate::audio::FRAME_SAMPLES * 3]).unwrap();
            assert_eq!(drain(&mut path, &mut consumer, true, Instant::now()).len(), full_packets);

            let frames = drain(&mut path, &mut consumer, false, Instant::now());
            assert_eq!(frames, [(vec![0; packet_samples], true)]);
            assert!(!path.is_transmitting());
            assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty(), "and only once");
        }
    }

    /// A whisper that ends with a full packet is ended for those who heard it, before the channel hears anything.
    #[test]
    fn a_whisper_that_ends_with_a_full_packet_is_ended_at_its_audience() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        let mut path = test_voice_path();
        path.set_destination(WHISPER);
        drain(&mut path, &mut consumer, false, Instant::now());
        producer.push_entire_slice(&[5; crate::audio::FRAME_SAMPLES]).unwrap();
        assert_eq!(drain(&mut path, &mut consumer, false, Instant::now()).len(), 1);
        path.set_destination(Destination::Channel);
        assert_eq!(drain(&mut path, &mut consumer, false, Instant::now()), [(vec![0; crate::audio::FRAME_SAMPLES], true)]);
        assert_eq!(target_of(&mut path), 4);
        assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty());
    }

    /// Muting often ends a sentence, whose last sounds are no reason for a reminder.
    #[test]
    fn speech_that_begins_while_muted_is_noticed() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        let mut path = test_voice_path();
        let mut speaks = |path: &mut VoicePath, key: bool| {
            producer.push_entire_slice(&[9_000; crate::audio::FRAME_SAMPLES]).unwrap();
            drain(path, &mut consumer, key, Instant::now());
            path.speaks_while_muted()
        };
        assert!(!speaks(&mut path, true), "heard");
        path.set_self_mute(true);
        assert!(!speaks(&mut path, true), "the same speech");
        assert!(!speaks(&mut path, false));
        assert!(speaks(&mut path, true));
        assert!(speaks(&mut path, true), "as long as it lasts");
        path.set_self_mute(false);
        assert!(!speaks(&mut path, true));

        assert!(!speaks(&mut path, false));
        path.set_silenced_by_server(true);
        assert!(speaks(&mut path, true));
        assert!(!path.is_transmitting());
        path.set_silenced_by_server(false);

        assert!(!speaks(&mut path, false));
        path.set_push_to_mute(true);
        assert!(!speaks(&mut path, true), "whoever holds this key knows it");
        path.set_push_to_mute(false);

        path.transmit_mode = TransmitMode::Continuous;
        path.set_self_mute(true);
        assert!(!speaks(&mut path, false));
        assert!(!speaks(&mut path, false), "it says nothing about speech");
        path.set_destination(WHISPER);
        speaks(&mut path, false);
        assert!(speaks(&mut path, false), "a key does");
    }

    /// The microphone delivers its audio in pieces that are no whole frames.
    #[test]
    fn a_muted_user_sends_nothing_between_two_frames_either() {
        for (mode, by_key) in [(TransmitMode::Continuous, false), (TransmitMode::Continuous, true), (TransmitMode::Ptt, false), (TransmitMode::Ptt, true)] {
            let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
            let mut path = test_voice_path();
            path.transmit_mode = mode;
            path.set_self_mute(!by_key);
            path.set_push_to_mute(by_key);
            for recorded in [0, crate::audio::FRAME_SAMPLES * 3 / 2, 0, crate::audio::FRAME_SAMPLES] {
                producer.push_entire_slice(&vec![9_000; recorded]).unwrap();
                assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty(), "{mode:?}");
                assert!(!path.is_transmitting(), "{mode:?}");
            }
        }
    }

    /// Nothing recorded before leaves once something else has the microphone, only the end of the speech.
    #[test]
    fn stopping_ends_the_speech_without_its_unsent_audio() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        let mut path = test_voice_path();
        let mut frames = OutgoingFrames::default();
        path.stop_speaking(&mut frames);
        assert_eq!(frames.iter().count(), 0, "nobody spoke");

        producer.push_entire_slice(&[9_000; crate::audio::FRAME_SAMPLES * 3 / 2]).unwrap();
        assert_eq!(drain(&mut path, &mut consumer, true, Instant::now()).len(), 1);
        path.stop_speaking(&mut frames);
        assert_eq!(frames.iter().collect::<Vec<_>>(), [(&[0; crate::audio::FRAME_SAMPLES][..], true)]);
        assert!(!path.is_transmitting());
        path.stop_speaking(&mut frames);
        assert_eq!(frames.iter().count(), 0, "only once");
        assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty(), "the rest is forgotten");
    }

    /// A1 (upstream PR #7134): capture that stops mid-spurt (device unplugged) must end the spurt
    /// after `CAPTURE_STALL_TIMEOUT` — one terminator, talking indicator off — not leave it on forever.
    #[test]
    fn a_capture_stall_mid_spurt_ends_the_spurt_with_one_terminator() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }
        let mut path = test_voice_path();
        path.transmit_mode = TransmitMode::Continuous;
        let t0 = Instant::now();
        assert_eq!(drain(&mut path, &mut consumer, false, t0).len(), 1);
        assert!(path.is_transmitting());

        // Still within the stall window: nothing sent, still talking.
        assert!(drain(&mut path, &mut consumer, false, t0 + Duration::from_millis(100)).is_empty());
        assert!(path.is_transmitting());

        // Past it: exactly one (silent, full-length) terminator, indicator off.
        let frames = drain(&mut path, &mut consumer, false, t0 + Duration::from_millis(250));
        assert_eq!(frames.len(), 1);
        assert!(frames[0].1, "the stall must send a terminator");
        assert_eq!(frames[0].0.len(), crate::audio::FRAME_SAMPLES);
        assert!(!path.is_transmitting());

        // And only once.
        assert!(drain(&mut path, &mut consumer, false, t0 + Duration::from_millis(400)).is_empty());

        // Capture coming back resumes transmission.
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }
        assert_eq!(drain(&mut path, &mut consumer, false, t0 + Duration::from_millis(420)).len(), 1);
        assert!(path.is_transmitting());
    }

    /// Same as above under push-to-talk with the key still held: the stall wins over the key.
    #[test]
    fn a_capture_stall_ends_a_ptt_spurt_even_while_the_key_is_held() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES + 10 {
            producer.push(3).unwrap();
        }
        let mut path = test_voice_path();
        let t0 = Instant::now();
        assert_eq!(drain(&mut path, &mut consumer, true, t0).len(), 1);
        let frames = drain(&mut path, &mut consumer, true, t0 + Duration::from_millis(250));
        assert_eq!(frames.len(), 1);
        assert!(frames[0].1);
        assert!(!path.is_transmitting());
    }

    /// PTT pressed while capture never delivered anything at all (device already dead at connect):
    /// the indicator may flash for the stall window but must not stay on.
    #[test]
    fn ptt_with_no_capture_at_all_does_not_stay_transmitting() {
        let (_producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES);
        let mut path = test_voice_path();
        let t0 = Instant::now();
        drain(&mut path, &mut consumer, true, t0);
        drain(&mut path, &mut consumer, true, t0 + Duration::from_millis(250));
        assert!(!path.is_transmitting());
    }

    #[test]
    fn drain_capture_is_a_noop_release_edge_when_never_talking() {
        let (_producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES);
        let mut path = test_voice_path();
        assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty());
    }

    /// CLAUDE.md hot-path rule: steady-state ticks reuse the packet buffers and the capture scratch
    /// instead of allocating per packet.
    #[test]
    fn drain_capture_reuses_its_buffers_across_ticks() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        let mut path = test_voice_path();
        path.transmit_mode = TransmitMode::Continuous;
        let mut frames = OutgoingFrames::default();

        let mut first_packet_ptr = None;
        for _ in 0..3 {
            for _ in 0..crate::audio::FRAME_SAMPLES {
                producer.push(3).unwrap();
            }
            path.drain_capture(&mut consumer, false, Instant::now(), &mut frames);
            assert_eq!(frames.iter().count(), 1);
            let ptr = frames.packets[0].as_ptr();
            assert_eq!(*first_packet_ptr.get_or_insert(ptr), ptr, "the packet buffer must be reused, not reallocated");
        }
        assert!(path.capture_scratch.capacity() >= crate::audio::FRAME_SAMPLES, "the capture scratch keeps its capacity");
        assert!(path.packet_acc.is_empty());
    }

    #[test]
    fn continuous_mode_transmits_regardless_of_ptt_state() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }

        let mut path = test_voice_path();
        path.transmit_mode = TransmitMode::Continuous;
        // `ptt_down: false` — a plain `Ptt`-mode path would discard this; `Continuous` must not.
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert_eq!(pcm.len(), crate::audio::FRAME_SAMPLES); // NS/AGC changes the samples, see phase 2's other tests
        assert!(!is_terminator);
        assert!(path.is_transmitting());
    }

    /// Bugfix: self-muted must suppress transmission unconditionally, regardless of transmit mode —
    /// `Continuous` is the strongest possible case, since it would otherwise always transmit no matter
    /// what `ptt_down` says.
    #[test]
    fn self_mute_suppresses_transmission_even_in_continuous_mode() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }

        let mut path = test_voice_path();
        path.transmit_mode = TransmitMode::Continuous;
        path.set_self_mute(true);
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert!(frames.is_empty(), "a self-muted user must not transmit, even in Continuous mode");
        assert!(!path.is_transmitting(), "the talking indicator must not light up while self-muted");
    }

    /// A self-mute toggled back off resumes normal transmission — proves `set_self_mute` isn't a
    /// one-way trip and the gate re-checks live on every call, not just at `VoicePath::start`.
    #[test]
    fn unmuting_resumes_transmission() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }

        let mut path = test_voice_path();
        path.transmit_mode = TransmitMode::Continuous;
        path.set_self_mute(true);
        assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty());

        path.set_self_mute(false);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
        assert!(path.is_transmitting());
    }

    /// STEP 7.1: `update_options` (the hot-apply path) must have the exact same observable effect as
    /// building a fresh `VoicePath` with the new mode already set — proves the settings page's live
    /// toggle actually takes hold, not just that the field got assigned.
    #[test]
    fn update_options_switches_transmit_mode_on_a_live_path() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }

        let mut path = test_voice_path();
        assert_eq!(path.transmit_mode, TransmitMode::Ptt);

        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Continuous, ..Default::default() });

        assert_eq!(path.transmit_mode, TransmitMode::Continuous);
        // `ptt_down: false` — only `Continuous` (not the `Ptt` this path started as) transmits here.
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
    }

    #[test]
    fn update_options_builds_a_vad_gate_only_under_voice_mode() {
        let mut path = test_voice_path();
        assert!(path.voice_activation.is_none());

        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Voice, vad_threshold: 0.5, ..Default::default() });
        assert!(path.voice_activation.is_some());

        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Ptt, ..Default::default() });
        assert!(path.voice_activation.is_none());
    }

    /// STEP 7.6 (Bug 1 fix): `vad_threshold` must persist through `update_options` regardless of the
    /// *current* transmit mode -- before this field existed independently, editing the threshold while
    /// the connection wasn't already in `Voice` mode was a silent no-op (see `TransmitMode`'s own doc).
    #[test]
    fn update_options_persists_vad_threshold_even_while_not_in_voice_mode() {
        let mut path = test_voice_path();
        assert_eq!(path.transmit_mode, TransmitMode::Ptt);

        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Ptt, vad_threshold: 0.8, ..Default::default() });

        // Switching into Voice mode afterward picks up the threshold set while still on Ptt, not a
        // reset-to-default one.
        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Voice, vad_threshold: 0.8, ..Default::default() });
        assert_eq!(path.voice_activation.as_ref().map(VoiceActivation::threshold), Some(0.8));
    }

    /// STEP 7.6 hotfix: a `settings.toml` written by any pre-STEP-7.6 build serializes `TransmitMode::
    /// Voice`'s old `f32` payload as a TOML inline table (`transmit_mode = { Voice = 0.7 }`), a shape a
    /// plain derive no longer accepts now that the variant carries no payload. This must still parse --
    /// see [`TransmitMode`]'s own doc for why silently failing here would be far worse than losing the
    /// threshold value itself.
    #[test]
    fn transmit_mode_deserializes_the_legacy_voice_with_threshold_shape() {
        #[derive(Deserialize)]
        struct Wrapper {
            transmit_mode: TransmitMode,
        }
        let legacy: Wrapper = toml::from_str("transmit_mode = { Voice = 0.7 }\n").expect("legacy shape must still parse");
        assert_eq!(legacy.transmit_mode, TransmitMode::Voice);
    }

    /// The current (STEP 7.6+) shape — a bare string, since no variant carries a payload anymore — must
    /// keep working too; the legacy fallback above must not be the *only* shape accepted.
    #[test]
    fn transmit_mode_deserializes_every_current_shape() {
        #[derive(Deserialize)]
        struct Wrapper {
            transmit_mode: TransmitMode,
        }
        let parse = |mode: &str| toml::from_str::<Wrapper>(&format!("transmit_mode = \"{mode}\"\n")).unwrap().transmit_mode;
        assert_eq!(parse("Ptt"), TransmitMode::Ptt);
        assert_eq!(parse("Voice"), TransmitMode::Voice);
        assert_eq!(parse("Continuous"), TransmitMode::Continuous);
    }

    /// The bug this hotfix actually targets: a *whole* pre-STEP-7.6 `VoiceOptions` blob (every other
    /// field populated with a non-default value) must survive parsing a legacy `transmit_mode` instead of
    /// the entire struct falling back to `VoiceOptions::default()` — see [`TransmitMode`]'s doc for why a
    /// whole-file fallback silently re-triggers `main.rs`'s forced first-run Audio Wizard.
    #[test]
    fn voice_options_survives_a_legacy_transmit_mode_without_losing_every_other_field() {
        let legacy_toml = "\
            transmit_mode = { Voice = 0.7 }\n\
            aec_enabled = false\n\
            ns_level = \"Low\"\n\
            agc_enabled = false\n\
            agc_max_gain_db = 12.0\n\
            quality_preset = \"Ultra\"\n\
            custom_bitrate_bps = 96000\n\
            custom_frame_duration_ms = 40\n\
            low_delay_mode = false\n\
            jitter_buffer_margin_ms = 25\n\
        ";
        let options: VoiceOptions = toml::from_str(legacy_toml).expect("a legacy transmit_mode must not fail the whole struct");
        assert_eq!(options.transmit_mode, TransmitMode::Voice);
        assert_eq!(options.vad_threshold, VoiceOptions::default().vad_threshold, "the legacy threshold payload itself is an accepted loss");
        assert!(!options.aec_enabled, "every other field must survive untouched, not silently reset to Default");
        assert_eq!(options.noise, NoiseOptions { filter: NsFilter::Standard, level: NsLevel::Low });
        assert_eq!(options.agc_max_gain_db, 12.0);
        assert_eq!(options.jitter_buffer_margin_ms, 25);
    }

    // --- STEP 7.3: voice quality/latency presets --------------------------------------------------

    #[test]
    fn effective_bitrate_and_frame_ms_returns_the_three_fixed_presets_exactly() {
        // Mirrors `AudioWizard::on_qrbQualityLow/Balanced/Ultra_clicked` (READ-ONLY reference,
        // `AudioWizard.cpp:742-764`).
        let low = VoiceOptions { quality_preset: QualityPreset::Low, ..Default::default() };
        assert_eq!(low.effective_bitrate_and_frame_ms(), (16_000, 60));

        let balanced = VoiceOptions { quality_preset: QualityPreset::Balanced, ..Default::default() };
        assert_eq!(balanced.effective_bitrate_and_frame_ms(), (40_000, 20));

        let ultra = VoiceOptions { quality_preset: QualityPreset::Ultra, ..Default::default() };
        assert_eq!(ultra.effective_bitrate_and_frame_ms(), (72_000, 10));
    }

    #[test]
    fn shorter_packets_take_more_bandwidth() {
        let bandwidth = |quality_preset| VoiceOptions { quality_preset, ..Default::default() }.network_bandwidth();
        // 37 bytes of headers 50 times a second, and 36 bytes 100 times.
        assert_eq!(bandwidth(QualityPreset::Balanced), 40_000 + 14_800);
        assert_eq!(bandwidth(QualityPreset::Ultra), 72_000 + 28_800);
    }

    #[test]
    fn effective_bitrate_and_frame_ms_reads_the_custom_fields_only_under_custom() {
        let options = VoiceOptions {
            quality_preset: QualityPreset::Custom,
            custom_bitrate_bps: 24_000,
            custom_frame_duration_ms: 40,
            ..Default::default()
        };
        assert_eq!(options.effective_bitrate_and_frame_ms(), (24_000, 40));
    }

    #[test]
    fn custom_frame_duration_normalizes_to_the_nearest_valid_opus_frame_size() {
        // libopus only accepts 10/20/40/60ms as a single frame at this app's 10ms base unit (2.5/5ms
        // excluded, see `VALID_FRAME_DURATIONS_MS`'s doc) — 30 and 50 are exactly the midpoints, and
        // `min_by_key` returns the *first* minimal element on a tie, so they fall to the lower
        // neighbor (20, 40) rather than the higher one.
        let at = |ms| VoiceOptions { quality_preset: QualityPreset::Custom, custom_frame_duration_ms: ms, ..Default::default() };
        assert_eq!(at(1).effective_bitrate_and_frame_ms().1, 10);
        assert_eq!(at(10).effective_bitrate_and_frame_ms().1, 10);
        assert_eq!(at(30).effective_bitrate_and_frame_ms().1, 20);
        assert_eq!(at(40).effective_bitrate_and_frame_ms().1, 40);
        assert_eq!(at(50).effective_bitrate_and_frame_ms().1, 40);
        assert_eq!(at(60).effective_bitrate_and_frame_ms().1, 60);
        assert_eq!(at(1000).effective_bitrate_and_frame_ms().1, 60);
    }

    #[test]
    fn resolved_preset_mirrors_audioinputs_three_way_selection() {
        // Mirrors `AudioInput::AudioInput`'s `opusState` selection (READ-ONLY reference,
        // `AudioInput.cpp:228-241`) — low delay only above 64000bps *and* only with the checkbox on;
        // `Audio` from 32000bps up regardless of the checkbox; `Voip` below that.
        let at = |bps, low_delay| VoiceOptions {
            quality_preset: QualityPreset::Custom,
            custom_bitrate_bps: bps,
            low_delay_mode: low_delay,
            ..Default::default()
        };
        assert_eq!(at(16_000, true).resolved_preset(), Preset::Voip);
        assert_eq!(at(31_999, true).resolved_preset(), Preset::Voip);
        assert_eq!(at(32_000, true).resolved_preset(), Preset::Audio);
        assert_eq!(at(63_999, true).resolved_preset(), Preset::Audio);
        assert_eq!(at(64_000, true).resolved_preset(), Preset::LowDelay);
        assert_eq!(at(72_000, true).resolved_preset(), Preset::LowDelay);
        // The checkbox is a no-op below 64000bps, matching the original exactly.
        assert_eq!(at(40_000, false).resolved_preset(), Preset::Audio);
        // Above 64000bps, turning it off falls back to `Audio` (quality-over-delay), not `Voip`.
        assert_eq!(at(72_000, false).resolved_preset(), Preset::Audio);
    }

    /// Exercises the exact two calls `VoicePath::start` makes to build its `Encoder` (`Encoder::new`
    /// with the resolved preset, then `set_bitrate`) for all three fixed presets, reading the result
    /// back via `codec.rs`'s own `bitrate()` getter — as close as this module can get to proving the
    /// wiring is correct without an accessor into a live `VoiceSession`'s encoder (see
    /// `update_options`'s doc for why that accessor doesn't exist and hot-apply isn't possible).
    #[test]
    fn quality_presets_apply_to_a_real_encoder_exactly_as_voicepath_start_builds_one() {
        for preset in [QualityPreset::Low, QualityPreset::Balanced, QualityPreset::Ultra] {
            let options = VoiceOptions { quality_preset: preset, ..Default::default() };
            let (bitrate_bps, _frame_ms) = options.effective_bitrate_and_frame_ms();
            let mut encoder =
                Encoder::new(Channels::Mono, SAMPLE_RATE, options.resolved_preset()).unwrap();
            encoder.set_bitrate(Bitrate::Bits(bitrate_bps)).unwrap();
            assert_eq!(encoder.bitrate().unwrap(), Bitrate::Bits(bitrate_bps));
            assert_eq!(encoder.preset(), options.resolved_preset());
        }
    }

    #[test]
    fn drain_capture_accumulates_three_20ms_chunks_into_one_60ms_low_preset_packet() {
        let packet_samples = crate::audio::SAMPLES_PER_10MS * 6; // 60ms, `QualityPreset::Low`
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(packet_samples * 2);
        let mut path = test_voice_path_with_packetization(packet_samples, 6, 1);

        // First two 20ms captures: not enough yet for one 60ms packet.
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(5).unwrap();
        }
        assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty());
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(5).unwrap();
        }
        assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty());

        // Third 20ms capture completes the 60ms packet.
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(5).unwrap();
        }
        let frames = drain(&mut path, &mut consumer, true, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert_eq!(pcm.len(), packet_samples);
        assert!(!is_terminator);
    }

    #[test]
    fn drain_capture_splits_one_20ms_chunk_into_two_10ms_ultra_preset_packets() {
        let packet_samples = crate::audio::SAMPLES_PER_10MS; // 10ms, `QualityPreset::Ultra`
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 2);
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(3).unwrap();
        }

        let mut path = test_voice_path_with_packetization(packet_samples, 1, 1);
        let frames = drain(&mut path, &mut consumer, true, Instant::now());
        assert_eq!(frames.len(), 2, "one 20ms capture cycle must yield two 10ms packets");
        for (pcm, is_terminator) in &frames {
            assert_eq!(pcm.len(), packet_samples);
            assert!(!is_terminator);
        }
    }

    #[test]
    fn drain_capture_pads_a_low_preset_terminator_to_the_full_60ms_packet() {
        let packet_samples = crate::audio::SAMPLES_PER_10MS * 6; // 60ms, `QualityPreset::Low`
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(packet_samples * 2);
        let mut path = test_voice_path_with_packetization(packet_samples, 6, 1);

        // One full 20ms chunk (a third of a 60ms packet), then release before a second chunk arrives.
        for _ in 0..crate::audio::FRAME_SAMPLES {
            producer.push(4).unwrap();
        }
        assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty());

        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert!(is_terminator);
        // Padded up to the *packet's* duration (60ms), not just the leftover 20ms capture tail.
        assert_eq!(pcm.len(), packet_samples);
    }

    #[test]
    fn encode_frame_steps_frame_number_by_this_connections_own_frame_number_step() {
        // A 60ms (`Low`) connection must advance `frame_number` by 6 per packet, not the default 2.
        // `encode_frame` is pure (no I/O — see its own doc), so this only needs to exercise the encode
        // + `frame_number` bookkeeping directly, no socket/peer involved at all.
        let packet_samples = crate::audio::SAMPLES_PER_10MS * 6;
        let mut path = test_voice_path_with_packetization(packet_samples, 6, 1);
        let pcm = vec![0i16; packet_samples];

        assert_eq!(path.frame_number, 0);
        path.encode_frame(&pcm, false).unwrap();
        assert_eq!(path.frame_number, 6);
        path.encode_frame(&pcm, false).unwrap();
        assert_eq!(path.frame_number, 12);
    }

    #[test]
    fn a_new_packet_duration_applies_to_a_running_connection() {
        let ten_ms = crate::audio::SAMPLES_PER_10MS;
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(ten_ms * 12);
        let mut path = test_voice_path_with_packetization(ten_ms * 6, 6, 1);
        path.transmit_mode = TransmitMode::Continuous;
        for _ in 0..ten_ms * 4 {
            producer.push(3).unwrap();
        }
        assert!(drain(&mut path, &mut consumer, false, Instant::now()).is_empty(), "40 ms wait for a packet of 60");

        path.update_options(VoiceOptions {
            transmit_mode: TransmitMode::Continuous,
            quality_preset: QualityPreset::Ultra,
            aec_enabled: false,
            ..Default::default()
        });
        for _ in 0..ten_ms * 2 {
            producer.push(3).unwrap();
        }
        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.iter().map(|(pcm, _)| pcm.len()).collect::<Vec<_>>(), [ten_ms; 6]);
        assert_eq!(path.frame_number_step, 1);
    }

    #[test]
    fn push_to_mute_silences_every_transmit_mode_and_ends_the_spurt() {
        for mode in [TransmitMode::Ptt, TransmitMode::Continuous] {
            let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
            let mut path = test_voice_path();
            path.transmit_mode = mode;
            let mut talk = |path: &mut VoicePath| {
                for _ in 0..crate::audio::FRAME_SAMPLES {
                    producer.push(3).unwrap();
                }
                drain(path, &mut consumer, true, Instant::now())
            };
            assert_eq!(talk(&mut path).len(), 1);
            path.set_push_to_mute(true);
            talk(&mut path);
            assert!(!path.is_transmitting(), "{mode:?}");
            assert!(talk(&mut path).is_empty(), "{mode:?}");
            path.set_push_to_mute(false);
            assert_eq!(talk(&mut path).len(), 1, "{mode:?}");
        }
    }

    #[test]
    fn quality_goes_down_only_as_much_as_the_server_requires() {
        let balanced = VoiceOptions::default();
        let within = |options: VoiceOptions, limit| options.within_bandwidth(Some(limit)).effective_bitrate_and_frame_ms();
        assert_eq!(balanced.within_bandwidth(None), balanced);
        assert_eq!(balanced.within_bandwidth(Some(54_800)), balanced, "exactly at the limit");
        assert_eq!(within(balanced, 50_000), (35_000, 20));
        assert_eq!(within(balanced, 48_000), (40_000, 40), "longer packets are enough");
        assert_eq!(within(balanced, 32_000), (24_000, 40));
        let ultra = VoiceOptions { quality_preset: QualityPreset::Ultra, ..Default::default() };
        assert_eq!(within(ultra, 72_000), (43_000, 10));
        assert_eq!(within(ultra, 64_000), (49_000, 20));
        assert_eq!(within(ultra, 1), (8_000, 40), "never below 8 kbit/s");
        for limit in (16_000..100_000).step_by(1_000) {
            let located = VoiceOptions { with_position: true, ..ultra };
            assert!(located.within_bandwidth(Some(limit)).network_bandwidth() <= limit.max(18_600), "{limit}, with a position");
            assert!(ultra.within_bandwidth(Some(limit)).network_bandwidth() <= limit, "{limit}");
        }
    }

    /// STEP 7.5: `drain_capture` on a stereo (`channels == 2`) connection must treat the ring/`packet_acc`
    /// as interleaved -- a packet's real length is `packet_samples * 2`, not `packet_samples` (a stereo
    /// buffer silently treated as mono-length would desync L/R by feeding the encoder half a packet).
    #[test]
    fn drain_capture_stereo_packetizes_interleaved_samples_not_mono_length() {
        let packet_samples = crate::audio::FRAME_SAMPLES; // Balanced-shaped: one chunk == one packet
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        // One interleaved 20ms stereo chunk == `FRAME_SAMPLES * 2` raw items.
        for _ in 0..(crate::audio::FRAME_SAMPLES * 2) {
            producer.push(11).unwrap();
        }

        let mut path = test_voice_path_with_packetization(packet_samples, 2, 2);
        let frames = drain(&mut path, &mut consumer, true, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert_eq!(pcm.len(), packet_samples * 2, "a stereo packet must be twice the per-channel sample count, interleaved");
        assert!(!is_terminator);
    }

    /// STEP 7.5: the PTT-release terminator must pad up to the full *interleaved* packet length too.
    #[test]
    fn drain_capture_stereo_terminator_pads_to_the_full_interleaved_packet() {
        let packet_samples = crate::audio::FRAME_SAMPLES;
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        // Fewer raw items than one full interleaved chunk needs.
        for _ in 0..10 {
            producer.push(6).unwrap();
        }

        let mut path = test_voice_path_with_packetization(packet_samples, 2, 2);
        assert!(drain(&mut path, &mut consumer, true, Instant::now()).is_empty());

        let frames = drain(&mut path, &mut consumer, false, Instant::now());
        assert_eq!(frames.len(), 1);
        let (pcm, is_terminator) = &frames[0];
        assert!(is_terminator);
        assert_eq!(pcm.len(), packet_samples * 2);
    }

    /// STEP 7.5: `update_options` must never change the connection's capture channel count — it's a
    /// stream-level fact fixed at `start`, not a `VoiceOptions` field (see `update_options`'s own doc).
    /// Proven the same way `update_options_leaves_packetization_untouched_on_a_live_connection` proves
    /// its own claim: exercise the real behavior (packetization stays stereo-shaped) rather than just
    /// asserting a private field.
    #[test]
    fn update_options_does_not_change_the_capture_channel_count() {
        let packet_samples = crate::audio::FRAME_SAMPLES;
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(crate::audio::FRAME_SAMPLES * 4);
        for _ in 0..(crate::audio::FRAME_SAMPLES * 2) {
            producer.push(11).unwrap();
        }
        let mut path = test_voice_path_with_packetization(packet_samples, 2, 2);

        path.update_options(VoiceOptions { noise: NoiseOptions { filter: NsFilter::Off, ..Default::default() }, ..Default::default() });

        let frames = drain(&mut path, &mut consumer, true, Instant::now());
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].0.len(), packet_samples * 2, "channel count must survive a hot-apply update_options call");
    }

    /// STEP 7.5: mirrors STEP 7.3's own `quality_presets_apply_to_a_real_encoder_exactly_as_voicepath_
    /// start_builds_one` precedent — `VoiceSession` takes ownership of its `Encoder` with no accessor
    /// back to it (see `update_options`'s doc), so there is no way to inspect a *live* `VoicePath`'s
    /// encoder directly. What's directly testable is that `Encoder::new` with the exact channel count
    /// `VoicePath::start` computes (`capture_channels.clamp(1, 2)`) really does build a working
    /// 2-channel encoder — combined with `drain_capture_stereo_packetizes_interleaved_samples_not_mono_
    /// length` above (which proves that *same* `channels` value, threaded through the same `start` call,
    /// correctly doubles the packetization math), this covers the one local variable `start` uses for
    /// both purposes without needing a live accessor.
    #[test]
    fn a_two_channel_encoder_is_exactly_what_voicepath_start_would_build_for_stereo_capture() {
        let encoder = Encoder::new(Channels::Stereo, SAMPLE_RATE, Preset::Audio).unwrap();
        assert_eq!(encoder.channels(), Channels::Stereo);
    }

    /// STEP 7.5: a full send round trip over a real UDP socket with genuinely interleaved-stereo-shaped
    /// PCM (`FRAME_SAMPLES * 2` raw `i16`s) must succeed without error — proves the whole capture-drain ->
    /// DSP -> encode -> encrypt -> send pipeline actually handles a stereo-sized buffer end to end, not
    /// just that construction doesn't panic.
    #[tokio::test]
    async fn a_stereo_encode_frame_then_manual_send_round_trips_over_a_real_udp_socket() {
        use mumble_client::mumble_proto::tcp::Version;

        const KEY_SIZE: usize = 16;
        const NONCE_SIZE: usize = 16;
        let key = vec![9u8; KEY_SIZE];
        let client_nonce = vec![3u8; NONCE_SIZE];
        let server_nonce = vec![4u8; NONCE_SIZE];
        let client_crypt_setup =
            CryptSetup { key: Some(key.clone()), client_nonce: Some(client_nonce.clone()), server_nonce: Some(server_nonce.clone()) };
        let server_version = Version { version_v2: Some(mumble_client::handshake::pack_version_v2(1, 5, 735)), ..Default::default() };
        let mut outcome = HandshakeOutcome::default();
        outcome.session = 1;
        outcome.crypt_setup = Some(SecretCryptSetup::from(client_crypt_setup));
        outcome.server_version = Some(server_version);

        let setup = VoiceSetup { peer: "127.0.0.1:0".parse().unwrap() };
        let options = VoiceOptions { aec_enabled: false, ..Default::default() };
        let (client_socket, mut client_path) =
            VoicePath::start(&setup, outcome.crypt_setup.as_ref(), outcome.server_version.as_ref(), options, Arc::new(LevelStats::default()), 2, &TransportStart::default()).await.unwrap();
        let server_socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        client_socket.connect(server_socket.local_addr().unwrap()).await.unwrap();
        server_socket.connect(client_socket.local_addr().unwrap()).await.unwrap();

        // Interleaved stereo PCM -- `crate::audio::FRAME_SAMPLES` per-channel samples, twice as many
        // raw `i16`s, matching what `VoicePath::start(.., capture_channels: 2)` builds its `Encoder` for.
        let pcm: Vec<i16> = (0..(crate::audio::FRAME_SAMPLES * 2)).map(|i| ((i % 2000) as i16) - 1000).collect();
        client_socket.send(client_path.encode_frame(&pcm, false).unwrap()).await.unwrap();

        let mut buf = [0u8; 2048];
        let n = server_socket.recv(&mut buf).await.unwrap();
        assert!(n > 0, "a real Opus/OCB2 packet must have been sent for a stereo-shaped capture frame");
    }

    // ------------------------------------------------------------------------------------------
    // STEP 9.6: allocation counts of the voice hot path (CLAUDE.md hot-path rule), with the counting
    // allocator of `crate::alloc_count`. Same method as librumble's `tests/alloc_free_voice.rs`: a
    // warm-up, then every measured call must allocate nothing.
    // ------------------------------------------------------------------------------------------

    const ALLOC_KEY: [u8; 16] = [0x42; 16];
    const ALLOC_WARM_UP_TICKS: usize = 50;
    const ALLOC_MEASURED_TICKS: usize = 500;

    fn alloc_nonce(epoch: u8) -> [u8; 16] {
        let mut n = [0u8; 16];
        n[1] = epoch;
        n
    }

    /// A `VoicePath` on a modern (protobuf) session, and the server's side of its crypto: `server`
    /// encrypts what the path decrypts, as a server relaying other users' voice.
    fn relay_rig() -> (VoicePath, mumble_client::voice_crypto::VoiceCryptState) {
        let mut path = test_voice_path();
        let setup = CryptSetup {
            key: Some(ALLOC_KEY.to_vec()),
            client_nonce: Some(alloc_nonce(1).to_vec()),
            server_nonce: Some(alloc_nonce(2).to_vec()),
        };
        let version = mumble_client::mumble_proto::tcp::Version {
            version_v2: Some(mumble_client::handshake::pack_version_v2(1, 5, 735)),
            ..Default::default()
        };
        path.session = VoiceSession::new(
            &SecretCryptSetup::from(setup),
            Some(&version),
            Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap(),
        )
        .unwrap();
        path.session.set_decode_channels(DECODE_CHANNELS);
        path.session.set_loss_concealment(LossConcealment::On);
        let server = mumble_client::voice_crypto::VoiceCryptState::new(
            &ALLOC_KEY,
            alloc_nonce(2),
            alloc_nonce(1),
        );
        (path, server)
    }

    /// Sets the session's decoder cap and the jitter buffer's stream cap from it, as `VoicePath::start`
    /// does with [`VOICE_MAX_DECODERS`].
    fn cap_decoders(path: &mut VoicePath, max: usize) {
        path.session
            .set_max_decoders(std::num::NonZeroUsize::new(max).unwrap());
        path.jitter.set_max_speakers(path.session.max_decoders());
    }

    /// One 20 ms Opus frame of a sine, from `encoder`.
    fn opus_frame(encoder: &mut Encoder) -> Vec<u8> {
        let mut opus = vec![0u8; 960];
        let len = encoder.encode_i16(&alloc_sine(0.05), &mut opus).unwrap();
        opus.truncate(len);
        opus
    }

    /// STEP 9.9 (WP-R03 D-5): voice from a session the server never announced is decoded (librumble
    /// keeps a decoder for it, within its cap) but creates no jitter stream and no talking change.
    #[test]
    fn voice_from_a_session_never_announced_is_not_played() {
        let (mut path, _server) = relay_rig();
        let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let now = ClockInstant::now();
        for frame in 0..3u64 {
            let outcome = path.handle_incoming(
                &relayed_audio(21, frame * FRAME_NUMBER_STEP, &opus_frame(&mut encoder)),
                Transport::Tunnel,
                now,
            );
            assert!(
                matches!(
                    outcome,
                    IncomingOutcome::UnknownSender { sender_session: 21 }
                ),
                "got {outcome:?}"
            );
        }
        assert_eq!(path.session.decoder_count(), 1, "decoded nonetheless");
        assert_eq!(path.jitter.speaker_count(), 0, "no stream");
        assert!(
            path.jitter_mut().take_talking_changes().is_empty(),
            "no talking change"
        );
    }

    /// STEP 9.9 (WP-R03 D-5): a session announced by a `UserState` plays; after its `UserRemove`
    /// (`forget_sender`) its voice no longer plays, until the server announces the session again (ids
    /// are reused).
    #[test]
    fn an_announced_session_plays_until_the_server_removes_it() {
        let (mut path, _server) = relay_rig();
        let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let now = ClockInstant::now();
        let mut frame = 0u64;
        let mut next = |path: &mut VoicePath, encoder: &mut Encoder| {
            frame += 1;
            path.handle_incoming(
                &relayed_audio(21, frame * FRAME_NUMBER_STEP, &opus_frame(encoder)),
                Transport::Tunnel,
                now,
            )
        };

        path.add_known_session(21);
        assert!(matches!(
            next(&mut path, &mut encoder),
            IncomingOutcome::Audio {
                sender_session: 21,
                ..
            }
        ));
        assert_eq!(path.jitter.speaker_count(), 1);
        assert_eq!(path.jitter_mut().take_talking_changes(), vec![(21, Some(HeardAs::Speech))]);

        path.forget_sender(21);
        assert_eq!(path.jitter_mut().take_talking_changes(), vec![(21, None)]);
        assert!(matches!(
            next(&mut path, &mut encoder),
            IncomingOutcome::UnknownSender { sender_session: 21 }
        ));
        assert_eq!(path.jitter.speaker_count(), 0);
        assert!(path.jitter_mut().take_talking_changes().is_empty());

        path.add_known_session(21);
        assert!(matches!(
            next(&mut path, &mut encoder),
            IncomingOutcome::Audio {
                sender_session: 21,
                ..
            }
        ));
        assert_eq!(path.jitter_mut().take_talking_changes(), vec![(21, Some(HeardAs::Speech))]);
    }

    /// STEP 9.9 (WP-R03 D-5): the jitter buffer's streams are capped at the session's decoder cap. With
    /// N = 3, a 4th announced sender leaves 3 streams; the sender heard least recently is evicted and
    /// reported as no longer talking.
    #[test]
    fn announced_senders_beyond_the_decoder_cap_evict_the_least_recently_heard_stream() {
        let (mut path, _server) = relay_rig();
        cap_decoders(&mut path, 3);
        let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let now = ClockInstant::now();
        for session in 1..=4 {
            path.add_known_session(session);
        }
        for (session, frame) in [(1, 0), (2, 0), (3, 0), (1, 1), (4, 0)] {
            let outcome = path.handle_incoming(
                &relayed_audio(
                    session,
                    frame * FRAME_NUMBER_STEP,
                    &opus_frame(&mut encoder),
                ),
                Transport::Tunnel,
                now,
            );
            assert!(
                matches!(outcome, IncomingOutcome::Audio { .. }),
                "session {session}: {outcome:?}"
            );
        }
        assert_eq!(path.jitter.speaker_count(), 3);
        assert_eq!(path.session.decoder_count(), 3);
        assert_eq!(
            path.jitter_mut().take_talking_changes(),
            vec![(1, Some(HeardAs::Speech)), (2, Some(HeardAs::Speech)), (3, Some(HeardAs::Speech)), (2, None), (4, Some(HeardAs::Speech))]
        );
    }

    /// The plaintext of an `Audio` packet as the server relays it.
    fn relayed_audio(sender_session: u32, frame_number: u64, opus: &[u8]) -> Vec<u8> {
        let audio = mumble_client::mumble_proto::udp::Audio {
            header: Some(mumble_client::mumble_proto::udp::audio::Header::Context(0)),
            sender_session,
            frame_number,
            opus_data: opus.to_vec(),
            ..Default::default()
        };
        mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(audio)).to_vec()
    }

    /// 20 ms of a sine, a different pitch per speaker.
    fn alloc_sine(step: f32) -> Vec<i16> {
        (0..crate::audio::FRAME_SAMPLES).map(|i| ((i as f32 * step).sin() * 8000.0) as i16).collect()
    }

    /// One tick of three continuous speakers, as plaintext packets in arrival order: every speaker
    /// sends one 20 ms frame per tick; every 10th tick two speakers' frames swap places and the
    /// previous tick's frame of speaker 12 arrives late after its successor; every 25th tick
    /// speaker 13's frame is lost; every 7th tick the server's UDP ping comes along.
    fn speaker_tick(tick: usize, encoders: &mut [(u32, Encoder, Vec<i16>)], held: &mut Option<Vec<u8>>) -> Vec<Vec<u8>> {
        let frame_number = tick as u64 * FRAME_NUMBER_STEP;
        let mut packets = Vec::new();
        for (session, encoder, pcm) in encoders.iter_mut() {
            let mut opus = vec![0u8; 960];
            let len = encoder.encode_i16(pcm, &mut opus).unwrap();
            opus.truncate(len);
            let plaintext = relayed_audio(*session, frame_number, &opus);
            if *session == 13 && tick % 25 == 24 {
                continue; // lost
            }
            if *session == 12 && tick % 10 == 4 {
                *held = Some(plaintext); // arrives after the next one
                continue;
            }
            packets.push(plaintext);
            if *session == 12 {
                if let Some(late) = held.take() {
                    packets.push(late);
                }
            }
        }
        if tick % 10 == 9 {
            packets.swap(0, 1);
        }
        if tick % 7 == 6 {
            packets.push(mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Ping(
                mumble_client::mumble_proto::udp::Ping { timestamp: tick as u64, ..Default::default() },
            ))
            .to_vec());
        }
        packets
    }

    /// Per-call allocation counts of one measured run: (calls, total allocations, worst call).
    #[derive(Debug, Default)]
    struct AllocTally {
        calls: u64,
        total: u64,
        worst: u64,
    }

    impl AllocTally {
        fn add(&mut self, n: u64) {
            self.calls += 1;
            self.total += n;
            self.worst = self.worst.max(n);
        }
    }

    #[test]
    fn a_listened_channel_plays_at_the_volume_the_server_sends() {
        let peak = |context: u32, volume_adjustment: f32, lower_listened: bool| {
            let (mut path, _server) = relay_rig();
            let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
            let mut levels = crate::audio::levels::VoiceLevels::default();
            levels.set_lower_listened(lower_listened);
            // Somebody else is heard meanwhile, but silent.
            let voices = [(11, context, volume_adjustment, alloc_sine(0.05)), (12, 0, 0.0, vec![0; crate::audio::FRAME_SAMPLES])];
            let now = Instant::now();
            for (session, context, volume_adjustment, pcm) in voices {
                path.add_known_session(session);
                for frame in 0..5 {
                    let mut opus_data = vec![0; 1000];
                    let len = encoder.encode_i16(&pcm, &mut opus_data).unwrap();
                    opus_data.truncate(len);
                    let packet = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(mumble_client::mumble_proto::udp::Audio {
                        header: Some(mumble_client::mumble_proto::udp::audio::Header::Context(context)),
                        sender_session: session,
                        frame_number: frame * FRAME_NUMBER_STEP,
                        opus_data,
                        volume_adjustment,
                        ..Default::default()
                    }));
                    path.handle_incoming(&packet, Transport::Tunnel, ClockInstant::from_std(now));
                }
            }
            // The last of these blocks: the first ones still change the gain.
            let mut block = vec![[0.0; 2]; crate::audio::FRAME_SAMPLES];
            for _ in 0..4 {
                block.fill([0.0; 2]);
                path.jitter_mut().render_into(&mut block, now, &levels, None);
            }
            block.as_flattened().iter().fold(0.0_f32, |loudest, sample| loudest.max(sample.abs()))
        };
        let full = peak(3, 0.0, false);
        assert!(full > 0.05, "{full}");
        assert!((peak(3, 0.5, false) / full - 0.5).abs() < 0.01);
        assert!((peak(0, 0.0, true) / full - 1.0).abs() < 0.01, "speech is not lowered");
        assert!((peak(3, 0.0, true) / full - 0.126).abs() < 0.05, "a listened channel is");
    }

    /// Music panned to the left is heard on the left, mono speech on both sides.
    #[test]
    fn received_voice_keeps_its_sides() {
        let energies = |channels: Channels| {
            let (mut path, _server) = relay_rig();
            path.add_known_session(11);
            let mut encoder = Encoder::new(channels, SAMPLE_RATE, Preset::Audio).unwrap();
            encoder.set_bitrate(Bitrate::Bits(96_000)).unwrap();
            let sine = alloc_sine(0.05);
            let pcm: Vec<i16> = match channels {
                Channels::Mono => sine,
                Channels::Stereo => sine.iter().flat_map(|&sample| [sample, 0]).collect(),
            };
            let now = Instant::now();
            let mut mixer = crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES);
            let mut block = Vec::new();
            for frame in 0..5 {
                let mut opus_data = vec![0; 1000];
                let len = encoder.encode_i16(&pcm, &mut opus_data).unwrap();
                opus_data.truncate(len);
                let packet = mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(mumble_client::mumble_proto::udp::Audio {
                    header: Some(mumble_client::mumble_proto::udp::audio::Header::Context(0)),
                    sender_session: 11,
                    frame_number: frame * FRAME_NUMBER_STEP,
                    opus_data,
                    ..Default::default()
                }));
                path.handle_incoming(&packet, Transport::Tunnel, ClockInstant::from_std(now));
                mixer.render(path.jitter_mut(), now, &mut block, 2, &crate::audio::levels::VoiceLevels::default(), 1.0, None);
            }
            [0, 1].map(|side| block.iter().skip(side).step_by(2).map(|sample| sample * sample).sum::<f32>())
        };
        let [left, right] = energies(Channels::Stereo);
        assert!(left > 1.0 && right < left / 100.0, "{left} {right}");
        let [left, right] = energies(Channels::Mono);
        assert!(left > 1.0 && (left - right).abs() < left / 100.0, "{left} {right}");
    }

    /// A second of something like a sung vowel: harmonics of a voice that goes up and down around 150 Hz.
    fn sung() -> Vec<i16> {
        let mut phase = 0.0;
        let sample = |i| {
            let vibrato = 1.0 + 0.12 * (std::f32::consts::TAU * 4.0 * i as f32 / SAMPLE_RATE as f32).sin();
            phase += std::f32::consts::TAU * 150.0 * vibrato / SAMPLE_RATE as f32;
            ((1..=12).map(|k| (phase * k as f32).sin() / k as f32).sum::<f32>() * 5000.0) as i16
        };
        (0..SAMPLE_RATE as usize).map(sample).collect()
    }

    /// How loud each block of 20 ms is of a voice whose packets are `lost` in part, and whose end marker never comes.
    fn loudness_with(fec: InbandFec, lost: &[u64]) -> Vec<f32> {
        let (mut path, _server) = relay_rig();
        path.add_known_session(11);
        let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Audio).unwrap();
        encoder.set_bitrate(Bitrate::Bits(40_000)).unwrap();
        encoder.set_expected_packet_loss(EXPECTED_LOSS_PERCENT).unwrap();
        encoder.set_inband_fec(fec).unwrap();
        let sung = sung();
        let mut frames = sung.as_chunks::<{ crate::audio::FRAME_SAMPLES }>().0.iter();
        let t0 = Instant::now();
        let mut mixer = crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES);
        let mut block = Vec::new();
        let render = |frame: u64| {
            let now = t0 + Duration::from_millis(crate::audio::FRAME_MS * frame);
            if let Some(pcm) = frames.next() {
                let mut opus_data = vec![0; 960];
                let len = encoder.encode_i16(pcm, &mut opus_data).unwrap();
                opus_data.truncate(len);
                let packet = relayed_audio(11, frame * FRAME_NUMBER_STEP, &opus_data);
                if !lost.contains(&frame) {
                    path.handle_incoming(&packet, Transport::Tunnel, ClockInstant::from_std(now));
                }
            }
            path.conceal_starved(crate::audio::FRAME_SAMPLES, now);
            mixer.render(path.jitter_mut(), now, &mut block, 2, &crate::audio::levels::VoiceLevels::default(), 1.0, None);
            block.iter().map(|sample| sample * sample).sum()
        };
        (0..60).map(render).collect()
    }

    /// Lost one at a time, packets come back from the copies. Without copies, and of two in a row, Opus makes something up.
    /// Nothing is silent before the voice is over, and nothing comes later than it would have.
    #[test]
    fn lost_packets_leave_no_holes_and_no_delay() {
        for fec in [InbandFec::Off, InbandFec::On] {
            let complete = loudness_with(fec, &[]);
            assert!(complete[1..=50].iter().all(|&l| l > 5.0), "{fec:?}: {complete:?}");
            assert_eq!(complete[59], 0.0, "{fec:?}: {complete:?}");

            let holes = loudness_with(fec, &[10, 20, 21, 30, 40]);
            assert!(holes[1..=50].iter().all(|&l| l > 0.01), "{fec:?}: {holes:?}");
            assert_eq!(holes[59], 0.0, "{fec:?}: {holes:?}");
        }
        let complete = loudness_with(InbandFec::On, &[]);
        let recovered = loudness_with(InbandFec::On, &[10, 30, 40]);
        let close = recovered[1..=50].iter().zip(&complete[1..]).all(|(l, whole)| *l > whole / 4.0 && *l < whole * 2.0 + 1.0);
        assert!(close, "{recovered:?} {complete:?}");
    }

    /// The protection follows the preset, also during a connection.
    #[test]
    fn packets_are_protected_where_opus_can() {
        assert_eq!(loss_protection(Preset::Audio), (InbandFec::On, EXPECTED_LOSS_PERCENT));
        assert_eq!(loss_protection(Preset::Voip), (InbandFec::On, EXPECTED_LOSS_PERCENT));
        assert_eq!(loss_protection(Preset::LowDelay), (InbandFec::Off, 0));
    }

    /// Network to jitter buffer to mixer, the way `drive_connection` runs it: every received packet
    /// goes through `handle_incoming` (UDP decrypts, the tunnel does not), and every 20 ms pump tick
    /// renders one block from the jitter buffer and collects the talking changes. Three continuous
    /// speakers, reordering, loss, pings. After the warm-up, nothing may allocate.
    #[test]
    fn the_receive_path_allocates_nothing_per_packet_or_tick() {
        for transport in [Transport::Udp, Transport::Tunnel] {
            let (mut path, mut server) = relay_rig();
            // STEP 9.9: a fixed set of announced senders, exactly at the decoder and stream cap.
            cap_decoders(&mut path, 3);
            for session in [11, 12, 13] {
                path.add_known_session(session);
            }
            let mut encoders: Vec<(u32, Encoder, Vec<i16>)> =
                [(11u32, 0.05f32), (12, 0.07), (13, 0.11)]
                    .into_iter()
                    .map(|(session, step)| {
                        (
                            session,
                            Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap(),
                            alloc_sine(step),
                        )
                    })
                    .collect();
            let mut held = None;
            let mut mixer = crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES);
            let mut block = Vec::new();
            let levels = crate::audio::levels::VoiceLevels::default();
            let (mut incoming, mut render, mut changes) = (AllocTally::default(), AllocTally::default(), AllocTally::default());
            let (mut audio, mut pings) = (0, 0);
            let t0 = Instant::now();
            for tick in 0..ALLOC_WARM_UP_TICKS + ALLOC_MEASURED_TICKS {
                let now = t0 + Duration::from_millis(crate::audio::FRAME_MS * tick as u64);
                let measured = tick >= ALLOC_WARM_UP_TICKS;
                for plaintext in speaker_tick(tick, &mut encoders, &mut held) {
                    let packet = match transport {
                        Transport::Udp => server.encrypt(&plaintext).unwrap(),
                        Transport::Tunnel => plaintext,
                    };
                    let (n, outcome) = crate::alloc_count::count(|| path.handle_incoming(&packet, transport, ClockInstant::from_std(now)));
                    match outcome {
                        IncomingOutcome::Audio { samples, .. } => {
                            assert_eq!(samples, crate::audio::FRAME_SAMPLES);
                            audio += 1;
                        }
                        IncomingOutcome::Ping { .. } => pings += 1,
                        _ => panic!("unexpected outcome on {transport:?} at tick {tick}"),
                    }
                    if measured {
                        incoming.add(n);
                    }
                }
                let (n, contributors) =
                    crate::alloc_count::count(|| {
                        path.conceal_starved(crate::audio::FRAME_SAMPLES, now);
                        mixer.render(path.jitter_mut(), now, &mut block, 2, &levels, 1.0, None)
                    });
                if measured {
                    render.add(n);
                    assert_eq!(contributors, 3, "tick {tick}: all three speakers must be playing");
                }
                let (n, talking) = crate::alloc_count::count(|| path.jitter_mut().take_talking_changes().len());
                if measured {
                    changes.add(n);
                    assert_eq!(talking, 0, "tick {tick}: continuous speech has no talk-spurt edges");
                }
            }
            assert!(audio > 1_500 && pings > 70, "audio {audio}, pings {pings}");
            assert_eq!(
                (incoming.total, render.total, changes.total),
                (0, 0, 0),
                "{transport:?}: handle_incoming {incoming:?}, render {render:?}, take_talking_changes {changes:?}"
            );
        }
    }

    /// Talk-spurt edges are where the receive path may still allocate (STEP 9.6 residual): a speaker's
    /// first packet creates their jitter stream and a talking change, the end of the spurt removes it.
    /// Measured per spurt after a first spurt has warmed the buffers up; the frames inside a spurt
    /// allocate nothing.
    #[test]
    fn a_talk_spurt_allocates_only_at_its_edges() {
        let (mut path, mut server) = relay_rig();
        path.add_known_session(11);
        let mut encoder = Encoder::new(Channels::Mono, SAMPLE_RATE, Preset::Voip).unwrap();
        let pcm = alloc_sine(0.05);
        let mut mixer = crate::audio::mixer::Mixer::new(crate::audio::FRAME_SAMPLES);
        let mut block = Vec::new();
        let levels = crate::audio::levels::VoiceLevels::default();
        let t0 = Instant::now();
        let mut tick = 0u64;
        let mut per_spurt = Vec::new();
        let mut inside = AllocTally::default();
        for spurt in 0..6u64 {
            let mut edges = 0;
            let mut talking = Vec::new();
            for frame in 0..50u64 {
                let mut opus = vec![0u8; 960];
                let len = encoder.encode_i16(&pcm, &mut opus).unwrap();
                opus.truncate(len);
                let is_last = frame == 49;
                let audio = mumble_client::mumble_proto::udp::Audio {
                    header: Some(mumble_client::mumble_proto::udp::audio::Header::Context(0)),
                    sender_session: 11,
                    frame_number: (spurt * 50 + frame) * FRAME_NUMBER_STEP,
                    opus_data: opus,
                    is_terminator: is_last,
                    ..Default::default()
                };
                let packet = server.encrypt(&mumble_client::udp::encode(&mumble_client::udp::UdpMessage::Audio(audio))).unwrap();
                let now = t0 + Duration::from_millis(crate::audio::FRAME_MS * tick);
                tick += 1;
                let (n, changes) = crate::alloc_count::count(|| {
                    path.handle_incoming(&packet, Transport::Udp, ClockInstant::from_std(now));
                    mixer.render(path.jitter_mut(), now, &mut block, 2, &levels, 1.0, None);
                    path.jitter_mut().take_talking_changes()
                });
                talking.extend(changes);
                // Frame 0 creates the stream, frame 1 reaches the 40 ms target and starts playback.
                if frame <= 1 || frame >= 48 {
                    edges += n;
                } else if spurt > 0 {
                    inside.add(n);
                }
            }
            // Drain what the jitter target still holds, until the speaker is removed.
            for _ in 0..10 {
                let now = t0 + Duration::from_millis(crate::audio::FRAME_MS * tick);
                tick += 1;
                let (n, changes) = crate::alloc_count::count(|| {
                    mixer.render(path.jitter_mut(), now, &mut block, 2, &levels, 1.0, None);
                    path.jitter_mut().take_talking_changes()
                });
                edges += n;
                talking.extend(changes);
            }
            assert_eq!(talking, vec![(11, Some(HeardAs::Speech)), (11, None)], "spurt {spurt}");
            per_spurt.push(edges);
        }
        // Measured on 2026-12-06: 10 for the first spurt (the PCM buffers and the maps warm up), then
        // 5 per spurt: the talking change and the stream's queue node at the
        // start, its residual buffer when playback starts, the finished list and the talking change at
        // the end (STEP 9.6 §4).
        assert!(per_spurt[1..].iter().all(|&n| n <= 5), "{per_spurt:?}");
        assert_eq!(inside.total, 0, "{inside:?}");
    }

    /// The send path of `drive_connection`'s pump and keep-alive tick: UDP datagram, tunnel payload, UDP
    /// ping and tunnelled ping are encoded into the path's scratch buffer, so a steady stream allocates
    /// nothing.
    #[test]
    fn the_send_path_allocates_nothing_per_packet() {
        let (mut path, _server) = relay_rig();
        let pcm = alloc_sine(0.05);
        let (mut udp, mut tunnel, mut ping) = (AllocTally::default(), AllocTally::default(), AllocTally::default());
        let mut tunnel_ping = AllocTally::default();
        for i in 0..ALLOC_WARM_UP_TICKS + ALLOC_MEASURED_TICKS {
            let is_terminator = i % 50 == 49;
            let (n_udp, len) = crate::alloc_count::count(|| path.encode_frame(&pcm, is_terminator).unwrap().len());
            assert!(len > 0);
            let (n_tunnel, len) = crate::alloc_count::count(|| path.encode_tunnel_frame(&pcm, is_terminator).unwrap().len());
            assert!(len > 0);
            let (n_ping, len) = crate::alloc_count::count(|| path.encode_udp_ping(i as u64).unwrap().len());
            assert!(len > 0);
            let (n_tunnel_ping, len) = crate::alloc_count::count(|| path.encode_tunnel_ping(i as u64).unwrap().len());
            assert!(len > 0);
            if i >= ALLOC_WARM_UP_TICKS {
                udp.add(n_udp);
                tunnel.add(n_tunnel);
                ping.add(n_ping);
                tunnel_ping.add(n_tunnel_ping);
            }
        }
        assert_eq!(
            (udp.total, tunnel.total, ping.total, tunnel_ping.total),
            (0, 0, 0, 0),
            "encode_frame {udp:?}, encode_tunnel_frame {tunnel:?}, encode_udp_ping {ping:?}, encode_tunnel_ping {tunnel_ping:?}"
        );
    }

    /// A `VoicePath` with no real `CryptSetup`/socket, for tests that only exercise `drain_capture`
    /// (pure PCM bookkeeping, never touches `session`/`resync`/`transport`/`jitter`).
    fn test_voice_path() -> VoicePath {
        // `Balanced`'s own values (20ms packets, one `FRAME_SAMPLES` chunk per packet) — matches this
        // app's pre-STEP-7.3 fixed behavior exactly, so every pre-existing test above (written before
        // packetization was configurable) keeps its original meaning unchanged.
        test_voice_path_with_packetization(crate::audio::FRAME_SAMPLES, FRAME_NUMBER_STEP, 1)
    }

    /// STEP 7.3: like [`test_voice_path`], but with an arbitrary packet size — for the packetization
    /// tests below (Low/Ultra/Custom-shaped connections), which need something other than the
    /// `Balanced` default `test_voice_path` hardcodes. STEP 7.5: also takes an explicit capture channel
    /// count (`1` for every pre-STEP-7.5 test, `2` for the stereo-specific ones below).
    fn test_voice_path_with_packetization(packet_samples: usize, frame_number_step: u64, channels: usize) -> VoicePath {
        VoicePath {
            session: VoiceSession::new(
                &SecretCryptSetup::from(CryptSetup {
                    key: Some(vec![0u8; 16]),
                    client_nonce: Some(vec![0u8; 16]),
                    server_nonce: Some(vec![0u8; 16]),
                }),
                None,
                Encoder::new(opus_channels(channels), SAMPLE_RATE, Preset::Voip).unwrap(),
            )
            .unwrap(),
            resync: ResyncRule::new(ClockInstant::now()),
            transport: TransportPolicy::new(TransportMode::Auto, false, ClockInstant::now()),
            frame_number: 0,
            frame_number_step,
            jitter: JitterBuffer::new(JitterConfig::default()),
            decode_scratch: Vec::with_capacity(DECODED_PCM_CAPACITY),
            known_sessions: HashSet::new(),
            capture_drain: CaptureDrain::new(channels),
            packet_acc: Vec::new(),
            packet_samples,
            channels,
            dsp: MultiChannelDsp::new(channels, SAMPLE_RATE, false, NoiseOptions::default(), true, 50.0),
            was_talking: false,
            spoke: false,
            last_capture_at: None,
            transmit_mode: TransmitMode::Ptt,
            voice_activation: None,
            level_stats: Arc::new(LevelStats::default()),
            packet_scratch: BytesMut::with_capacity(MAX_UDP_PACKET_SIZE),
            capture_scratch: Vec::new(),
            self_mute: false,
            silenced_by_server: false,
                push_to_mute: false,
                unheard: Unheard::Silent,
                destination: Destination::default(),
                next_destination: Destination::default(),
                packet_target: 0,
        }
    }

    /// The target number an outgoing packet carries.
    fn target_of(path: &mut VoicePath) -> u32 {
        use mumble_client::mumble_proto::udp::audio::Header;
        let packet = path.encode_tunnel_frame(&[0; crate::audio::FRAME_SAMPLES], false).unwrap().to_vec();
        match mumble_client::udp::decode(&packet).unwrap() {
            mumble_client::udp::UdpMessage::Audio(audio) => match audio.header {
                Some(Header::Target(target)) => target,
                other => panic!("expected a target, got {other:?}"),
            },
            other => panic!("expected audio, got {other:?}"),
        }
    }

    const WHISPER: Destination = Destination::Audience { number: 4, heard_as: HeardAs::Whisper };

    #[test]
    fn a_whisper_ends_at_its_own_audience_in_every_transmit_mode() {
        for mode in [TransmitMode::Ptt, TransmitMode::Continuous, TransmitMode::Voice] {
            let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(48_000);
            let mut record = |samples: usize| {
                for _ in 0..samples {
                    producer.push(0).unwrap();
                }
            };
            let mut path = test_voice_path();
            path.update_options(VoiceOptions { transmit_mode: mode, aec_enabled: false, ..Default::default() });
            path.set_destination(WHISPER);
            let now = Instant::now();
            drain(&mut path, &mut consumer, false, now);

            record(crate::audio::FRAME_SAMPLES);
            let frames = drain(&mut path, &mut consumer, false, now);
            assert_eq!(frames.iter().map(|(_, end)| *end).collect::<Vec<_>>(), [false], "{mode:?}: silence is sent too, the key decides");
            assert_eq!((target_of(&mut path), path.talking_as()), (4, Some(HeardAs::Whisper)), "{mode:?}");

            // Let go of with a frame and a half recorded and not sent yet.
            record(crate::audio::FRAME_SAMPLES * 3 / 2);
            path.set_destination(Destination::Channel);
            let frames = drain(&mut path, &mut consumer, false, now);
            assert_eq!(frames.iter().map(|(_, end)| *end).collect::<Vec<_>>(), [false, true], "{mode:?}");
            assert_eq!(target_of(&mut path), 4, "{mode:?}");

            record(crate::audio::FRAME_SAMPLES);
            let frames = drain(&mut path, &mut consumer, false, now);
            assert_eq!(frames.len(), usize::from(mode == TransmitMode::Continuous), "{mode:?}");
            assert_eq!(target_of(&mut path), 0, "{mode:?}");
        }
    }

    #[test]
    fn a_key_that_reaches_nobody_is_silent_and_mute_wins_over_a_whisper() {
        let (mut producer, mut consumer) = rtrb::RingBuffer::<i16>::new(48_000);
        let mut path = test_voice_path();
        path.update_options(VoiceOptions { transmit_mode: TransmitMode::Continuous, aec_enabled: false, ..Default::default() });
        path.start_with_nobody();
        let mut frames_with = |path: &mut VoicePath| {
            for _ in 0..crate::audio::FRAME_SAMPLES {
                producer.push(0).unwrap();
            }
            drain(path, &mut consumer, true, Instant::now()).len()
        };
        assert_eq!(frames_with(&mut path), 0, "from the first frame");
        path.set_destination(WHISPER);
        assert_eq!(frames_with(&mut path), 0);
        path.set_self_mute(true);
        assert_eq!(frames_with(&mut path), 0);
        path.set_self_mute(false);
        assert_eq!(frames_with(&mut path), 1);
    }

    /// Test adapter: one [`VoicePath::drain_capture`] call, returned as owned `(pcm, is_terminator)`
    /// pairs (the shape every test below was written against).
    fn drain(path: &mut VoicePath, ring: &mut rtrb::Consumer<i16>, ptt_down: bool, now: Instant) -> Vec<(Vec<i16>, bool)> {
        let mut frames = OutgoingFrames::default();
        path.drain_capture(ring, ptt_down, now, &mut frames);
        frames.iter().map(|(pcm, is_terminator)| (pcm.to_vec(), is_terminator)).collect()
    }
}
