//! Contrast-checked colours derived from the active theme (STEP 9.5, review F08-F12).
//!
//! The theme tokens are made to be backgrounds (`success`, `danger`, `warning` fill buttons and badges)
//! or to sit on one particular surface (`muted_foreground` on `background`). Used as text on another
//! surface they often fall below WCAG's minimums: `danger` text is 3.76:1 on white in the default light
//! theme, `success` 2.28:1, a hash-generated user name as low as 2.87:1. Instead of hard-coding darker
//! shades (which would break the bundled and user themes), every such colour is derived here from the
//! theme token and the surface it is drawn on: [`readable_on`] keeps the token's hue and moves it toward
//! black or white only as far as needed to reach the ratio.
//!
//! All functions are plain colour maths on `gpui::Hsla`, tested without gpui; a gpui test sweeps every
//! bundled theme (`theme_sweep` below).

use gpui::{App, Hsla, Rgba};
use gpui_component::ActiveTheme;

use crate::chat::model::Rgb;

/// WCAG 2.x minimum for normal text (1.4.3).
pub const TEXT: f32 = 4.5;
/// WCAG 2.x minimum for user-interface components and graphical objects (1.4.11).
pub const NON_TEXT: f32 = 3.0;
/// For the text of messages: so much that a selection behind it can be [`DISTINCT_SURFACE`] and leave it readable, with some room for the
/// steps of [`selection`].
pub const SELECTABLE_TEXT: f32 = TEXT * DISTINCT_SURFACE + 0.3;
/// How far apart your own chat bubble and other people's must be. WCAG has no rule for this (alignment
/// and the name already tell them apart); 1.3:1 is visibly a different shade in every bundled theme.
pub const DISTINCT_SURFACE: f32 = 1.3;

/// Relative luminance (WCAG 2.x), alpha ignored: flatten translucent colours with [`over`] first.
pub fn relative_luminance(color: Hsla) -> f32 {
    fn channel(c: f32) -> f32 {
        if c <= 0.03928 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
    }
    let rgb = color.to_rgb();
    0.2126 * channel(rgb.r) + 0.7152 * channel(rgb.g) + 0.0722 * channel(rgb.b)
}

/// WCAG contrast ratio between two opaque colours, from 1.0 to 21.0.
pub fn contrast_ratio(a: Hsla, b: Hsla) -> f32 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// Linear mix in sRGB: `t = 0.0` is `a`, `t = 1.0` is `b`. Result is opaque if both are.
pub fn mix(a: Hsla, b: Hsla, t: f32) -> Hsla {
    let t = t.clamp(0.0, 1.0);
    let (a, b) = (a.to_rgb(), b.to_rgb());
    Hsla::from(Rgba {
        r: a.r + (b.r - a.r) * t,
        g: a.g + (b.g - a.g) * t,
        b: a.b + (b.b - a.b) * t,
        a: a.a + (b.a - a.a) * t,
    })
}

/// `fg` composited over an opaque `bg` (what the eye sees when `fg` is translucent).
pub fn over(fg: Hsla, bg: Hsla) -> Hsla {
    let alpha = fg.a.clamp(0.0, 1.0);
    if alpha >= 1.0 {
        return fg;
    }
    let flattened = mix(bg, Hsla { a: 1.0, ..fg }, alpha);
    Hsla { a: 1.0, ..flattened }
}

fn black() -> Hsla {
    gpui::hsla(0.0, 0.0, 0.0, 1.0)
}

fn white() -> Hsla {
    gpui::hsla(0.0, 0.0, 1.0, 1.0)
}

/// `fg`, moved toward black or white (whichever contrasts more with the surfaces) just far enough to
/// reach `min` against every surface in `bgs`. Keeps the hue, so `success` stays green and a user's
/// name keeps its colour. Falls back to plain black or white when no shade of the hue gets there.
pub fn readable_on_all(fg: Hsla, bgs: &[Hsla], min: f32) -> Hsla {
    let Some(&first) = bgs.first() else { return fg };
    let fg = over(fg, first);
    let passes = |c: Hsla| bgs.iter().all(|&bg| contrast_ratio(c, bg) >= min);
    if passes(fg) {
        return fg;
    }
    let worst_against = |c: Hsla| bgs.iter().map(|&bg| contrast_ratio(c, bg)).fold(f32::INFINITY, f32::min);
    let extreme = if worst_against(black()) >= worst_against(white()) { black() } else { white() };
    // A linear scan, not a bisection: when `fg` starts on the other side of the surface's luminance the
    // contrast first falls and then rises along the way, so it isn't monotonic. 50 steps of 2% are fine
    // for a handful of colours per render.
    (1..=50).map(|step| mix(fg, extreme, step as f32 / 50.0)).find(|&c| passes(c)).unwrap_or(extreme)
}

/// [`readable_on_all`] for a single surface.
pub fn readable_on(fg: Hsla, bg: Hsla, min: f32) -> Hsla {
    readable_on_all(fg, &[bg], min)
}

/// A text colour someone chose for their own theme, made readable on `background`. Nobody can hide a text by writing it in
/// the colour of what is behind it.
pub fn chosen_text(color: Rgb, background: Hsla) -> Hsla {
    readable_on(gpui::rgb(u32::from_be_bytes([0, color.r, color.g, color.b])).into(), background, TEXT)
}

/// A surface for your own chat bubbles (F09): `base` (other people's bubble) mixed toward `toward` (the
/// theme's `primary`) until the two are at least [`DISTINCT_SURFACE`] apart. In the default themes
/// `accent` and `muted` are the same colour, so the old own-bubble token was indistinguishable.
pub fn distinct_surface(base: Hsla, toward: Hsla) -> Hsla {
    let base = Hsla { a: 1.0, ..base };
    let toward = over(toward, base);
    let target = if contrast_ratio(toward, base) >= DISTINCT_SURFACE {
        toward
    } else if relative_luminance(base) > 0.18 {
        black()
    } else {
        white()
    };
    (1..=50)
        .map(|step| mix(base, target, step as f32 / 50.0))
        .find(|&c| contrast_ratio(c, base) >= DISTINCT_SURFACE)
        .unwrap_or(target)
}

/// What stands behind selected text on `surface`: the theme's `selection`, changed as far as needed for `text` to be readable
/// on it and for it to be seen at all.
pub fn selection(selection: Hsla, surface: Hsla, text: Hsla) -> Hsla {
    let selection = over(selection, surface);
    // Away from the text there is always room if there is none toward it.
    let away = if relative_luminance(text) > relative_luminance(surface) { black() } else { white() };
    let steps = |from, to| (0..=100).map(move |step| mix(from, to, step as f32 / 100.0));
    let candidates = steps(selection, surface).chain([distinct_surface(surface, selection)]).chain(steps(selection, away));
    // There is one if the text is `SELECTABLE_TEXT` on the surface.
    candidates.chain(steps(surface, text)).find(|&color| contrast_ratio(color, surface) >= DISTINCT_SURFACE && contrast_ratio(color, text) >= TEXT).unwrap_or(selection)
}

/// The backgrounds of the chat bubbles, each visibly different from the two others.
pub struct Bubbles {
    pub other: Hsla,
    pub own: Hsla,
    /// A private message, sent or received.
    pub private: Hsla,
}

impl Bubbles {
    pub fn new(theme: &gpui_component::Theme) -> Self {
        let other = over(theme.muted, theme.background);
        let own = distinct_surface(other, theme.primary);
        // One step further, toward a colour of its own.
        Self { other, own, private: distinct_surface(own, theme.info) }
    }
}

/// A user name colour (F11): a stable hue from the name, readable (at least [`TEXT`]) on `bubble`.
pub fn username_color(name: &str, bubble: Hsla, is_dark: bool) -> Hsla {
    // FNV-1a over the raw bytes: simple, stable across runs and platforms (a cosmetic hash).
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in name.as_bytes() {
        hash ^= *byte as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let hue = (hash % 360) as f32 / 360.0;
    let (saturation, lightness) = if is_dark { (0.65, 0.68) } else { (0.55, 0.38) };
    readable_on(gpui::hsla(hue, saturation, lightness, 1.0), bubble, TEXT)
}

/// Status text (F12): a theme's `danger`, `success` or `warning` token used as text on the window
/// `background`, darkened or lightened to at least [`TEXT`].
pub fn status_text(token: Hsla, cx: &App) -> Hsla {
    readable_on(token, cx.theme().background, TEXT)
}

/// The same for text drawn on a surface other than the window background.
pub fn status_text_on(token: Hsla, surface: Hsla, cx: &App) -> Hsla {
    readable_on(token, over(surface, cx.theme().background), TEXT)
}

/// A status icon (an alert triangle, ...) on the window background: at least [`NON_TEXT`].
pub fn status_icon(token: Hsla, cx: &App) -> Hsla {
    readable_on(token, cx.theme().background, NON_TEXT)
}

/// The ring around a talking user's avatar (F08): the theme's `success` at least [`NON_TEXT`] against
/// every surface the avatar sits on (the roster sidebar, a selected or hovered row, the Talking UI's
/// background). It is not the only cue: the name is bold and the row's accessible name says "talking".
pub fn talking_ring(cx: &App) -> Hsla {
    readable_on_all(cx.theme().success, &roster_row_surfaces(cx), NON_TEXT)
}

/// The mark of a recording, on a roster row or in the title bar.
pub fn recording(cx: &App) -> Hsla {
    readable_on_all(cx.theme().danger, &roster_row_surfaces(cx), NON_TEXT)
}

/// Every surface a roster row's content sits on: the sidebar, a selected or hovered row, and the window
/// background (the Talking UI).
fn roster_row_surfaces(cx: &App) -> [Hsla; 5] {
    let theme = cx.theme();
    let sidebar = over(theme.sidebar, theme.background);
    [sidebar, over(theme.list_active, sidebar), over(theme.accent, sidebar), over(theme.list_hover, sidebar), theme.background]
}

/// How strongly the voice transport icon on the own roster row stands out (WP-R02 part 2, R-D2 as amended
/// on 2026-12-06: the icon is shown only while voice goes through TCP, so there is no tone for UDP).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransportIconTone {
    /// Voice on the TCP fallback because UDP does not work: the theme's `warning`.
    Warning,
    /// Voice through TCP because the user chose Force TCP: the theme's `foreground`.
    Normal,
}

/// The voice transport icon's colour: the tone's theme token at least [`NON_TEXT`] against every roster
/// row surface (a graphical object, WCAG 1.4.11). The tooltip and the row's accessible name carry the
/// same information in words.
pub fn transport_icon(tone: TransportIconTone, cx: &App) -> Hsla {
    let theme = cx.theme();
    let token = match tone {
        TransportIconTone::Warning => theme.warning,
        TransportIconTone::Normal => theme.foreground,
    };
    readable_on_all(token, &roster_row_surfaces(cx), NON_TEXT)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(value: u32) -> Hsla {
        gpui::rgb(value).into()
    }

    #[test]
    fn contrast_ratio_matches_the_wcag_reference_values() {
        assert!((contrast_ratio(black(), white()) - 21.0).abs() < 0.01);
        assert!((contrast_ratio(hex(0x777777), white()) - 4.48).abs() < 0.02);
        // The review's measurements (section 4.1): default light `danger` and `success` as text on white.
        assert!((contrast_ratio(hex(0xef4444), white()) - 3.76).abs() < 0.02);
        assert!((contrast_ratio(hex(0x22c55e), white()) - 2.28).abs() < 0.02);
    }

    #[test]
    fn readable_on_keeps_a_passing_colour_and_darkens_or_lightens_a_failing_one() {
        let passing = hex(0x0a0a0a);
        assert_eq!(readable_on(passing, white(), TEXT).to_rgb(), passing.to_rgb());

        let danger = readable_on(hex(0xef4444), white(), TEXT);
        assert!(contrast_ratio(danger, white()) >= TEXT);
        assert!(danger.l < hex(0xef4444).l, "darkened on a light surface");
        assert!((danger.h - hex(0xef4444).h).abs() < 0.02, "hue kept");

        let blue_on_dark = readable_on(hex(0x1d4ed8), hex(0x262626), TEXT);
        assert!(contrast_ratio(blue_on_dark, hex(0x262626)) >= TEXT);
        assert!(blue_on_dark.l > hex(0x1d4ed8).l, "lightened on a dark surface");
    }

    #[test]
    fn readable_on_all_satisfies_every_surface() {
        let ring = readable_on_all(hex(0x22c55e), &[hex(0xfafafa), hex(0xf5f5f5), white()], NON_TEXT);
        for bg in [hex(0xfafafa), hex(0xf5f5f5), white()] {
            assert!(contrast_ratio(ring, bg) >= NON_TEXT);
        }
    }

    #[test]
    fn a_translucent_colour_is_judged_as_drawn() {
        let tint = over(hex(0xef4444).opacity(0.08), white());
        assert!(contrast_ratio(tint, white()) < 1.2, "an 8% tint is close to its surface");
        assert!(contrast_ratio(readable_on(hex(0xef4444), tint, TEXT), tint) >= TEXT);
    }

    #[test]
    fn own_bubbles_differ_from_other_bubbles_in_both_default_themes() {
        // Default light: muted #f5f5f5, primary #171717. Default dark: muted #262626, primary #fafafa.
        for (muted, primary) in [(0xf5f5f5, 0x171717), (0x262626, 0xfafafa)] {
            let own = distinct_surface(hex(muted), hex(primary));
            let ratio = contrast_ratio(own, hex(muted));
            assert!((DISTINCT_SURFACE..2.0).contains(&ratio), "{ratio} for muted {muted:06x}");
        }
        // Even when `primary` is no different from the base, the own bubble still stands apart.
        assert!(contrast_ratio(distinct_surface(hex(0xf5f5f5), hex(0xf5f5f5)), hex(0xf5f5f5)) >= DISTINCT_SURFACE);
    }

    #[test]
    fn every_username_hue_reaches_text_contrast_on_both_default_bubbles() {
        for (bubble, is_dark) in [(hex(0xf5f5f5), false), (hex(0x262626), true)] {
            for n in 0..2000 {
                let color = username_color(&format!("user{n}"), bubble, is_dark);
                assert!(contrast_ratio(color, bubble) >= TEXT, "user{n}: {:.2}", contrast_ratio(color, bubble));
            }
        }
        // Stable: the same name always gets the same colour.
        assert_eq!(username_color("alice", hex(0xf5f5f5), false), username_color("alice", hex(0xf5f5f5), false));
    }

    /// Every bundled theme (and the two built-in defaults), with the colours derived the way the chat,
    /// roster, Talking UI and status lines derive them: the review measured the raw tokens failing in
    /// most of these (section 4.2); after the clamp none may fail.
    #[gpui::test]
    fn every_bundled_theme_meets_the_minimums(cx: &mut gpui::TestAppContext) {
        use gpui_component::theme::{Theme, ThemeRegistry};
        cx.update(|cx| {
            gpui_component::init(cx);
            let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/themes");
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let content = std::fs::read_to_string(entry.path()).unwrap();
                ThemeRegistry::global_mut(cx).load_themes_from_str(&content).unwrap();
            }
            let configs: Vec<_> = ThemeRegistry::global(cx).themes().values().cloned().collect();
            assert!(configs.len() > 30, "bundled themes loaded: {}", configs.len());
            for config in configs {
                Theme::global_mut(cx).apply_config(&config);
                let theme = cx.theme().clone();
                let name = &config.name;
                let background = theme.background;
                let Bubbles { other, own, private } = Bubbles::new(&theme);
                for (one, another) in [(own, other), (private, own), (private, other)] {
                    assert!(contrast_ratio(one, another) >= DISTINCT_SURFACE, "{name}: bubbles {:.2}", contrast_ratio(one, another));
                }
                for bubble in [own, other, private] {
                    for token in [theme.foreground, theme.muted_foreground, theme.link] {
                        let c = readable_on(token, bubble, TEXT);
                        assert!(contrast_ratio(c, bubble) >= TEXT, "{name}: text on bubble {:.2}", contrast_ratio(c, bubble));
                    }
                }
                for surface in [background, own, other, private, distinct_surface(background, theme.secondary)] {
                    let text = readable_on(theme.foreground, surface, SELECTABLE_TEXT);
                    let selected = selection(theme.selection, surface, text);
                    let (seen, read) = (contrast_ratio(selected, surface), contrast_ratio(selected, text));
                    assert!(seen >= DISTINCT_SURFACE && read >= TEXT, "{name}: selection {seen:.2}, text on it {read:.2}");
                }
                for n in 0..360 {
                    let c = username_color(&format!("u{n}"), other, theme.is_dark());
                    assert!(contrast_ratio(c, other) >= TEXT, "{name}: user name u{n}");
                }
                for token in [theme.danger, theme.success, theme.warning] {
                    assert!(contrast_ratio(status_text(token, cx), background) >= TEXT, "{name}: status text");
                }
                let ring = talking_ring(cx);
                assert!(contrast_ratio(ring, over(theme.sidebar, background)) >= NON_TEXT, "{name}: talking ring");
                for tone in [TransportIconTone::Warning, TransportIconTone::Normal] {
                    let icon = transport_icon(tone, cx);
                    for surface in roster_row_surfaces(cx) {
                        assert!(contrast_ratio(icon, surface) >= NON_TEXT, "{name}: transport icon {tone:?}");
                    }
                }
            }
        });
    }
}
