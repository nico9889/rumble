//! `cpal` capture/playback and voice DSP (STEP 6b). Deliberately knows nothing about `mumble-client`
//! (Opus, OCB2, the wire format) — it only ever exchanges `i16`/`f32` PCM and plain scalars
//! (`sender_session`, `frame_number`, `is_terminator`). That seam is what makes the jitter buffer and
//! mixer testable with no audio device and no `VoiceSession`; `net::voice` is the only module that
//! knows both worlds.

use std::time::Duration;

pub mod capture;
pub mod convert;
pub mod device;
pub mod dsp;
pub mod jitter;
pub mod loopback;
pub mod meter;
pub mod mixer;
pub mod playback;
pub mod vad;

/// Mumble's fixed voice sample rate (`mumble_client::codec::SAMPLE_RATE`) — re-exported here so every
/// other `audio::` module can depend on this crate's own constant instead of reaching into
/// `mumble-client` directly, keeping the "no `mumble-client` types in `audio::`" seam honest.
pub const SAMPLE_RATE: u32 = mumble_client::codec::SAMPLE_RATE;

/// The fixed grain `audio::capture::CaptureDrain` pops the capture ring in and `audio::dsp::DspStage`
/// processes at (its `suppress_noise`/`apply_gain` `debug_assert!` exactly this length) — 20 ms,
/// Mumble's traditional "audio per packet" duration and still the default outgoing packet size
/// (`net::voice::QualityPreset::Balanced`). **STEP 7.3**: no longer the *only* outgoing packet size —
/// `net::voice::VoicePath` accumulates/splits whole multiples of this grain into a connection's actual
/// packet duration (10/20/40/60 ms, `VoiceOptions::effective_bitrate_and_frame_ms`) without changing
/// this constant or the capture/DSP grain itself (§5.1; upstream's own `AudioInput.cpp:1198` asserts
/// exactly one frame per packet in Opus mode — this app instead varies the *frame's* size, same as
/// upstream's own `iFramesPerPacket`-driven `opusBuffer` accumulation, `AudioInput.cpp:1106-1124`).
pub const FRAME_MS: u64 = 20;
pub const SAMPLES_PER_10MS: usize = (SAMPLE_RATE as usize) / 100;
pub const FRAME_SAMPLES: usize = SAMPLES_PER_10MS * (FRAME_MS as usize / 10);
/// `Audio.frame_number` counts 10 ms frames, not packets (`MumbleUDP.proto:31`; upstream increments
/// `iFrameCounter` once per 10 ms, `AudioInput.cpp:862,1184`) — a 20 ms packet advances it by 2, not 1.
/// **STEP 7.3**: a live connection no longer uses this directly — `net::voice::VoicePath` keeps its own
/// `frame_number_step` derived from its actual packet duration instead (a 60 ms packet steps by 6, a
/// 10 ms one by 1), since that duration is no longer always [`FRAME_MS`]. `#[cfg(test)]`: kept only as
/// the `Balanced`-preset literal net::voice's own tests build against (its non-test callers were this
/// STEP's whole reason to introduce the per-connection field above), not read by any production code
/// path anymore.
#[cfg(test)]
pub const FRAME_NUMBER_STEP: u64 = FRAME_MS / 10;

/// A talk spurt's terminator can be lost; a speaker with an empty queue idle this long is finished
/// anyway (mirrors a lost `is_terminator` frame).
pub const SPURT_TIMEOUT: Duration = Duration::from_millis(400);

/// Initial per-speaker jitter delay before contributing audio (in samples) — see `jitter` module doc.
pub const JITTER_TARGET_SAMPLES: usize = SAMPLES_PER_10MS * 4; // 40 ms
/// Adaptive ceiling an underrun can grow a speaker's target delay to.
pub const JITTER_MAX_TARGET_SAMPLES: usize = SAMPLES_PER_10MS * 20; // 200 ms
/// Past this much queued audio for one speaker, drop the oldest frames rather than grow further.
pub const JITTER_DROP_SAMPLES: usize = SAMPLES_PER_10MS * 40; // 400 ms

/// Owns the live input/output `cpal::Stream`s — dropping either stops that side outright. Kept alive
/// for the app's lifetime on the gpui main thread (never touched from the network thread, which only
/// ever sees the realtime-safe [`VoiceEndpoints`] half).
pub struct VoiceIo {
    _output: cpal::Stream,
    _input: cpal::Stream,
}

/// The realtime-safe ring endpoints handed to the network thread. Contains no `cpal` type at all —
/// only `rtrb`'s plain ring-buffer handles — so `cargo test` can build one from bare
/// `rtrb::RingBuffer::new` calls and exercise the entire net-side voice path with no audio device
/// present (see `net::voice`'s own tests).
pub struct VoiceEndpoints {
    pub playback: rtrb::Producer<f32>,
    pub playback_channels: usize,
    pub capture: rtrb::Consumer<i16>,
    /// STEP 7.5: how many raw `i16` items the `capture` ring carries per audio sample -- `1` (mono) or
    /// `2` (stereo, real or duplicated-from-mono, see `capture::ring_samples_for_frame`'s doc). Mirrors
    /// `playback_channels`'s role for the output side: read once at connection start
    /// (`net::voice::VoicePath::start`) and by `audio::loopback::LoopbackController::new`, never
    /// hot-applied mid-connection (changing it requires reopening the capture stream itself, same
    /// "device/stream-level, not `VoiceOptions`" category as a device or backend change).
    pub capture_channels: usize,
}

/// STEP 7.1: owns the live `cpal::Stream`s *and* a handle to the ring endpoints shared with the network
/// thread, so a device change from the settings UI can reopen just the affected stream and splice its
/// new ring end into the existing `Arc<Mutex<VoiceEndpoints>>` — the network thread reads through that
/// same `Arc` on every pump tick (`net::bridge::drive_connection`) and never notices the swap. Lives on
/// the gpui main thread for the app's lifetime, same as the `VoiceIo` it replaces in `main.rs`.
///
/// Device names are stored (`Settings::input_device`/`output_device`, `None` = system default) purely
/// so a caller can ask "what's selected right now" for the settings UI to show — `AudioController`
/// itself never reads `Settings`. STEP 7.4 adds `host_name` (`Settings::audio_backend`) the same way:
/// stored as a name, re-resolved into a `cpal::Host` at each call via `device::resolve_host` rather than
/// cached as a live `cpal::Host` handle — see `set_backend`'s doc.
pub struct AudioController {
    io: VoiceIo,
    endpoints: std::sync::Arc<std::sync::Mutex<VoiceEndpoints>>,
    /// Live mic/VAD level readout (see `audio::meter`'s module doc for why this is a plain atomic
    /// struct behind an `Arc`, not another `Arc<Mutex<_>>`) — created once here and handed to
    /// `net::bridge::NetworkBridge::spawn` alongside `endpoints`, and cloned out again by whichever UI
    /// wants to poll it (`ui::vu_meter`, wired into `ui::settings`/`ui::audio_wizard`). Unlike
    /// `endpoints`, device hot-swaps (`set_input_device`/`set_output_device`/`set_backend`) never touch
    /// this — it isn't tied to a particular stream's identity, only to "whatever is currently being
    /// captured/analyzed", so it survives a device swap unchanged.
    level_stats: std::sync::Arc<meter::LevelStats>,
    host_name: Option<String>,
    input_device_name: Option<String>,
    output_device_name: Option<String>,
    /// STEP 7.5: the currently selected capture channel mode (`state::settings::Settings::
    /// capture_channels`) — kept here (like `host_name`) so `set_input_device`/`set_backend` can reopen
    /// the input stream consistently with it without the caller having to pass it again on every call;
    /// only `set_capture_channels` itself changes it.
    capture_channels: capture::CaptureChannels,
    /// STEP 7.5: whether the *currently open* input stream had to duplicate a mono device into both
    /// `Stereo` channels (`capture::CaptureStreamInfo::duplicated_from_mono`) — the fact `ui::settings`
    /// polls to show the "not real stereo separation" warning. A plain `bool`, not an atomic behind an
    /// `Arc` like `audio::meter::LevelStats`: unlike a live mic/VAD level (published from the network
    /// thread's pump tick, read from the gpui thread), this fact is fully determined once, synchronously,
    /// at stream-open time, by the same (gpui main) thread that already owns this whole struct — every
    /// write site (`open`/`set_input_device`/`set_backend`/`set_capture_channels`) and every read site
    /// (`ui::settings`) run on that one thread, so there is no cross-thread hazard here to guard against.
    capture_duplicated_from_mono: bool,
}

/// The "named device, or this host's system default" resolution `AudioController::{open, set_input_device,
/// set_capture_channels, set_backend}` all need on the input side — pulled out (`/simplify` hotfix) since
/// it was the identical four-line match repeated at every one of those call sites.
fn resolve_input(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device, device::AudioError> {
    match name {
        Some(name) => device::input_device_by_name(host, name),
        None => device::default_input_device(host),
    }
}

/// Same as [`resolve_input`], for the output side.
fn resolve_output(host: &cpal::Host, name: Option<&str>) -> Result<cpal::Device, device::AudioError> {
    match name {
        Some(name) => device::output_device_by_name(host, name),
        None => device::default_output_device(host),
    }
}

impl AudioController {
    /// Opens both devices (named, or the system default when `None`) on `host_name`'s backend (`None` =
    /// the default/only host — see `device::resolve_host`) and starts them immediately — same
    /// all-or-nothing degrade `main.rs` has used since STEP 6b for its entry point. STEP 7.5:
    /// `capture_channels` selects Mono/Stereo capture — see `capture::CaptureChannels`'s own doc.
    pub fn open(
        host_name: Option<String>,
        input_device_name: Option<String>,
        output_device_name: Option<String>,
        capture_channels: capture::CaptureChannels,
    ) -> Result<Self, device::AudioError> {
        let host = device::resolve_host(host_name.as_deref())?;
        let input_device = resolve_input(&host, input_device_name.as_deref())?;
        let output_device = resolve_output(&host, output_device_name.as_deref())?;
        let (output_stream, playback, playback_channels) = playback::build_output_stream_on(output_device)?;
        let (input_stream, capture, capture_info) = capture::build_input_stream_on(input_device, capture_channels)?;
        Ok(Self {
            io: VoiceIo { _output: output_stream, _input: input_stream },
            endpoints: std::sync::Arc::new(std::sync::Mutex::new(VoiceEndpoints {
                playback,
                playback_channels,
                capture,
                capture_channels: capture_info.channels,
            })),
            level_stats: std::sync::Arc::new(meter::LevelStats::default()),
            host_name,
            input_device_name,
            output_device_name,
            capture_channels,
            capture_duplicated_from_mono: capture_info.duplicated_from_mono,
        })
    }

    /// STEP 7.5: whether the current input device only has one channel while `Stereo` capture is
    /// selected — `Stereo` still captures (both channels carry the duplicated mono signal, see
    /// `capture::ring_samples_for_frame`'s doc), but this is the live fact `ui::settings` reads to warn
    /// that it isn't real stereo separation.
    pub fn capture_duplicated_from_mono(&self) -> bool {
        self.capture_duplicated_from_mono
    }

    /// The shared ring endpoints — clone this `Arc` into `NetworkBridge::spawn`. The *only* `Arc` in
    /// this module: it crosses a real thread boundary (the `cpal` callback thread and the dedicated
    /// network thread both touch these rings) with a lifetime neither side fully controls, which is
    /// exactly the case `Arc` exists for in Rust — see PLAN.md's STEP 7.1 note on why this one is kept
    /// while `VoiceOptions` (STEP 7.1's other hot-swap surface) deliberately isn't shared this way.
    pub fn endpoints(&self) -> std::sync::Arc<std::sync::Mutex<VoiceEndpoints>> {
        self.endpoints.clone()
    }

    /// The live level-metering handle — clone this into `NetworkBridge::spawn` (the network thread
    /// publishes to it) and into `ui::vu_meter` (the gpui thread polls it). See `audio::meter`'s module
    /// doc and this struct's own `level_stats` field doc.
    pub fn level_stats(&self) -> std::sync::Arc<meter::LevelStats> {
        self.level_stats.clone()
    }

    /// Not read anywhere yet — `ui::settings`'s audio-device page currently shows what's *persisted*
    /// (`Settings::input_device`) rather than round-tripping through this controller, which happens to
    /// stay in sync since `set_input_device` never partially fails. Kept as the natural steady-state
    /// accessor for whenever something needs "what's actually open right now" specifically (e.g. a
    /// future diagnostics view) — same precedent as `NetworkBridge::disconnect`/`UdpPolicy::confirmed`.
    #[allow(dead_code)]
    pub fn input_device_name(&self) -> Option<&str> {
        self.input_device_name.as_deref()
    }

    #[allow(dead_code)]
    pub fn output_device_name(&self) -> Option<&str> {
        self.output_device_name.as_deref()
    }

    /// Reopens only the input stream on `device_name` (`None` = system default) *on the currently
    /// selected backend* (`self.host_name`, re-resolved via `device::resolve_host` rather than cached —
    /// see `set_backend`'s doc) and splices its ring consumer into the shared `VoiceEndpoints`. The old
    /// stream is only dropped once the new one is already playing (replaced in place at the end of this
    /// call), so there's no window where capture stops entirely.
    pub fn set_input_device(&mut self, device_name: Option<String>) -> Result<(), device::AudioError> {
        let host = device::resolve_host(self.host_name.as_deref())?;
        let device = resolve_input(&host, device_name.as_deref())?;
        let (stream, capture, capture_info) = capture::build_input_stream_on(device, self.capture_channels)?;
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.capture = capture;
            guard.capture_channels = capture_info.channels;
        }
        self.io._input = stream;
        self.input_device_name = device_name;
        self.capture_duplicated_from_mono = capture_info.duplicated_from_mono;
        Ok(())
    }

    /// STEP 7.5: reopens the input stream on the *same* device/backend with a new capture channel mode
    /// (Mono/Stereo) — like `set_input_device`, only the affected stream is rebuilt, and the old one
    /// keeps running until the new one is already active, so capture never has a gap.
    pub fn set_capture_channels(&mut self, capture_channels: capture::CaptureChannels) -> Result<(), device::AudioError> {
        let host = device::resolve_host(self.host_name.as_deref())?;
        let device = resolve_input(&host, self.input_device_name.as_deref())?;
        let (stream, capture, capture_info) = capture::build_input_stream_on(device, capture_channels)?;
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.capture = capture;
            guard.capture_channels = capture_info.channels;
        }
        self.io._input = stream;
        self.capture_channels = capture_channels;
        self.capture_duplicated_from_mono = capture_info.duplicated_from_mono;
        Ok(())
    }

    /// Reopens only the output stream on `device_name` (`None` = system default) *on the currently
    /// selected backend*, same host-resolution as `set_input_device` above, and splices its ring
    /// producer (and channel count) into the shared `VoiceEndpoints`. **Known limitation, accepted and
    /// documented in PLAN.md's STEP 7.1**: if the new device's channel count differs from the previous
    /// one, an already-active connection's `Mixer` (sized once at connection start, see
    /// `net::bridge::drive_connection`) keeps mixing for the old count until the next reconnect —
    /// degraded audio, not a crash, same category as STEP 6b's "no resampler" limitation.
    pub fn set_output_device(&mut self, device_name: Option<String>) -> Result<(), device::AudioError> {
        let host = device::resolve_host(self.host_name.as_deref())?;
        let device = resolve_output(&host, device_name.as_deref())?;
        let (stream, playback, playback_channels) = playback::build_output_stream_on(device)?;
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.playback = playback;
            guard.playback_channels = playback_channels;
        }
        self.io._output = stream;
        self.output_device_name = device_name;
        Ok(())
    }

    /// STEP 7.4: switches the audio backend ("host" in `cpal` terms — see `device::resolve_host`) and
    /// reopens *both* streams against it, keeping the currently-selected input/output device names
    /// (falling back to that new host's own system default for whichever side has none). Deliberately
    /// does not cache the resolved `cpal::Host`: `host_name` (the persisted name) is the only thing kept
    /// across calls, re-resolved fresh here and in `set_input_device`/`set_output_device`, same "no live
    /// handle cached across settings changes" choice PLAN.md's STEP 7.1 entry already made for devices.
    ///
    /// Both replacement devices are resolved *before* either stream is rebuilt, so a name that doesn't
    /// exist on the new backend (expected to be rare — every platform this app ships for today has only
    /// one backend, see `device::available_host_names`'s doc) fails this call cleanly, leaving the
    /// previous backend's streams running untouched rather than reopening one side and leaving the
    /// other on the old host.
    pub fn set_backend(&mut self, host_name: Option<String>) -> Result<(), device::AudioError> {
        let host = device::resolve_host(host_name.as_deref())?;
        let input_device = resolve_input(&host, self.input_device_name.as_deref())?;
        let output_device = resolve_output(&host, self.output_device_name.as_deref())?;

        let (output_stream, playback, playback_channels) = playback::build_output_stream_on(output_device)?;
        let (input_stream, capture, capture_info) = capture::build_input_stream_on(input_device, self.capture_channels)?;
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.playback = playback;
            guard.playback_channels = playback_channels;
            guard.capture = capture;
            guard.capture_channels = capture_info.channels;
        }
        self.io = VoiceIo { _output: output_stream, _input: input_stream };
        self.host_name = host_name;
        self.capture_duplicated_from_mono = capture_info.duplicated_from_mono;
        Ok(())
    }
}
