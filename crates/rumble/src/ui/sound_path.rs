//! The way of the voice from the microphone to the others, at the top of "Audio processing" on the "Voice" page: a drawing for
//! each stage, and below it which filter is active, how strongly, and what it does. The drawings show the same phrase and are
//! only an illustration; the delays are measured (`audio::dsp`).
//!
//! RNNoise runs after the transmit decision, but is shown with the noise suppression, where the user sets it.

use std::fmt::Write;

use gpui::{div, prelude::*, px, relative, svg, App, ClickEvent, Hsla, Role, SharedString, Window};
use gpui_component::{h_flex, tag::Tag, v_flex, ActiveTheme, Sizable};

use crate::audio::dsp::{echo_canceller_delay_ms, NsFilter, NsLevel};
use crate::net::{TransmitMode, VoiceOptions};
use crate::ui::colors::{readable_on, NON_TEXT};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Stage {
    Microphone,
    Echo,
    #[default]
    Noise,
    Transmission,
    Gain,
}

impl Stage {
    const ALL: [Self; 5] = [Self::Microphone, Self::Echo, Self::Noise, Self::Transmission, Self::Gain];

    /// The stage that a change of the settings is about, if it is about one.
    pub fn changed(before: &VoiceOptions, after: &VoiceOptions) -> Option<Self> {
        if before.aec_enabled != after.aec_enabled {
            Some(Self::Echo)
        } else if before.noise != after.noise {
            Some(Self::Noise)
        } else if before.transmit_mode != after.transmit_mode {
            Some(Self::Transmission)
        } else if (before.agc_enabled, before.agc_max_gain_db) != (after.agc_enabled, after.agc_max_gain_db) {
            Some(Self::Gain)
        } else {
            None
        }
    }

    /// Short enough for a fifth of the page in the smallest window.
    fn label(self) -> &'static str {
        match self {
            Self::Microphone => "Microphone",
            Self::Echo => "Echo",
            Self::Noise => "Noise",
            Self::Transmission => "Transmission",
            Self::Gain => "Gain",
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Echo => "Echo cancellation",
            Self::Noise => "Noise suppression",
            Self::Gain => "Automatic gain control",
            Self::Microphone | Self::Transmission => self.label(),
        }
    }

    fn is_on(self, options: &VoiceOptions) -> bool {
        match self {
            Self::Microphone | Self::Transmission => true,
            Self::Echo => options.aec_enabled,
            Self::Noise => options.noise.filter != NsFilter::Off,
            Self::Gain => options.agc_enabled,
        }
    }

    fn delay_ms(self, options: &VoiceOptions) -> u32 {
        match self {
            Self::Echo => echo_canceller_delay_ms(options.aec_enabled),
            Self::Noise => options.noise.delay_ms(options.aec_enabled),
            Self::Microphone | Self::Transmission | Self::Gain => 0,
        }
    }

    fn description(self, options: &VoiceOptions) -> &'static str {
        match self {
            Self::Microphone => "What your microphone hears",
            Self::Echo => "Removes what your speakers play",
            Self::Noise if options.noise.filter == NsFilter::RnNoise => "Removes steady noise and lowers clicks",
            Self::Noise => "Removes steady noise",
            Self::Transmission => match options.transmit_mode {
                TransmitMode::Voice => "Sends only while you speak",
                TransmitMode::Ptt => "Sends only while you hold the key",
                TransmitMode::Continuous => "Sends everything",
            },
            Self::Gain => "Evens out your volume",
        }
    }

    /// The active choices, as tags.
    fn choices(self, options: &VoiceOptions) -> Vec<SharedString> {
        if !self.is_on(options) {
            return vec!["Off".into()];
        }
        match self {
            Self::Microphone => Vec::new(),
            Self::Echo => vec!["On".into()],
            Self::Noise => {
                let filter = if options.noise.filter == NsFilter::RnNoise { "RNNoise" } else { "Standard" };
                let strength = match options.noise.level {
                    NsLevel::Low => "Low",
                    NsLevel::Moderate => "Moderate",
                    NsLevel::High => "High",
                    NsLevel::VeryHigh => "Very high",
                };
                vec![filter.into(), strength.into()]
            }
            Self::Transmission => vec![match options.transmit_mode {
                TransmitMode::Voice => "Voice activation",
                TransmitMode::Ptt => "Push-to-talk",
                TransmitMode::Continuous => "Continuous",
            }
            .into()],
            Self::Gain => vec!["On".into(), format!("Up to {} dB", options.agc_max_gain_db).into()],
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Sound {
    Voice,
    Echo,
    Click,
    Steady,
}

/// The phrase of the drawings: two words, with an echo between them and a click during the second. The heights are parts of the
/// largest one.
const PHRASE: [(Sound, f32); 24] = {
    use Sound::{Click, Echo, Steady, Voice};
    [
        (Steady, 0.13), (Steady, 0.18), (Steady, 0.23), (Steady, 0.13),
        (Voice, 0.30), (Voice, 0.60), (Voice, 0.85), (Voice, 0.70), (Voice, 0.45), (Voice, 0.22),
        (Echo, 0.42), (Echo, 0.50), (Echo, 0.30),
        (Steady, 0.18),
        (Voice, 0.35), (Voice, 0.70), (Voice, 0.55), (Click, 0.95), (Voice, 0.62), (Voice, 0.40), (Voice, 0.20),
        (Steady, 0.13), (Steady, 0.18), (Steady, 0.23),
    ]
};

/// What a stage leaves of the phrase.
fn after(stage: Stage, options: &VoiceOptions, phrase: [(Sound, f32); 24]) -> [(Sound, f32); 24] {
    if !stage.is_on(options) {
        return phrase;
    }
    let rnnoise = options.noise.filter == NsFilter::RnNoise;
    let mut index = 0;
    phrase.map(|(sound, height)| {
        let at = index;
        index += 1;
        match (stage, sound) {
            // Behind the echo there is still the noise of the room.
            (Stage::Echo, Sound::Echo) => (Sound::Steady, 0.16),
            (Stage::Noise, Sound::Steady) if rnnoise => (sound, 0.0),
            (Stage::Noise, Sound::Steady) => {
                let left = match options.noise.level {
                    NsLevel::Low => 0.6,
                    NsLevel::Moderate => 0.38,
                    NsLevel::High => 0.2,
                    NsLevel::VeryHigh => 0.08,
                };
                (sound, height * left)
            }
            (Stage::Noise, Sound::Echo) => (sound, height * if rnnoise { 0.4 } else { 0.75 }),
            (Stage::Noise, Sound::Click) => (sound, height * if rnnoise { 0.45 } else { 0.8 }),
            (Stage::Transmission, _) => {
                let sent = match options.transmit_mode {
                    TransmitMode::Continuous => true,
                    TransmitMode::Ptt => (4..=20).contains(&at),
                    TransmitMode::Voice => (4..=22).contains(&at), // it stays open for a moment
                };
                (sound, if sent { height } else { 0.0 })
            }
            (Stage::Gain, _) => (sound, (height * 1.45_f32).min(1.0)),
            _ => (sound, height),
        }
    })
}

const WIDTH: f32 = 120.0;
const HEIGHT: f32 = 48.0;

/// The layers of a drawing, each an SVG in one colour, as gpui draws them.
#[derive(Debug, Default, PartialEq)]
struct Drawing {
    voice: String,
    /// The noise, and what the stage takes away, dashed.
    noise: String,
    /// The threshold of the voice activation, or how long the key is held.
    mark: String,
}

impl Drawing {
    fn of(stage: Stage, options: &VoiceOptions) -> Self {
        let mut before = PHRASE;
        for earlier in Stage::ALL.into_iter().take_while(|&earlier| earlier != stage) {
            before = after(earlier, options, before);
        }
        let now = after(stage, options, before);
        let mut drawing = Self::default();
        for (index, ((_, was), (sound, is))) in before.into_iter().zip(now).enumerate() {
            let layer = if sound == Sound::Voice { &mut drawing.voice } else { &mut drawing.noise };
            if is < was - 0.02 {
                bar(layer, index, was, r##"fill="none" stroke="#000" stroke-width="0.8" stroke-dasharray="2 1.6" opacity="0.8""##);
            }
            if is > was {
                bar(layer, index, is, r#"opacity="0.4""#);
            }
            bar(layer, index, is.min(was), "");
        }
        if stage == Stage::Transmission {
            drawing.mark = match options.transmit_mode {
                TransmitMode::Voice => r##"<path d="M0 12H120" stroke="#000" stroke-dasharray="4 3" opacity="0.6"/>"##.to_owned(),
                TransmitMode::Ptt => r#"<rect x="20" y="45" width="85" height="2.4" rx="1.2" opacity="0.75"/>"#.to_owned(),
                TransmitMode::Continuous => String::new(),
            };
        }
        drawing
    }
}

fn bar(layer: &mut String, index: usize, height: f32, look: &str) {
    if height < 0.01 {
        return;
    }
    let (x, half) = (index as f32 * 5.0 + 1.0, height * 21.0);
    let _ = write!(layer, r#"<rect x="{x}" y="{:.1}" width="3" height="{:.1}" rx="1.5" {look}/>"#, HEIGHT / 2.0 - half, half * 2.0);
}

/// `shapes` in one colour, over the whole of the parent.
fn layer(shapes: &str, width: f32, height: f32, color: Hsla) -> impl IntoElement {
    let file = format!(r#"<svg xmlns="http://www.w3.org/2000/svg" width="{width}" height="{height}" viewBox="0 0 {width} {height}">{shapes}</svg>"#);
    svg().data(file.as_bytes()).absolute().size_full().text_color(color)
}

/// The strip of the stages with the details of `selected`.
pub fn sound_path(options: &VoiceOptions, selected: Stage, on_select: impl Fn(Stage, &mut Window, &mut App) + Clone + 'static, cx: &App) -> impl IntoElement {
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let voice = readable_on(theme.chart_2, theme.sidebar, NON_TEXT);

    let stages = Stage::ALL.into_iter().map(|stage| {
        let is_on = stage.is_on(options);
        let delay = stage.delay_ms(options);
        let below = match (is_on, delay) {
            (false, _) => "Off".to_owned(),
            (true, 0) => String::new(),
            (true, delay) => format!("{delay} ms"),
        };
        let drawing = Drawing::of(stage, options);
        let on_select = on_select.clone();
        v_flex()
            .id(stage.label())
            .debug_selector(move || format!("sound-path-{}", stage.label()))
            .role(Role::Button)
            .aria_label(if below.is_empty() { stage.name().to_owned() } else { format!("{}, {below}", stage.name()) })
            .tab_index(0)
            .flex_1()
            .min_w_0()
            .items_center()
            .cursor_pointer()
            .rounded(theme.radius)
            .focus_visible(|this| this.bg(theme.accent))
            .on_click(move |_: &ClickEvent, window, cx| on_select(stage, window, cx))
            .child(
                h_flex()
                    .relative()
                    .w_full()
                    .justify_center()
                    .p_1()
                    .rounded(theme.radius)
                    .border_1()
                    .border_color(if stage == selected { theme.foreground } else { theme.border })
                    .bg(theme.sidebar)
                    // The line from the stage before, over the gap and the two borders.
                    .when(stage != Stage::Microphone, |this| this.child(div().absolute().left(px(-9.)).top(relative(0.5)).w_2().h(px(1.)).bg(muted)))
                    .child(
                        div()
                            .relative()
                            .w_full()
                            .max_w(px(WIDTH))
                            .aspect_ratio(WIDTH / HEIGHT)
                            .when(!is_on, |this| this.opacity(0.4))
                            .child(layer(&drawing.voice, WIDTH, HEIGHT, voice))
                            .child(layer(&drawing.noise, WIDTH, HEIGHT, muted))
                            .child(layer(&drawing.mark, WIDTH, HEIGHT, theme.foreground)),
                    ),
            )
            .child(div().mt_1().text_xs().whitespace_nowrap().when(!is_on, |this| this.text_color(muted)).child(stage.label()))
            .child(div().h_4().text_xs().text_color(muted).child(below))
    });

    let sample = |shapes: &str, color| div().relative().w(px(5.)).h(px(12.)).child(layer(shapes, 5., 12., color));
    let legend = [
        (sample(r#"<rect x="1" y="1" width="3" height="10" rx="1.5"/>"#, voice), "Voice"),
        (sample(r#"<rect x="1" y="1" width="3" height="10" rx="1.5"/>"#, muted), "Noise"),
        (sample(r##"<rect x="1" y="1" width="3" height="10" rx="1.5" fill="none" stroke="#000" stroke-width="0.8" stroke-dasharray="2 1.6"/>"##, muted), "Removed"),
    ];
    let total: u32 = Stage::ALL.into_iter().map(|stage| stage.delay_ms(options)).sum();

    v_flex()
        .w_full()
        .gap_2()
        .child(h_flex().w_full().items_start().gap_2().children(stages))
        .child(
            v_flex()
                .child(
                    h_flex()
                        .flex_wrap()
                        .gap_2()
                        .child(div().text_sm().child(selected.name()))
                        .children(selected.choices(options).into_iter().map(|choice| Tag::secondary().small().child(choice))),
                )
                .child(div().text_sm().text_color(muted).child(selected.description(options))),
        )
        .child(
            h_flex()
                .flex_wrap()
                .justify_between()
                .gap_2()
                .text_xs()
                .child(h_flex().gap_3().text_color(muted).children(legend.map(|(sample, text)| h_flex().gap_1().child(sample).child(text))))
                .child(if total == 0 { "The filters add no delay".to_owned() } else { format!("Total delay of the filters: {total} ms") }),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::dsp::NoiseOptions;

    fn options(filter: NsFilter, level: NsLevel) -> VoiceOptions {
        VoiceOptions { noise: NoiseOptions { filter, level }, ..Default::default() }
    }

    #[test]
    fn a_stage_that_is_off_changes_nothing_and_says_so() {
        let options = VoiceOptions { aec_enabled: false, agc_enabled: false, ..options(NsFilter::Off, NsLevel::High) };
        for stage in [Stage::Echo, Stage::Noise, Stage::Gain] {
            assert_eq!(after(stage, &options, PHRASE), PHRASE, "{stage:?}");
            assert_eq!(stage.choices(&options), ["Off"], "{stage:?}");
            assert_eq!(stage.delay_ms(&options), 0, "{stage:?}");
        }
        assert_eq!(Drawing::of(Stage::Noise, &options), Drawing::of(Stage::Microphone, &options));
    }

    #[test]
    fn the_drawing_follows_the_filter_and_its_strength() {
        let noise_left = |filter, level| after(Stage::Noise, &options(filter, level), PHRASE).iter().filter(|(sound, _)| *sound != Sound::Voice).map(|(_, height)| height).sum::<f32>();
        let levels = [NsLevel::Low, NsLevel::Moderate, NsLevel::High, NsLevel::VeryHigh].map(|level| noise_left(NsFilter::Standard, level));
        assert!(levels.is_sorted_by(|weaker, stronger| weaker > stronger), "{levels:?}");
        assert!(noise_left(NsFilter::RnNoise, NsLevel::Low) < levels[3]);
        assert_eq!(Stage::Noise.choices(&options(NsFilter::RnNoise, NsLevel::VeryHigh)), ["RNNoise", "Very high"]);
    }

    #[test]
    fn a_changed_setting_leads_to_its_stage() {
        let before = VoiceOptions::default();
        assert_eq!(Stage::changed(&before, &before), None);
        assert_eq!(Stage::changed(&before, &VoiceOptions { vad_threshold: 0.9, ..before }), None);
        assert_eq!(Stage::changed(&before, &VoiceOptions { aec_enabled: !before.aec_enabled, ..before }), Some(Stage::Echo));
        assert_eq!(Stage::changed(&before, &VoiceOptions { noise: NoiseOptions { filter: NsFilter::Off, ..before.noise }, ..before }), Some(Stage::Noise));
        assert_eq!(Stage::changed(&before, &VoiceOptions { transmit_mode: TransmitMode::Voice, ..before }), Some(Stage::Transmission));
        assert_eq!(Stage::changed(&before, &VoiceOptions { agc_max_gain_db: 3.0, ..before }), Some(Stage::Gain));
    }
}
