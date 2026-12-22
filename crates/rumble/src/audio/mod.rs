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
pub mod levels;
pub mod loopback;
pub mod meter;
pub mod mixer;
pub mod playback;
pub mod recovery;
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
    /// Whether the echo test (`loopback`) uses both rings. A connection then leaves them alone: no microphone to the
    /// server, no other user in the speakers. `net::bridge::command_loop` sets it.
    pub echo_test: bool,
}

impl VoiceEndpoints {
    /// How many milliseconds of audio wait in the two rings, on their way to the speakers and from the microphone.
    pub fn buffered_ms(&self) -> f64 {
        let ms = |samples: usize, channels: usize| samples as f64 * 1000.0 / (SAMPLE_RATE as usize * channels.max(1)) as f64;
        // The slots of a producer are the free ones, those of a consumer the filled ones.
        let to_play = self.playback.buffer().capacity() - self.playback.slots();
        ms(to_play, self.playback_channels) + ms(self.capture.slots(), self.capture_channels)
    }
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
    /// Upstream Mumble PR #7134 port: per-direction device-loss tracking, see `audio::recovery` and
    /// [`AudioController::poll_recovery`].
    input_recovery: DirectionRecovery,
    output_recovery: DirectionRecovery,
}

/// One direction's (input or output) device-loss state for [`AudioController::poll_recovery`].
struct DirectionRecovery {
    watch: recovery::StreamWatch,
    /// The configured device was missing at the last reopen and the system default stands in for it.
    on_fallback: bool,
    /// A `RecoveryEvent::Lost` was already reported for the current outage (retries stay quiet).
    lost_reported: bool,
    /// When a `RecoveryEvent::Reopened` was last reported — a device that keeps dying right after
    /// each reopen is retried as usual but not announced in the chat log every two seconds.
    last_reopen_report: Option<std::time::Instant>,
    /// When the configured device was last looked for while `on_fallback` — throttled to
    /// [`FALLBACK_PROBE_INTERVAL`], since device enumeration runs on the gpui main thread and can take
    /// tens of milliseconds on some backends.
    last_probe: Option<std::time::Instant>,
}

impl DirectionRecovery {
    fn new(health: std::sync::Arc<recovery::StreamHealth>) -> Self {
        Self {
            watch: recovery::StreamWatch::new(health, std::time::Instant::now()),
            on_fallback: false,
            lost_reported: false,
            last_reopen_report: None,
            last_probe: None,
        }
    }

    /// A fresh stream was installed (by a settings change or by recovery) — watch the new one.
    fn installed(&mut self, health: std::sync::Arc<recovery::StreamHealth>, now: std::time::Instant, on_fallback: bool) {
        self.watch = recovery::StreamWatch::new(health, now);
        self.on_fallback = on_fallback;
        self.lost_reported = false;
        self.last_probe = Some(now);
    }
}

/// How often a configured device that went missing is looked for while the default stands in for it.
const FALLBACK_PROBE_INTERVAL: Duration = Duration::from_secs(10);

/// Whether it's time to look for the configured device again, and if so, records that it's being done.
fn probe_due(state: &mut DirectionRecovery, now: std::time::Instant) -> bool {
    if !state.on_fallback || state.last_probe.is_some_and(|last| now.saturating_duration_since(last) < FALLBACK_PROBE_INTERVAL) {
        return false;
    }
    state.last_probe = Some(now);
    true
}

/// How soon after one `Reopened` report another one for the same direction is logged only, not
/// reported — see `DirectionRecovery::last_reopen_report`.
const REOPEN_REPORT_QUIET: Duration = Duration::from_secs(30);

type InputStream = (cpal::Stream, rtrb::Consumer<i16>, capture::CaptureStreamInfo, std::sync::Arc<recovery::StreamHealth>);
type OutputStream = (cpal::Stream, rtrb::Producer<f32>, usize, std::sync::Arc<recovery::StreamHealth>);

/// Builds an input stream with a fresh [`recovery::StreamHealth`] attached.
fn open_input_stream(device: cpal::Device, mode: capture::CaptureChannels) -> Result<InputStream, device::AudioError> {
    let health = recovery::StreamHealth::new();
    let (stream, consumer, info) = capture::build_input_stream_on(device, mode, health.clone())?;
    Ok((stream, consumer, info, health))
}

/// Builds an output stream with a fresh [`recovery::StreamHealth`] attached.
fn open_output_stream(device: cpal::Device) -> Result<OutputStream, device::AudioError> {
    let health = recovery::StreamHealth::new();
    let (stream, producer, channels) = playback::build_output_stream_on(device, health.clone())?;
    Ok((stream, producer, channels, health))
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
        let (output_stream, playback, playback_channels, output_health) = open_output_stream(output_device)?;
        let (input_stream, capture, capture_info, input_health) = open_input_stream(input_device, capture_channels)?;
        Ok(Self {
            io: VoiceIo { _output: output_stream, _input: input_stream },
            endpoints: std::sync::Arc::new(std::sync::Mutex::new(VoiceEndpoints {
                playback,
                playback_channels,
                capture,
                capture_channels: capture_info.channels,
                echo_test: false,
            })),
            level_stats: std::sync::Arc::new(meter::LevelStats::default()),
            host_name,
            input_device_name,
            output_device_name,
            capture_channels,
            capture_duplicated_from_mono: capture_info.duplicated_from_mono,
            input_recovery: DirectionRecovery::new(input_health),
            output_recovery: DirectionRecovery::new(output_health),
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

    /// Reopens only the input stream on `device_name` (`None` = system default) *on the currently
    /// selected backend* (`self.host_name`, re-resolved via `device::resolve_host` rather than cached —
    /// see `set_backend`'s doc) and splices its ring consumer into the shared `VoiceEndpoints`. The old
    /// stream is only dropped once the new one is already playing (replaced in place at the end of this
    /// call), so there's no window where capture stops entirely.
    pub fn set_input_device(&mut self, device_name: Option<String>) -> Result<(), device::AudioError> {
        let host = device::resolve_host(self.host_name.as_deref())?;
        let device = resolve_input(&host, device_name.as_deref())?;
        let opened = open_input_stream(device, self.capture_channels)?;
        self.install_input(opened, false);
        self.input_device_name = device_name;
        Ok(())
    }

    /// Splices a freshly built input stream into place (the old one is dropped only now, once the new
    /// one is already running) and starts watching its health.
    fn install_input(&mut self, (stream, capture, capture_info, health): InputStream, on_fallback: bool) {
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.capture = capture;
            guard.capture_channels = capture_info.channels;
        }
        self.io._input = stream;
        self.capture_duplicated_from_mono = capture_info.duplicated_from_mono;
        self.input_recovery.installed(health, std::time::Instant::now(), on_fallback);
    }

    /// Output counterpart of [`Self::install_input`].
    fn install_output(&mut self, (stream, playback, playback_channels, health): OutputStream, on_fallback: bool) {
        {
            let mut guard = self.endpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.playback = playback;
            guard.playback_channels = playback_channels;
        }
        self.io._output = stream;
        self.output_recovery.installed(health, std::time::Instant::now(), on_fallback);
    }

    /// STEP 7.5: reopens the input stream on the *same* device/backend with a new capture channel mode
    /// (Mono/Stereo) — like `set_input_device`, only the affected stream is rebuilt, and the old one
    /// keeps running until the new one is already active, so capture never has a gap.
    pub fn set_capture_channels(&mut self, capture_channels: capture::CaptureChannels) -> Result<(), device::AudioError> {
        let host = device::resolve_host(self.host_name.as_deref())?;
        let device = resolve_input(&host, self.input_device_name.as_deref())?;
        let opened = open_input_stream(device, capture_channels)?;
        self.install_input(opened, false);
        self.capture_channels = capture_channels;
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
        let opened = open_output_stream(device)?;
        self.install_output(opened, false);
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

        let output = open_output_stream(output_device)?;
        let input = open_input_stream(input_device, self.capture_channels)?;
        self.install_output(output, false);
        self.install_input(input, false);
        self.host_name = host_name;
        Ok(())
    }

    /// Upstream Mumble PR #7134 port: checks both streams for device loss (see `audio::recovery`) and
    /// reopens a lost one on the configured device, falling back to the system default; a failed
    /// reopen is retried on the next call. While the default stands in for a configured device, every
    /// call also checks whether the configured one is back and switches to it. `main.rs` calls this
    /// every [`recovery::RECOVERY_POLL_INTERVAL`] and shows the returned events in the chat log.
    ///
    /// Device names in `Settings` are never changed by this: the user's choice stays the target.
    /// Same known limitation as [`Self::set_output_device`] when a replacement output device has a
    /// different channel count than the lost one (the live connection's mixer keeps the old count
    /// until the next reconnect).
    pub fn poll_recovery(&mut self, now: std::time::Instant) -> Vec<recovery::RecoveryEvent> {
        let mut events = Vec::new();
        let host = match device::resolve_host(self.host_name.as_deref()) {
            Ok(host) => host,
            Err(e) => {
                tracing::debug!("audio recovery: backend unavailable: {e}");
                return events;
            }
        };

        if self.input_recovery.watch.needs_reopen(now) {
            let mode = self.capture_channels;
            let result = recovery::reopen_with_fallback(
                self.input_device_name.as_deref(),
                |name| open_input_stream(device::input_device_by_name(&host, name)?, mode),
                || open_input_stream(device::default_input_device(&host)?, mode),
            );
            match result {
                Ok((opened, fallback)) => {
                    self.install_input(opened, fallback);
                    Self::report_reopen(&mut self.input_recovery, "input", fallback, now, &mut events);
                }
                Err(e) => Self::report_lost(&mut self.input_recovery, "input", &e, &mut events),
            }
        } else if let Some(name) = self.input_device_name.clone().filter(|_| probe_due(&mut self.input_recovery, now)) {
            if let Ok(opened) = device::input_device_by_name(&host, &name).and_then(|d| open_input_stream(d, self.capture_channels)) {
                self.install_input(opened, false);
                tracing::info!("audio input device {name:?} is back");
                events.push(recovery::RecoveryEvent::BackOnConfigured { direction: "input" });
            }
        }

        if self.output_recovery.watch.needs_reopen(now) {
            let result = recovery::reopen_with_fallback(
                self.output_device_name.as_deref(),
                |name| open_output_stream(device::output_device_by_name(&host, name)?),
                || open_output_stream(device::default_output_device(&host)?),
            );
            match result {
                Ok((opened, fallback)) => {
                    self.install_output(opened, fallback);
                    Self::report_reopen(&mut self.output_recovery, "output", fallback, now, &mut events);
                }
                Err(e) => Self::report_lost(&mut self.output_recovery, "output", &e, &mut events),
            }
        } else if let Some(name) = self.output_device_name.clone().filter(|_| probe_due(&mut self.output_recovery, now)) {
            if let Ok(opened) = device::output_device_by_name(&host, &name).and_then(open_output_stream) {
                self.install_output(opened, false);
                tracing::info!("audio output device {name:?} is back");
                events.push(recovery::RecoveryEvent::BackOnConfigured { direction: "output" });
            }
        }

        events
    }

    fn report_reopen(
        state: &mut DirectionRecovery,
        direction: &'static str,
        fallback: bool,
        now: std::time::Instant,
        events: &mut Vec<recovery::RecoveryEvent>,
    ) {
        tracing::info!(fallback, "audio {direction} stream reopened");
        if state.last_reopen_report.is_none_or(|last| now.saturating_duration_since(last) >= REOPEN_REPORT_QUIET) {
            state.last_reopen_report = Some(now);
            events.push(recovery::RecoveryEvent::Reopened { direction, fallback });
        }
    }

    fn report_lost(state: &mut DirectionRecovery, direction: &'static str, error: &device::AudioError, events: &mut Vec<recovery::RecoveryEvent>) {
        tracing::debug!("audio {direction} reopen failed: {error}");
        if !state.lost_reported {
            state.lost_reported = true;
            events.push(recovery::RecoveryEvent::Lost { direction, error: error.to_string() });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recovery_state(on_fallback: bool, now: std::time::Instant) -> DirectionRecovery {
        let mut state = DirectionRecovery::new(recovery::StreamHealth::new());
        state.installed(recovery::StreamHealth::new(), now, on_fallback);
        state
    }

    #[test]
    fn the_buffered_audio_is_counted_in_time_whatever_the_channels() {
        let samples_20ms = FRAME_SAMPLES;
        for (playback_channels, capture_channels) in [(1, 1), (2, 2), (2, 1), (1, 2)] {
            let (playback, _speakers) = rtrb::RingBuffer::<f32>::new(samples_20ms * 10 * playback_channels);
            let (mut microphone, capture) = rtrb::RingBuffer::<i16>::new(samples_20ms * 10 * capture_channels);
            let mut endpoints = VoiceEndpoints { playback, playback_channels, capture, capture_channels, echo_test: false };
            assert_eq!(endpoints.buffered_ms(), 0.0, "nothing waits in empty rings");
            endpoints.playback.push_entire_slice(&vec![0.0; samples_20ms * playback_channels]).unwrap();
            assert_eq!(endpoints.buffered_ms(), 20.0);
            microphone.push_entire_slice(&vec![0; 2 * samples_20ms * capture_channels]).unwrap();
            assert_eq!(endpoints.buffered_ms(), 60.0);
        }
    }

    #[test]
    fn the_configured_device_is_only_probed_while_on_fallback_and_at_most_every_probe_interval() {
        let t0 = std::time::Instant::now();
        assert!(!probe_due(&mut recovery_state(false, t0), t0 + FALLBACK_PROBE_INTERVAL * 5));

        let mut state = recovery_state(true, t0);
        assert!(!probe_due(&mut state, t0 + Duration::from_secs(1)), "not right after falling back");
        assert!(probe_due(&mut state, t0 + FALLBACK_PROBE_INTERVAL));
        assert!(!probe_due(&mut state, t0 + FALLBACK_PROBE_INTERVAL + Duration::from_secs(2)));
        assert!(probe_due(&mut state, t0 + FALLBACK_PROBE_INTERVAL * 2));
    }

    #[test]
    fn a_device_that_keeps_dying_is_announced_once_per_quiet_period_and_a_lost_one_once_per_outage() {
        let t0 = std::time::Instant::now();
        let mut state = recovery_state(false, t0);
        let mut events = Vec::new();

        AudioController::report_reopen(&mut state, "input", false, t0, &mut events);
        AudioController::report_reopen(&mut state, "input", false, t0 + Duration::from_secs(2), &mut events);
        AudioController::report_reopen(&mut state, "input", true, t0 + REOPEN_REPORT_QUIET, &mut events);
        assert_eq!(
            events,
            vec![
                recovery::RecoveryEvent::Reopened { direction: "input", fallback: false },
                recovery::RecoveryEvent::Reopened { direction: "input", fallback: true },
            ]
        );

        events.clear();
        let error = device::AudioError::NoInputDevice;
        AudioController::report_lost(&mut state, "input", &error, &mut events);
        AudioController::report_lost(&mut state, "input", &error, &mut events);
        assert_eq!(events.len(), 1, "retries stay quiet");
        state.installed(recovery::StreamHealth::new(), t0, false);
        AudioController::report_lost(&mut state, "input", &error, &mut events);
        assert_eq!(events.len(), 2, "a new outage after a successful reopen is reported again");
    }
}
