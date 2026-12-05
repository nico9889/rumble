//! Audio device loss detection and recovery — port of upstream Mumble PR #7134 ("Fix audio dropout on
//! RDP session start/end"). Upstream's WASAPI backend used to log a device-invalidated error and stop;
//! audio stayed dead until a manual restart. `rumble` had the same shape: `cpal`'s stream error
//! callbacks (`audio::capture`/`audio::playback`) only logged, and nothing ever reopened a stream
//! except a device change in the settings UI.
//!
//! Upstream reacts to the OS's device notifications (removed, re-added, default changed). `cpal` 0.17
//! has no device notifications at all, so this module polls instead:
//!
//! - [`StreamHealth`] is shared with one stream's callbacks. The error callback marks it broken on
//!   anything but a buffer under/overrun; the data callback bumps a counter (one relaxed atomic add —
//!   realtime-safe, no allocation, no lock).
//! - [`StreamWatch`] is the controller-side view of one [`StreamHealth`]: a stream needs reopening when
//!   it is marked broken, or when its callbacks stopped for [`STALL_TIMEOUT`] (some backends, ALSA
//!   among them, report a vanished device only as a stream that silently stops, or as a stream of
//!   backend-specific errors).
//! - [`reopen_with_fallback`] is the "configured device first, system default second" policy
//!   `audio::AudioController::poll_recovery` applies, retried on every poll while it keeps failing.
//!
//! The actual reopen (`cpal` device enumeration and stream construction) needs real hardware and is not
//! covered by `cargo test`; everything above it is, with fakes.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often `main.rs` asks `AudioController::poll_recovery` to check both streams.
pub const RECOVERY_POLL_INTERVAL: Duration = Duration::from_secs(2);

/// A stream whose data callback hasn't run for this long is treated as dead. Normal streams call back
/// every few milliseconds, so this only ever trips on a real stall.
pub const STALL_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether a `cpal` stream error means the stream is unusable. A buffer under/overrun is a glitch the
/// stream recovers from by itself; everything else (device gone, stream invalidated, or a
/// backend-specific failure, which is how ALSA reports an unplugged device) asks for a reopen.
pub fn is_fatal(error: &cpal::Error) -> bool {
    // Xruns are glitches; `DeviceChanged` means cpal already rerouted a default-device stream; a refused
    // real-time promotion degrades latency only. Anything else (device gone, stream invalidated, backend
    // error such as ALSA's POLLERR on unplug) leaves the stream dead.
    !matches!(
        error.kind(),
        cpal::ErrorKind::Xrun | cpal::ErrorKind::DeviceChanged | cpal::ErrorKind::RealtimeDenied
    )
}

/// Shared between one `cpal` stream's callbacks and the controller — see the module doc.
#[derive(Debug, Default)]
pub struct StreamHealth {
    broken: AtomicBool,
    callbacks: AtomicU64,
}

impl StreamHealth {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// Called from the data callback on every invocation.
    pub fn note_callback(&self) {
        self.callbacks.fetch_add(1, Ordering::Relaxed);
    }

    /// Called from the error callback. Logs only the first fatal error of a stream (ALSA keeps calling
    /// back with errors in a tight loop after an unplug) and every non-fatal one at debug level.
    pub fn note_error(&self, direction: &str, error: &cpal::Error) {
        if !is_fatal(error) {
            tracing::debug!("{direction} stream glitch: {error}");
        } else if !self.broken.swap(true, Ordering::Relaxed) {
            tracing::warn!("{direction} stream failed, will try to reopen it: {error}");
        }
    }

    fn is_broken(&self) -> bool {
        self.broken.load(Ordering::Relaxed)
    }

    fn callback_count(&self) -> u64 {
        self.callbacks.load(Ordering::Relaxed)
    }
}

/// The controller-side watchdog for one stream's [`StreamHealth`].
#[derive(Debug)]
pub struct StreamWatch {
    health: Arc<StreamHealth>,
    last_count: u64,
    last_progress: Instant,
}

impl StreamWatch {
    pub fn new(health: Arc<StreamHealth>, now: Instant) -> Self {
        let last_count = health.callback_count();
        Self { health, last_count, last_progress: now }
    }

    /// Whether the stream should be reopened as of `now`: marked broken by its error callback, or no
    /// data callback for [`STALL_TIMEOUT`].
    pub fn needs_reopen(&mut self, now: Instant) -> bool {
        if self.health.is_broken() {
            return true;
        }
        let count = self.health.callback_count();
        if count != self.last_count {
            self.last_count = count;
            self.last_progress = now;
            return false;
        }
        now.saturating_duration_since(self.last_progress) >= STALL_TIMEOUT
    }
}

/// Opens the configured device (`configured`, `None` = system default) and, if a *named* device can't
/// be opened (unplugged, renamed), the system default instead. Returns what was opened and whether
/// that was the fallback. Both closures stand in for "resolve and build a `cpal` stream", so the policy
/// is testable without hardware.
pub fn reopen_with_fallback<T, E: std::fmt::Display>(
    configured: Option<&str>,
    mut open_named: impl FnMut(&str) -> Result<T, E>,
    mut open_default: impl FnMut() -> Result<T, E>,
) -> Result<(T, bool), E> {
    let Some(name) = configured else {
        return open_default().map(|opened| (opened, false));
    };
    match open_named(name) {
        Ok(opened) => Ok((opened, false)),
        Err(e) => {
            tracing::debug!("configured audio device {name:?} unavailable ({e}), trying the system default");
            open_default().map(|opened| (opened, true))
        }
    }
}

/// What `AudioController::poll_recovery` did, for the chat log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecoveryEvent {
    /// A lost stream was reopened. `fallback` is true when the configured device was missing and the
    /// system default was used instead.
    Reopened { direction: &'static str, fallback: bool },
    /// A stream was lost and couldn't be reopened yet; retried on every poll. Reported once per outage.
    Lost { direction: &'static str, error: String },
    /// The configured device came back while the system default was standing in for it.
    BackOnConfigured { direction: &'static str },
}

impl std::fmt::Display for RecoveryEvent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Reopened { direction, fallback: false } => write!(f, "Audio {direction} device was lost and has been reopened."),
            Self::Reopened { direction, fallback: true } => {
                write!(f, "Audio {direction} device was lost; using the system default {direction} device until it comes back.")
            }
            Self::Lost { direction, error } => write!(f, "Audio {direction} device lost ({error}). Retrying in the background."),
            Self::BackOnConfigured { direction } => write!(f, "Audio {direction} device is back; switched to it again."),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_glitches_and_reroutes_are_not_fatal() {
        use cpal::{Error, ErrorKind};
        assert!(!is_fatal(&Error::new(ErrorKind::Xrun)));
        assert!(!is_fatal(&Error::new(ErrorKind::DeviceChanged)));
        assert!(!is_fatal(&Error::new(ErrorKind::RealtimeDenied)));
        assert!(is_fatal(&Error::new(ErrorKind::DeviceNotAvailable)));
        assert!(is_fatal(&Error::new(ErrorKind::StreamInvalidated)));
        assert!(is_fatal(&Error::with_message(ErrorKind::BackendError, "POLLERR")));
    }

    #[test]
    fn a_healthy_stream_never_needs_reopening() {
        let health = StreamHealth::new();
        let t0 = Instant::now();
        let mut watch = StreamWatch::new(health.clone(), t0);
        for second in 1..10 {
            health.note_callback();
            assert!(!watch.needs_reopen(t0 + Duration::from_secs(second)));
        }
    }

    #[test]
    fn a_fatal_error_asks_for_a_reopen_and_a_glitch_does_not() {
        let health = StreamHealth::new();
        let t0 = Instant::now();
        let mut watch = StreamWatch::new(health.clone(), t0);
        health.note_error("input", &cpal::Error::new(cpal::ErrorKind::Xrun));
        health.note_callback();
        assert!(!watch.needs_reopen(t0));
        health.note_error("input", &cpal::Error::new(cpal::ErrorKind::DeviceNotAvailable));
        health.note_callback(); // still being called back doesn't clear a fatal error
        assert!(watch.needs_reopen(t0 + Duration::from_millis(1)));
    }

    #[test]
    fn a_stream_whose_callbacks_stop_needs_reopening_after_the_stall_timeout() {
        let health = StreamHealth::new();
        let t0 = Instant::now();
        let mut watch = StreamWatch::new(health.clone(), t0);
        health.note_callback();
        assert!(!watch.needs_reopen(t0 + Duration::from_secs(1)));
        // No callbacks from here on.
        assert!(!watch.needs_reopen(t0 + Duration::from_secs(1) + STALL_TIMEOUT - Duration::from_millis(1)));
        assert!(watch.needs_reopen(t0 + Duration::from_secs(1) + STALL_TIMEOUT));
    }

    #[test]
    fn reopen_prefers_the_configured_device() {
        let opened = reopen_with_fallback(Some("USB headset"), |name| Ok::<_, String>(name.to_string()), || Ok("default".to_string()));
        assert_eq!(opened, Ok(("USB headset".to_string(), false)));
    }

    #[test]
    fn reopen_falls_back_to_the_default_when_the_configured_device_is_gone() {
        let opened = reopen_with_fallback(Some("USB headset"), |_| Err::<String, _>("not found".to_string()), || Ok("default".to_string()));
        assert_eq!(opened, Ok(("default".to_string(), true)));
    }

    #[test]
    fn reopen_with_no_configured_device_uses_the_default_and_is_not_a_fallback() {
        let mut named_calls = 0;
        let opened = reopen_with_fallback(
            None,
            |_| {
                named_calls += 1;
                Ok::<_, String>("named".to_string())
            },
            || Ok("default".to_string()),
        );
        assert_eq!(opened, Ok(("default".to_string(), false)));
        assert_eq!(named_calls, 0);
    }

    #[test]
    fn reopen_reports_the_error_when_nothing_can_be_opened() {
        let opened = reopen_with_fallback(Some("gone"), |_| Err::<(), _>("gone".to_string()), || Err("no default".to_string()));
        assert_eq!(opened, Err("no default".to_string()));
    }
}
