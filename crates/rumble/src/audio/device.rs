//! `cpal` device/config selection (STEP 6b). Not unit-testable — needs a real audio device, which
//! this project's devcontainer/CI environment doesn't have (see PLAN.md's own list of legitimately
//! uncoverable areas: "I/O reale `cpal`"). Kept deliberately thin: this is the *only* module that
//! calls into `cpal::default_host()`/`Device`, so the untestable surface is as small as possible.
//!
//! **STEP 7.4 — host ("backend") selection**: every device function below now takes an explicit
//! `&cpal::Host` instead of reaching for `cpal::default_host()` itself — [`resolve_host`] is the one
//! place that turns a persisted `Settings::audio_backend` name (`None` = default/only host) into a
//! live `cpal::Host`, mirroring cpal's own `available_hosts()`/`HostId`/`host_from_id` API and the
//! "backend, then device within it" two-level structure of the original Mumble client's
//! `AudioInputRegistrar`/`AudioOutputRegistrar` (`mumble/src/mumble/AudioInput.h:125-144`). On every
//! platform this app currently ships for (Linux/ALSA, Windows/WASAPI, macOS/CoreAudio) `cpal`
//! compiles in exactly one host, so `available_host_names()` returns a single entry — see that
//! function's doc for why JACK is deliberately not among them.

use cpal::traits::{DeviceTrait, HostTrait};
use cpal::{Device, HostId, SampleFormat, SupportedStreamConfig};

use crate::audio::SAMPLE_RATE;

#[derive(Debug)]
pub enum AudioError {
    NoOutputDevice,
    NoInputDevice,
    /// STEP 7.1: a device name from `Settings::input_device`/`output_device` no longer matches any
    /// currently-enumerated device (unplugged, renamed, or just a stale setting from another machine).
    DeviceNotFound { name: String, direction: &'static str },
    /// STEP 7.4: a `Settings::audio_backend` name that doesn't match any host currently reported by
    /// `cpal::available_hosts()` — same "clear error, never silently substitute" principle as
    /// [`AudioError::DeviceNotFound`], one level up (backend, not device within it).
    HostNotFound { name: String },
    /// STEP 7.4: the host *was* in `cpal::available_hosts()` but `cpal::host_from_id` still failed to
    /// initialize it (e.g. torn down between enumeration and use) — a narrow race, not expected in
    /// normal operation, but still a clear error rather than a silent fallback to the default host.
    /// cpal 0.18 replaced its per-operation error types with one `cpal::Error` (`kind()` + message),
    /// so this and the variants below all carry that.
    HostUnavailable(cpal::Error),
    Config(cpal::Error),
    /// No resampler in this STEP (PLAN.md's accepted limitation): the device must offer
    /// [`SAMPLE_RATE`] natively in `f32`, or this fails with the rates it does support so the user
    /// can fix it in their OS sound settings instead of getting silent garbled audio.
    UnsupportedConfig { device: String, direction: &'static str, available_sample_rates: String },
    Build(cpal::Error),
    Play(cpal::Error),
}

impl std::fmt::Display for AudioError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AudioError::NoOutputDevice => write!(f, "no audio output device available"),
            AudioError::NoInputDevice => write!(f, "no audio input device available"),
            AudioError::DeviceNotFound { name, direction } => write!(f, "{direction} device {name:?} not found"),
            AudioError::HostNotFound { name } => write!(f, "audio backend {name:?} not found"),
            AudioError::HostUnavailable(e) => write!(f, "audio backend unavailable: {e}"),
            AudioError::Config(e) => write!(f, "could not query device configurations: {e}"),
            AudioError::UnsupportedConfig { device, direction, available_sample_rates } => write!(
                f,
                "{device} ({direction}) has no {SAMPLE_RATE} Hz f32 configuration; available sample rates: {available_sample_rates}"
            ),
            AudioError::Build(e) => write!(f, "could not build the audio stream: {e}"),
            AudioError::Play(e) => write!(f, "could not start the audio stream: {e}"),
        }
    }
}

impl std::error::Error for AudioError {}

/// Which of several channel counts a stream should have, the smallest key first: `wanted`, else the next larger one, which
/// has room for all `wanted` channels, else the largest. The sound servers of Linux offer every count from one on, whatever
/// the device has, and convert.
fn channel_preference(channels: u16, wanted: u16) -> (bool, u16) {
    (channels < wanted, channels.abs_diff(wanted))
}

/// Finds an `f32` configuration for `device` that supports [`SAMPLE_RATE`] natively, with `wanted_channels` if there is one
/// ([`channel_preference`]). `direction` is only used to label the error.
pub fn f32_config_at_sample_rate(
    device: &Device,
    direction: &'static str,
    is_output: bool,
    wanted_channels: u16,
) -> Result<SupportedStreamConfig, AudioError> {
    let device_name = device.description().map(|d| d.name().to_string()).unwrap_or_else(|_| "<unknown device>".to_string());

    let configs: Vec<_> = if is_output {
        device.supported_output_configs().map_err(AudioError::Config)?.collect()
    } else {
        device.supported_input_configs().map_err(AudioError::Config)?.collect()
    };

    let matching = configs
        .iter()
        .filter(|c| c.sample_format() == SampleFormat::F32)
        .filter(|c| c.min_sample_rate() <= SAMPLE_RATE && SAMPLE_RATE <= c.max_sample_rate())
        .min_by_key(|c| channel_preference(c.channels(), wanted_channels));

    match matching {
        Some(range) => Ok((*range).with_sample_rate(SAMPLE_RATE)),
        None => {
            let available_sample_rates =
                configs.iter().map(|c| format!("{}-{} Hz ({:?})", c.min_sample_rate(), c.max_sample_rate(), c.sample_format())).collect::<Vec<_>>().join(", ");
            Err(AudioError::UnsupportedConfig { device: device_name, direction, available_sample_rates })
        }
    }
}

/// Every host name `cpal` compiled in and reports available on this machine (`cpal::available_hosts()`
/// — a `Vec<HostId>`, mapped through `HostId::name()`), for the STEP 7.4 backend picker. On every
/// platform this app currently targets that's exactly one entry (`"ALSA"` on Linux, `"WASAPI"` on
/// Windows, `"CoreAudio"` on macOS; cpal before 0.18 spelled the first two `"Alsa"`/`"Wasapi"`) — JACK
/// is feature-gated in `cpal` and deliberately not enabled in `Cargo.toml` (superseded by PipeWire on
/// modern Linux, itself already reached transparently through this same ALSA host via the distro's
/// `pipewire-alsa`/`pulseaudio-alsa` compatibility plugins). cpal 0.18 added native PipeWire and
/// PulseAudio hosts, also feature-gated and not enabled here (they would add build-time system
/// libraries). Kept generic (mirroring `cpal`'s own
/// `available_hosts()`/`HostId` API) so a future host slots in with no restructuring here.
pub fn available_host_names() -> Vec<String> {
    cpal::available_hosts().into_iter().map(|id| id.name().to_string()).collect()
}

/// Turns a persisted `Settings::audio_backend` name into a live `cpal::Host` — `None` (or every
/// platform's single-host case) resolves to [`cpal::default_host`]. A *named* backend that no longer
/// matches any [`available_host_names`] entry surfaces as [`AudioError::HostNotFound`] rather than
/// silently falling back to the default host — same "never silently substitute" principle
/// [`input_device_by_name`]/[`output_device_by_name`] already apply one level down.
///
/// The name is matched ignoring ASCII case: cpal 0.18 renamed its hosts from the enum variant
/// (`"Alsa"`, `"Wasapi"`) to the usual spelling (`"ALSA"`, `"WASAPI"`), and settings saved by an
/// earlier build still hold the old spelling. Every rename was case-only.
pub fn resolve_host(name: Option<&str>) -> Result<cpal::Host, AudioError> {
    let Some(name) = name else { return Ok(cpal::default_host()) };
    let id = cpal::available_hosts()
        .into_iter()
        .find(|id: &HostId| id.name().eq_ignore_ascii_case(name))
        .ok_or_else(|| AudioError::HostNotFound { name: name.to_string() })?;
    cpal::host_from_id(id).map_err(AudioError::HostUnavailable)
}

/// The current spelling of a persisted backend name (see [`resolve_host`] on the cpal 0.18 rename), or
/// the name unchanged when no available host matches it — so a settings dropdown still selects the
/// right entry for a name saved before the rename.
pub fn canonical_host_name(name: &str) -> String {
    cpal::available_hosts()
        .into_iter()
        .map(|id| id.name())
        .find(|current| current.eq_ignore_ascii_case(name))
        .map_or_else(|| name.to_string(), str::to_string)
}

pub fn default_output_device(host: &cpal::Host) -> Result<Device, AudioError> {
    host.default_output_device().ok_or(AudioError::NoOutputDevice)
}

pub fn default_input_device(host: &cpal::Host) -> Result<Device, AudioError> {
    host.default_input_device().ok_or(AudioError::NoInputDevice)
}

/// `Device::name()` is deprecated in favor of `description().name()` (which carries structured
/// manufacturer/type metadata this app has no use for) — this is the plain string every other function
/// below actually wants, without repeating the `.description().ok().map(...)` dance at each call site.
fn device_name(device: &Device) -> Option<String> {
    device.description().ok().map(|d| d.name().to_string())
}

/// Every input device name `host` currently reports, in enumeration order — for the STEP 7.1 device
/// picker. A device whose name can't be read is skipped rather than failing the whole listing, same
/// "one bad entry shouldn't hide the rest" precedent as `identity::IdentityStore::list`.
pub fn list_input_device_names(host: &cpal::Host) -> Vec<String> {
    let Ok(devices) = host.input_devices() else { return Vec::new() };
    devices.filter_map(|d| device_name(&d)).collect()
}

pub fn list_output_device_names(host: &cpal::Host) -> Vec<String> {
    let Ok(devices) = host.output_devices() else { return Vec::new() };
    devices.filter_map(|d| device_name(&d)).collect()
}

/// Finds an input device by exact name (as returned by [`list_input_device_names`]) on `host`, for
/// reopening a device saved in `Settings::input_device`. `AudioController` falls back to
/// [`default_input_device`] when `Settings` has no saved name at all (`None`, "system default") —
/// this function itself does not: a *named* device that's gone missing (unplugged, renamed, or just
/// absent from a different host after a backend switch) should surface as an error, not silently
/// substitute a different device the user didn't ask for.
pub fn input_device_by_name(host: &cpal::Host, name: &str) -> Result<Device, AudioError> {
    let Ok(mut devices) = host.input_devices() else {
        return Err(AudioError::DeviceNotFound { name: name.to_string(), direction: "input" });
    };
    devices
        .find(|d| device_name(d).as_deref() == Some(name))
        .ok_or_else(|| AudioError::DeviceNotFound { name: name.to_string(), direction: "input" })
}

pub fn output_device_by_name(host: &cpal::Host, name: &str) -> Result<Device, AudioError> {
    let Ok(mut devices) = host.output_devices() else {
        return Err(AudioError::DeviceNotFound { name: name.to_string(), direction: "output" });
    };
    devices
        .find(|d| device_name(d).as_deref() == Some(name))
        .ok_or_else(|| AudioError::DeviceNotFound { name: name.to_string(), direction: "output" })
}

/// STEP 7.4: [`resolve_host`]/[`available_host_names`] are the one bit of this module that's actually
/// unit-testable without a real audio device — they only ever construct/enumerate a `cpal::Host`
/// object, never a `Device`/`Stream`. Everything else in this file stays untestable in this
/// environment for the reason stated in the module doc.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolve_host_with_no_name_returns_the_default_host() {
        assert!(resolve_host(None).is_ok());
    }

    #[test]
    fn resolve_host_rejects_a_name_not_among_available_hosts_instead_of_silently_falling_back() {
        // `cpal::Host` doesn't implement `Debug`, so `Result::unwrap_err`/`{:?}` aren't available here.
        let Err(err) = resolve_host(Some("definitely-not-a-real-cpal-host")) else {
            panic!("expected an unresolvable host name to fail");
        };
        match err {
            AudioError::HostNotFound { name } => assert_eq!(name, "definitely-not-a-real-cpal-host"),
            AudioError::HostUnavailable(_) => panic!("expected HostNotFound, got HostUnavailable"),
            _ => panic!("expected HostNotFound"),
        }
    }

    #[test]
    fn every_available_host_name_round_trips_through_resolve_host() {
        let names = available_host_names();
        assert!(!names.is_empty(), "this build should have at least one compiled-in cpal host (e.g. ALSA on Linux)");
        for name in names {
            assert!(resolve_host(Some(&name)).is_ok(), "available host {name:?} should resolve");
        }
    }

    /// cpal 0.18 renamed its hosts by case only (`"Alsa"` became `"ALSA"`): a backend name saved by an
    /// earlier build must still resolve, and map to the current spelling for the settings dropdown.
    #[test]
    fn a_host_name_saved_before_the_cpal_rename_still_resolves() {
        for name in available_host_names() {
            let legacy: String = name.chars().enumerate().map(|(i, c)| if i == 0 { c } else { c.to_ascii_lowercase() }).collect();
            assert!(resolve_host(Some(&legacy)).is_ok(), "legacy spelling {legacy:?} of {name:?} should resolve");
            assert_eq!(canonical_host_name(&legacy), name);
        }
        assert_eq!(canonical_host_name("definitely-not-a-real-cpal-host"), "definitely-not-a-real-cpal-host");
    }

    #[test]
    fn a_stream_has_the_wanted_channels_or_room_for_them() {
        let chosen = |offered: &[u16], wanted| offered.iter().copied().min_by_key(|&channels| channel_preference(channels, wanted));
        assert_eq!(chosen(&[1, 2, 3, 6], 2), Some(2), "a sound server on Linux");
        assert_eq!(chosen(&[1, 2, 3, 6], 1), Some(1));
        assert_eq!(chosen(&[1, 8, 6], 2), Some(6));
        assert_eq!(chosen(&[1], 2), Some(1));
        assert_eq!(chosen(&[], 2), None);
    }
}
