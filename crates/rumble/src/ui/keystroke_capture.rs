//! Reusable "press a key, see it recorded" capture widget for key-combo settings — built to replace
//! the Voice page's former plain-text "Push-to-talk key" `Input` field (STEP 7.1/7.2: a typed key name
//! is error-prone — typos, no discoverability of valid names, no way to express modifiers at all).
//! Reusable beyond push-to-talk: the planned Shortcuts settings page drops one `KeystrokeCapture` entity
//! per bindable action.
//!
//! Technique (read for reference, not vendored): Zed's own
//! `crates/keymap_editor/src/ui_components/keystroke_input.rs` — `cx.intercept_keystrokes` while a
//! focus handle is focused, reading `Keystroke.modifiers` off the final key event rather than tracking
//! live modifier-only state (`Window::on_modifiers_changed`). That widget records a *sequence* of up to
//! three keystrokes for multi-chord action bindings; `rumble` only ever needs one key + modifiers, so
//! this is a from-scratch, much smaller implementation, not a port.
//!
//! **Not unit-testable**: recording relies on `App::intercept_keystrokes`/focus, both real-window
//! concepts this project's own testing guidelines (PLAN.md) exempt from unit-test coverage the same way
//! as any other `gpui` rendering/focus code. `format_combo`, the one piece of pure logic here, is tested
//! below.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, App, Context, FocusHandle, Focusable, IntoElement, Keystroke, Render, SharedString, Styled, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::{h_flex, ActiveTheme, Sizable};

use crate::global_shortcuts;
use crate::state::KeyCombo;

/// Callback fired once, with the newly captured combo, the instant a non-Escape key lands, or with an empty
/// combo (`KeyCombo::default()`) when the user selects Clear (F27, STEP 9.8). Takes
/// `&mut Window` too (STEP 9) — the Shortcuts page's conflict-reassignment flow needs it to open an
/// `AlertDialog` confirmation from inside this callback.
type OnChange = Rc<dyn Fn(KeyCombo, &mut Window, &mut App)>;

/// Live "press a key" capture widget bound to a single [`KeyCombo`]. Owns its own focus handle and
/// intercept subscription; the value getter/setter live entirely in `on_change` (called once, with the
/// newly captured combo, the instant a non-Escape key lands) — there is no external re-sync after
/// construction, matching every other STEP 7.1 settings field's "single source of truth" shape (nothing
/// else on the Voice page currently changes `ptt_key` behind this widget's back).
pub struct KeystrokeCapture {
    focus_handle: FocusHandle,
    value: KeyCombo,
    /// Saved when recording starts, restored if the user cancels (Escape, or clicking/tabbing away
    /// mid-recording) — `None` whenever not currently recording.
    before_recording: Option<KeyCombo>,
    /// `Some` only while actively recording — its mere presence *is* the recording flag, dropping it
    /// both stops listening and marks "idle" for `render`.
    intercept_subscription: Option<Subscription>,
    /// Keys that work in every program would not reach this widget.
    pause: Option<global_shortcuts::Pause>,
    /// Registered once at construction (not per recording session): fires whenever focus leaves this
    /// widget for any reason, and safely no-ops via `cancel_recording`'s own recording check when not
    /// currently recording. Without this, clicking away from the widget mid-recording (rather than
    /// pressing Escape or a bindable key) would leave `intercept_subscription` alive forever, silently
    /// hijacking every future keystroke app-wide — including in the main window.
    _blur_subscription: Subscription,
    on_change: OnChange,
}

impl KeystrokeCapture {
    pub fn new(initial: KeyCombo, on_change: impl Fn(KeyCombo, &mut Window, &mut App) + 'static, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let blur_subscription = cx.on_focus_out(&focus_handle, window, |this: &mut Self, _event, _window, cx| {
            this.cancel_recording(cx);
        });
        Self {
            focus_handle,
            value: initial,
            before_recording: None,
            intercept_subscription: None,
            pause: None,
            _blur_subscription: blur_subscription,
            on_change: Rc::new(on_change),
        }
    }

    fn is_recording(&self) -> bool {
        self.intercept_subscription.is_some()
    }

    fn start_recording(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_recording() {
            return;
        }
        window.focus(&self.focus_handle, cx);
        self.before_recording = Some(self.value.clone());
        let listener = cx.listener(|this, event: &gpui::KeystrokeEvent, window, cx| {
            this.handle_keystroke(&event.keystroke, window, cx);
        });
        self.intercept_subscription = Some(cx.intercept_keystrokes(listener));
        self.pause = global_shortcuts::pause(cx);
        cx.notify();
    }

    /// Escape, or focus leaving the widget mid-recording: reverts to whatever the value was before
    /// `start_recording`, then stops listening.
    fn cancel_recording(&mut self, cx: &mut Context<Self>) {
        if !self.is_recording() {
            return;
        }
        if let Some(previous) = self.before_recording.take() {
            self.value = previous;
        }
        self.intercept_subscription = None;
        self.pause = None;
        cx.notify();
    }

    fn handle_keystroke(&mut self, keystroke: &Keystroke, window: &mut Window, cx: &mut Context<Self>) {
        // Intercepted app-wide (`App::intercept_keystrokes` isn't scoped to a focus target) — every
        // other consumer must keep working normally, so this always swallows the event that's actually
        // ours to swallow (`stop_propagation`) and otherwise leaves everything alone.
        cx.stop_propagation();

        if keystroke.key.eq_ignore_ascii_case("escape") {
            self.cancel_recording(cx);
            return;
        }

        let combo = KeyCombo { key: keystroke.key.to_lowercase(), modifiers: keystroke.modifiers };
        self.value = combo.clone();
        self.before_recording = None;
        self.intercept_subscription = None;
        (self.on_change)(combo, window, cx);
        self.pause = None;
        cx.notify();
    }

    /// F27 (STEP 9.8): the Clear button. Unsets the binding ("Not set") and reports the empty combo through
    /// `on_change`, which the Shortcuts page reads as "unbind this action".
    fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_recording() || self.value.key.is_empty() {
            return;
        }
        self.value = KeyCombo::default();
        (self.on_change)(KeyCombo::default(), window, cx);
        cx.notify();
    }

    /// STEP 9: lets an external caller override the displayed value without going through a real
    /// capture — used by the Shortcuts page to revert a row after the user cancels a conflict
    /// reassignment (nothing was persisted, so this just redraws the pre-capture value) and to refresh
    /// the "loser" row after a *different* row's reassignment took its binding away.
    pub(crate) fn set_value(&mut self, combo: KeyCombo, cx: &mut Context<Self>) {
        self.value = combo;
        cx.notify();
    }
}

impl Focusable for KeystrokeCapture {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for KeystrokeCapture {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let recording = self.is_recording();
        let label: SharedString = if recording { "Press a key... (Esc to cancel)".into() } else { format_combo(&self.value) };

        h_flex()
            .id("keystroke-capture")
            .track_focus(&self.focus_handle)
            .gap_2()
            .items_center()
            .child(
                div()
                    .min_w(px(160.0))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .border_1()
                    .text_sm()
                    .map(|el| {
                        if recording {
                            {
                            // STEP 9.5 (F12): `danger` as text on its own 8% tint was 3.39:1 in the light theme.
                            let tint = cx.theme().danger.opacity(0.08);
                            let text = crate::ui::colors::status_text_on(cx.theme().danger, tint, cx);
                            el.border_color(cx.theme().danger).bg(tint).text_color(text)
                        }
                        } else {
                            el.border_color(cx.theme().border).bg(cx.theme().muted)
                        }
                    })
                    .child(label),
            )
            .child(if recording {
                Button::new("keystroke-capture-cancel").small().warning().label("Cancel").on_click(cx.listener(|this, _, _window, cx| {
                    this.cancel_recording(cx);
                }))
            } else {
                Button::new("keystroke-capture-record").small().label("Record").on_click(cx.listener(|this, _, window, cx| {
                    this.start_recording(window, cx);
                }))
            })
            // F27 (STEP 9.8, review: "Not set" could not be restored): only while a key is set and nothing is
            // being recorded.
            .when(!recording && !self.value.key.is_empty(), |row| {
                row.child(Button::new("keystroke-capture-clear").small().ghost().label("Clear").on_click(cx.listener(|this, _, window, cx| {
                    this.clear(window, cx);
                })))
            })
    }
}

/// Human-readable rendering of a combo, e.g. `KeyCombo { key: "f8", modifiers: { control: true, shift:
/// true, .. } }` -> `"Ctrl+Shift+F8"` — modifier order matches the common convention (Ctrl, Alt, Shift,
/// platform key, Fn) most keybinding UIs use. An empty key (nothing captured yet) reads as "Not set"
/// rather than a blank field, so the settings page never looks broken before the first recording.
pub(crate) fn format_combo(combo: &KeyCombo) -> SharedString {
    if combo.key.is_empty() {
        return "Not set".into();
    }

    let mut parts = Vec::new();
    if combo.modifiers.control {
        parts.push("Ctrl".to_string());
    }
    if combo.modifiers.alt {
        parts.push("Alt".to_string());
    }
    if combo.modifiers.shift {
        parts.push("Shift".to_string());
    }
    if combo.modifiers.platform {
        parts.push(platform_modifier_label().to_string());
    }
    if combo.modifiers.function {
        parts.push("Fn".to_string());
    }
    parts.push(capitalize_key(&combo.key));
    parts.join("+").into()
}

/// The label for `Modifiers.platform` — "Cmd" on macOS (where it's the command key), "Super" elsewhere
/// on Unix-likes (the usual X11/Wayland convention for the OS-logo key), "Win" on Windows. `gpui`
/// itself uses the equivalent per-platform naming for its own keybinding display.
#[cfg(target_os = "macos")]
fn platform_modifier_label() -> &'static str {
    "Cmd"
}

#[cfg(target_os = "windows")]
fn platform_modifier_label() -> &'static str {
    "Win"
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn platform_modifier_label() -> &'static str {
    "Super"
}

/// Upper-cases only the first character, leaving the rest of the key name as `gpui` reports it — turns
/// `"f8"` into `"F8"` and `"escape"` into `"Escape"` without mangling symbol keys like `"-"` or `"["`
/// (no alphabetic first character to upper-case, so they pass through unchanged).
fn capitalize_key(key: &str) -> String {
    let mut chars = key.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Modifiers;

    /// F27 (STEP 9.8): Clear unsets the binding and reports an empty combo once; on an unset row it does nothing.
    #[gpui::test]
    async fn clear_unsets_the_binding_and_reports_an_empty_combo(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let reported: Rc<std::cell::RefCell<Vec<KeyCombo>>> = Rc::default();
        let holder: Rc<std::cell::RefCell<Option<gpui::Entity<KeystrokeCapture>>>> = Rc::default();
        let (_root, cx) = {
            let reported = reported.clone();
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let reported = reported.clone();
                let capture =
                    cx.new(|cx| KeystrokeCapture::new(KeyCombo::bare("f9"), move |combo, _, _| reported.borrow_mut().push(combo), window, cx));
                *holder.borrow_mut() = Some(capture.clone());
                gpui_component::Root::new(capture, window, cx)
            })
        };
        let capture = holder.borrow_mut().take().unwrap();
        capture.update_in(cx, |capture, window, cx| capture.clear(window, cx));
        capture.update(cx, |capture, _| assert_eq!(capture.value, KeyCombo::default()));
        assert_eq!(*reported.borrow(), vec![KeyCombo::default()]);

        capture.update_in(cx, |capture, window, cx| capture.clear(window, cx));
        assert_eq!(reported.borrow().len(), 1, "clearing an unset row reports nothing");
    }

    #[test]
    fn an_unset_combo_reads_as_not_set() {
        assert_eq!(format_combo(&KeyCombo::default()), "Not set");
    }

    #[test]
    fn a_bare_key_has_no_modifier_prefix() {
        assert_eq!(format_combo(&KeyCombo::bare("f8")), "F8");
    }

    #[test]
    fn modifiers_render_in_a_fixed_order() {
        let combo = KeyCombo {
            key: "f8".to_string(),
            modifiers: Modifiers { shift: true, control: true, alt: true, ..Default::default() },
        };
        assert_eq!(format_combo(&combo), "Ctrl+Alt+Shift+F8");
    }

    #[test]
    fn a_single_letter_key_is_upper_cased() {
        assert_eq!(format_combo(&KeyCombo::bare("a")), "A");
    }

    #[test]
    fn a_symbol_key_passes_through_unchanged() {
        let combo = KeyCombo { key: "-".to_string(), modifiers: Modifiers { control: true, ..Default::default() } };
        assert_eq!(format_combo(&combo), "Ctrl+-");
    }

    #[test]
    fn the_platform_modifier_gets_its_own_label() {
        let combo = KeyCombo { key: "p".to_string(), modifiers: Modifiers { platform: true, ..Default::default() } };
        let rendered = format_combo(&combo);
        assert!(rendered.ends_with("+P"));
        assert!(rendered == "Cmd+P" || rendered == "Super+P" || rendered == "Win+P");
    }
}
