//! Live VU-meter / VAD-threshold visualization widget (deferred from STEP 7.2's loopback-test stage —
//! see `audio::loopback`'s and `ui::audio_wizard`'s module docs for the open note this closes), mirroring
//! the original client's `AudioBar` widgets (READ-ONLY reference, `mumble/src/mumble/AudioStats.h/.cpp` +
//! `AudioWizard.cpp`): two color-banded horizontal bars —
//!
//! - **Mic level**: the raw captured signal's instantaneous peak amplitude
//!   ([`crate::audio::meter::peak_amplitude`]), with a slowly-decaying peak-hold marker
//!   ([`PeakHold`]). Colored blue while quiet, green in normal range, red once close to clipping
//!   ([`mic_band`]). **Declared simplification vs. upstream**: upstream's own mic bar zones are driven
//!   by a user-adjustable "Min"/amplify pair; `rumble` has no such control (its transmit gating is a
//!   single VAD probability threshold, not an amplitude min/max pair — see `net::voice::TransmitMode`),
//!   so this bar's zone boundaries are fixed constants instead of a live-dragged marker. Shown even
//!   under `Ptt`/`Continuous` transmit modes (a mic level is meaningful regardless of *why* audio gets
//!   sent) and even before the user has pressed PTT — a level meter is useful before transmission
//!   starts, not just during it.
//! - **Voice activity (VAD)**: the RNN-VAD's speech probability (`audio::vad::Vad::analyze_20ms_frame`,
//!   already computed by `net::voice::VoicePath::should_transmit`'s `TransmitMode::Voice` branch, until
//!   now only logged via `tracing::debug!` and discarded — see `audio::meter`'s doc for the plumbing that
//!   changes that). Colored red below the live VAD threshold slider's value, yellow in a narrow band
//!   around it, green confidently above — the threshold marker itself tracks
//!   `state::SettingsStore`'s current `VoiceOptions::vad_threshold` value live, on every poll (shown only
//!   while `transmit_mode` is `Voice`, per the "hidden under other modes" note below), so dragging the
//!   "Voice activation threshold" field on the same page moves this bar's marker in step.
//!   **Hidden, not stale/zero, under `Ptt`/`Continuous`**: those modes never construct a `Vad` at all
//!   (`net::voice::VoicePath::start`'s doc) — [`crate::audio::meter::LevelStats::vad`] returns `None` in
//!   that case (and immediately on a mode switch, not just once a fresh frame arrives), and this widget
//!   renders that as an explicit "not applicable" message rather than a bar reading 0%, which would
//!   otherwise look like "confirmed no speech" instead of "not being measured".
//!
//! **Refresh mechanism**: this project's continuously-updating windows (the talking indicator in
//! `ui::roster`/`ui::talking_ui`) are event-driven (`cx.observe`/`NetEvent`-folding), which doesn't fit
//! here — there is no discrete "level changed" event, only a value that's fresh on every 20ms capture
//! frame (`audio::meter`'s doc) and needs polling. [`VuMeter::new`] starts a self-perpetuating
//! `cx.spawn` loop (`gpui-component`'s own `Progress` widget establishes this exact
//! `cx.background_executor().timer(_).await` + `this.update(...)` pattern for its animation tick, see
//! that vendored source) that calls `cx.notify()` every [`POLL_INTERVAL`] for as long as this entity is
//! alive — `this.update(...)` returning `Err` (the entity/window has been dropped) stops the loop, no
//! explicit teardown needed.
//!
//! **Built on `gpui_component::progress::Progress`, not painted from scratch**: covers the animated
//! filled-bar part (PLAN.md's "prefer widgets over hand-rolled primitives" guideline); the color bands
//! and threshold/peak-hold markers it doesn't support are composed on top as thin absolutely-positioned
//! overlays, the smallest addition that covers what `Progress` alone doesn't.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gpui::{
    canvas, div, prelude::*, px, relative, size, App, AvailableSpace, Bounds, ContentMask, Context, Entity, Hsla, IntoElement, Pixels, Render, SharedString, Styled, Window,
};
use gpui_component::progress::Progress;
use gpui_component::{h_flex, v_flex, ActiveTheme};

use crate::audio::meter::LevelStats;
use crate::net::TransmitMode;
use crate::state::SettingsStore;

/// Roughly the same cadence the capture pipeline publishes fresh values at (`audio::meter`'s doc: one
/// 20ms frame at a time) — polling any slower would visibly lag behind the live signal, any faster
/// wouldn't show anything new between ticks.
const POLL_INTERVAL: Duration = Duration::from_millis(20);

/// How long a freshly-set mic peak takes to decay back to silence if never re-triggered by a louder
/// frame — matches the original `AudioBar`'s own peak-hold behavior (a brief marker line, not a
/// permanently "stuck" indicator).
const HOLD_DECAY: Duration = Duration::from_millis(1000);

/// Fixed mic-level band boundaries — see the module doc's "declared simplification" note for why these
/// are constants rather than a user-adjustable marker.
const MIC_QUIET_LEVEL: f32 = 0.02;
const MIC_CLIP_LEVEL: f32 = 0.90;

/// Half-width of the VAD bar's "near the threshold" yellow band, in probability units either side of the
/// live threshold value.
const VAD_BAND_MARGIN: f32 = 0.05;

/// Which of a bar's three color zones a value currently falls in — the *meaning* of each variant differs
/// between the mic bar ([`mic_band`]) and the VAD bar ([`vad_band`]), see this module's doc for both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Band {
    Low,
    Mid,
    High,
}

/// Classifies a mic peak level (`[0.0, 1.0]`) into the fixed blue/green/red zones described in the
/// module doc.
pub fn mic_band(level: f32) -> Band {
    if level >= MIC_CLIP_LEVEL {
        Band::High
    } else if level < MIC_QUIET_LEVEL {
        Band::Low
    } else {
        Band::Mid
    }
}

/// Classifies a VAD speech probability relative to the live threshold slider's value into the
/// red/yellow/green zones described in the module doc.
pub fn vad_band(probability: f32, threshold: f32) -> Band {
    if probability >= threshold + VAD_BAND_MARGIN {
        Band::High
    } else if probability >= threshold - VAD_BAND_MARGIN {
        Band::Mid
    } else {
        Band::Low
    }
}

/// A decaying peak-hold marker: tracks the highest recently-seen level, sliding back down to the live
/// level over [`HOLD_DECAY`] unless interrupted by an even higher one. Pure and time-injected (`now` is
/// always caller-supplied, never read internally) — same testable-with-synthetic-time shape as
/// `audio::vad::VadGate::update`.
pub struct PeakHold {
    peak: f32,
    peak_set_at: Instant,
}

impl PeakHold {
    pub fn new(now: Instant) -> Self {
        Self { peak: 0.0, peak_set_at: now }
    }

    /// Feeds one fresh instantaneous level reading, returns the hold marker's value to render *right
    /// now* (not the live level itself — the caller draws both, this is only the marker). A level at or
    /// above the hold's current (possibly already partially decayed) value snaps the hold straight to
    /// it and restarts the decay clock from `now`; otherwise the hold keeps decaying toward 0 from
    /// whenever it was last set, linearly over [`HOLD_DECAY`], and can never read below the live level
    /// (a peak marker sitting behind the bar it decorates would look broken).
    pub fn update(&mut self, level: f32, now: Instant) -> f32 {
        let elapsed = now.saturating_duration_since(self.peak_set_at);
        let decay_fraction = (elapsed.as_secs_f32() / HOLD_DECAY.as_secs_f32()).min(1.0);
        let decayed = self.peak * (1.0 - decay_fraction);
        if level >= decayed {
            self.peak = level;
            self.peak_set_at = now;
        } else {
            self.peak = decayed;
        }
        self.peak
    }
}

/// The live widget — one instance per place it's shown (`ui::settings`'s Voice page,
/// `ui::audio_wizard`'s Test screen), each polling the same `Arc<LevelStats>` independently. See the
/// module doc for the refresh mechanism and each bar's semantics.
pub struct VuMeter {
    level_stats: Arc<LevelStats>,
    mic_hold: PeakHold,
}

impl VuMeter {
    pub fn new(level_stats: Arc<LevelStats>, cx: &mut Context<Self>) -> Self {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(POLL_INTERVAL).await;
            if this.update(cx, |_, cx| cx.notify()).is_err() {
                break; // the entity (and whatever window held it) is gone -- stop polling.
            }
        })
        .detach();

        Self { level_stats, mic_hold: PeakHold::new(Instant::now()) }
    }
}

impl Render for VuMeter {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let now = Instant::now();
        let mic_level = self.level_stats.mic_peak();
        let mic_hold = self.mic_hold.update(mic_level, now);
        let mic_color = match mic_band(mic_level) {
            Band::Low => cx.theme().blue,
            Band::Mid => cx.theme().green,
            Band::High => cx.theme().red,
        };

        let vad = self.level_stats.vad();
        // STEP 7.6: `vad_threshold` is now an independent `VoiceOptions` field (Bug 1's fix) — only
        // `transmit_mode` decides whether it's currently relevant, the value itself no longer lives
        // inside the `Voice` variant.
        let current_voice_options = cx.global::<SettingsStore>().settings().voice_options;
        let vad_threshold = match current_voice_options.transmit_mode {
            TransmitMode::Voice => Some(current_voice_options.vad_threshold),
            TransmitMode::Ptt | TransmitMode::Continuous => None,
        };

        v_flex()
            .debug_selector(|| "vu-meter".to_string())
            .gap_2()
            .child(labeled_bar("Mic level", mic_level, bar_track("vu-mic", "Mic level".into(), mic_level, mic_color, Some(mic_hold), cx.theme().foreground)))
            .child(match (vad, vad_threshold) {
                (Some(probability), Some(threshold)) => {
                    let color = match vad_band(probability, threshold) {
                        Band::Low => cx.theme().red,
                        Band::Mid => cx.theme().yellow,
                        Band::High => cx.theme().green,
                    };
                    let name = vad_accessible_name(threshold);
                    labeled_bar("Voice activity", probability, bar_track("vu-vad", name, probability, color, Some(threshold), cx.theme().foreground))
                        .into_any_element()
                }
                _ => div()
                    .text_xs()
                    .text_color(cx.theme().muted_foreground)
                    .child("Voice activity: only shown in \"Voice activation\" transmit mode.")
                    .into_any_element(),
            })
    }
}

/// The place of a meter in a page that does not contain it.
///
/// gpui draws every view that contains a changed one, so a meter inside a page would have the whole page drawn at each
/// tick. Instead the page only keeps the space ([`Self::reserve`]), and the view that contains the page draws the meter
/// there, after it ([`Self::fill`]).
#[derive(Clone, Default)]
pub struct MeterPlace {
    /// What the meter needed when it was last drawn.
    height: Rc<Cell<Pixels>>,
    spot: Rc<RefCell<Option<Spot>>>,
}

/// Where the page was last drawn with the space on screen, and how things look there.
#[derive(Clone)]
struct Spot {
    bounds: Bounds<Pixels>,
    mask: ContentMask<Pixels>,
    text_color: Hsla,
}

impl MeterPlace {
    /// The page is about to be drawn, perhaps without the space.
    pub fn clear(&self) {
        self.spot.take();
    }

    /// The space for the meter.
    pub fn reserve(&self) -> impl IntoElement + use<> {
        let spot = self.spot.clone();
        let note_spot = canvas(
            move |bounds, window, _| {
                *spot.borrow_mut() = Some(Spot { bounds, mask: window.content_mask(), text_color: window.text_style().color });
            },
            |_, (), _, _| {},
        );
        div().debug_selector(|| "vu-meter-place".to_string()).w_full().h(self.height.get()).child(note_spot.size_full())
    }

    /// Draws `meter` in the space, if there is one on screen. `page` is told when it needs another height.
    pub fn fill<Page: 'static>(&self, meter: Entity<VuMeter>, page: Entity<Page>) -> impl IntoElement + use<Page> {
        let place = self.clone();
        canvas(
            move |_, window, cx| {
                let Spot { bounds, mask, text_color } = place.spot.borrow().clone()?;
                let mut meter = div().w_full().text_color(text_color).child(meter).into_any_element();
                let needed = window.with_content_mask(Some(mask), |window| {
                    let available = size(AvailableSpace::Definite(bounds.size.width), AvailableSpace::MinContent);
                    let needed = meter.layout_as_root(available, window, cx);
                    meter.prepaint_at(bounds.origin, window, cx);
                    needed
                });
                if place.height.replace(needed.height) != needed.height {
                    cx.defer(move |cx: &mut App| page.update(cx, |_, cx| cx.notify()));
                }
                Some((meter, mask))
            },
            |_, drawn, window, cx| {
                if let Some((mut meter, mask)) = drawn {
                    window.with_content_mask(Some(mask), |window| meter.paint(window, cx));
                }
            },
        )
        .absolute()
    }
}

/// A label + percentage readout above one [`bar_track`].
fn labeled_bar(label: &'static str, live: f32, bar: impl IntoElement) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(
            h_flex().justify_between().child(div().text_xs().child(label)).child(
                div().text_xs().child(SharedString::from(format!("{:.0}%", (live.clamp(0.0, 1.0) * 100.0).round()))),
            ),
        )
        .child(bar)
}

/// F07 (STEP 9.8): the VAD bar's accessible name also says where the threshold marker is, which is
/// otherwise only drawn.
pub(crate) fn vad_accessible_name(threshold: f32) -> SharedString {
    format!("Voice activity, threshold {:.0}%", (threshold.clamp(0.0, 1.0) * 100.0).round()).into()
}

/// The shared visual shell both bars use: a `Progress` fill colored for the current band, plus an
/// optional thin marker line (peak-hold for the mic bar, live threshold for the VAD bar) at
/// `marker_fraction` (`[0.0, 1.0]`, same scale as `fill_fraction`).
///
/// F07 (STEP 9.8): GPUI Kit's `Progress` is a `ProgressIndicator` node with the value as a number from 0
/// to 100; `name` makes it say which bar it is. The kit fixes the role, so it is not `Meter`.
fn bar_track(
    id: &'static str,
    name: SharedString,
    fill_fraction: f32,
    fill_color: Hsla,
    marker_fraction: Option<f32>,
    marker_color: Hsla,
) -> impl IntoElement {
    div()
        .relative()
        .w_full()
        .child(Progress::new(id).value(fill_fraction.clamp(0.0, 1.0) * 100.0).color(fill_color).accessibility_label(name))
        .when_some(marker_fraction, |el, fraction| {
            el.child(div().absolute().top(px(-2.0)).bottom(px(-2.0)).left(relative(fraction.clamp(0.0, 1.0))).w(px(2.0)).bg(marker_color))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vad_bar_names_its_threshold() {
        assert_eq!(vad_accessible_name(0.6), "Voice activity, threshold 60%");
        assert_eq!(vad_accessible_name(1.5), "Voice activity, threshold 100%");
    }

    #[test]
    fn mic_band_classifies_the_three_fixed_zones() {
        assert_eq!(mic_band(0.0), Band::Low);
        assert_eq!(mic_band(MIC_QUIET_LEVEL - 0.001), Band::Low);
        assert_eq!(mic_band(MIC_QUIET_LEVEL), Band::Mid);
        assert_eq!(mic_band(0.5), Band::Mid);
        assert_eq!(mic_band(MIC_CLIP_LEVEL - 0.001), Band::Mid);
        assert_eq!(mic_band(MIC_CLIP_LEVEL), Band::High);
        assert_eq!(mic_band(1.0), Band::High);
    }

    #[test]
    fn vad_band_classifies_relative_to_a_moving_threshold() {
        let threshold = 0.5;
        assert_eq!(vad_band(0.0, threshold), Band::Low);
        assert_eq!(vad_band(threshold - VAD_BAND_MARGIN - 0.001, threshold), Band::Low);
        assert_eq!(vad_band(threshold - VAD_BAND_MARGIN, threshold), Band::Mid);
        assert_eq!(vad_band(threshold, threshold), Band::Mid);
        assert_eq!(vad_band(threshold + VAD_BAND_MARGIN - 0.001, threshold), Band::Mid);
        assert_eq!(vad_band(threshold + VAD_BAND_MARGIN, threshold), Band::High);
        assert_eq!(vad_band(1.0, threshold), Band::High);
    }

    #[test]
    fn vad_band_tracks_a_different_threshold_for_the_same_probability() {
        // The same 0.4 reading is "above" a low threshold but "below" a high one -- proves the band is
        // genuinely relative to the live threshold, not some fixed absolute cutoff.
        assert_eq!(vad_band(0.4, 0.1), Band::High);
        assert_eq!(vad_band(0.4, 0.9), Band::Low);
    }

    #[test]
    fn peak_hold_of_a_single_sample_is_that_sample() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        assert_eq!(hold.update(0.7, t0), 0.7);
    }

    #[test]
    fn peak_hold_stays_near_the_peak_immediately_after_a_lower_sample() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        hold.update(0.8, t0);
        let held = hold.update(0.1, t0 + Duration::from_millis(1));
        assert!(held > 0.79, "hold {held} decayed far too fast for 1ms elapsed");
    }

    #[test]
    fn peak_hold_decays_to_the_live_level_once_the_full_duration_has_elapsed() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        hold.update(0.8, t0);
        let held = hold.update(0.0, t0 + HOLD_DECAY);
        assert_eq!(held, 0.0, "a fully-decayed hold with a silent live level must read exactly the live level");
    }

    #[test]
    fn peak_hold_never_reads_below_the_live_level() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        hold.update(0.2, t0);
        // A late, louder sample must win outright, not be floored by a decaying-but-still-higher hold.
        let held = hold.update(0.9, t0 + Duration::from_millis(500));
        assert_eq!(held, 0.9);
    }

    #[test]
    fn peak_hold_decay_is_monotonic_between_two_untouched_intervals() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        hold.update(1.0, t0);
        let mid = hold.update(0.0, t0 + HOLD_DECAY / 4);
        let late = hold.update(0.0, t0 + HOLD_DECAY / 2);
        assert!(late < mid, "hold must keep decaying, not reset, across successive lower readings");
    }

    #[test]
    fn peak_hold_a_new_higher_peak_restarts_the_decay_clock() {
        let t0 = Instant::now();
        let mut hold = PeakHold::new(t0);
        hold.update(1.0, t0);
        // Let it decay partway...
        hold.update(0.0, t0 + HOLD_DECAY / 2);
        // ...then a fresh peak arrives: from here it should take another full HOLD_DECAY to reach 0,
        // not finish decaying on the original clock.
        let t1 = t0 + HOLD_DECAY / 2;
        hold.update(0.6, t1);
        let held = hold.update(0.0, t1 + HOLD_DECAY - Duration::from_millis(1));
        assert!(held > 0.0, "the restarted decay clock must not have finished yet");
    }
}
