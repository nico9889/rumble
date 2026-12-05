//! Forced first-run audio setup wizard (STEP 7.2), mirroring the original client's own trigger
//! (READ-ONLY reference, `mumble/src/mumble/main.cpp:844-849`):
//!
//! ```cpp
//! if (!Global::get().s.audioWizardShown) {
//!     auto wizard = std::make_unique<AudioWizard>(Global::get().mw);
//!     wizard->exec();
//!     Global::get().s.audioWizardShown = true;
//! }
//! ```
//!
//! `wizard->exec()` runs *after* `MainWindow` is already constructed and shown (`main.cpp:789-791`) and
//! blocks modally on top of it — `open_forced` (this module's one entry point, called from `main.rs`
//! right after the main window opens) mirrors that ordering. `audioWizardShown` is set to `true`
//! unconditionally once `exec()` returns, regardless of whether the dialog was accepted or cancelled —
//! this module's [`open_forced`] reproduces that via a single `cx.on_window_closed` hook covering every
//! way the window can go away (Finish, the native close button, …), not a per-button call.
//!
//! **Deliberately separate from identity/certificate provisioning**: STEP 7.1 already made that silent
//! and automatic (`main::ensure_default_identity`, mirroring the original's own silent
//! `CertWizard::generateNewCert()` fallback) — no wizard UI for it, and this module doesn't touch it.
//! Only audio setup gets a forced wizard here, matching this project's own explicit decision.
//!
//! **A genuinely separate, simplified flow — not the Settings window reused**: four screens (Welcome,
//! Devices, Test, Done), each far simpler than the corresponding `ui::settings` page — no error-row
//! plumbing beyond a single last-error line, no search/sidebar chrome. The Devices screen reuses
//! `ui::settings`'s own dropdown-value helpers (`device_setting_value`/`device_setting_from_value`/
//! `dropdown_options_with_default_label`) and `audio::AudioController`'s own
//! `set_backend`/`set_input_device`/`set_output_device` directly — same persist-immediately-and-hot-
//! apply behavior as the real Settings page, just without its sidebar/multi-page framework. The Test
//! screen reuses the self-loopback ("echo test") path STEP 7.2 already built (`audio::loopback`,
//! `NetworkBridge::set_loopback_options`) instead of a bespoke device test — turning it on for the
//! duration of this screen only, restoring whatever was persisted beforehand (`original_loopback_options`,
//! snapshotted once at [`open_forced`]) the moment the screen is left, by any path (Back, Next, or the
//! window closing outright).
//!
//! **VU-meter**: the open note left above (no such widget existed at the time) is now closed —
//! `ui::vu_meter::VuMeter` (built alongside `audio::meter`'s cross-thread level-metering plumbing) is
//! embedded on this screen exactly like `ui::settings`'s own "Loopback test" group, sharing the same
//! `Arc<LevelStats>` `AudioController` owns. See `ui::vu_meter`'s own module doc for the widget and
//! plumbing design.
//!
//! **Transmit mode + VAD threshold** (follow-up fix, closing a gap found comparing against the original
//! `AudioWizard`'s "Trigger" page, a VAD threshold slider paired with a live signal bar): the Test screen
//! now also exposes the same "Mode" dropdown and "Voice activation threshold" number field `ui::settings`'s
//! "Voice" page has (`transmit_mode_field`/`vad_threshold_field` there) — previously only reachable after
//! finishing this wizard, leaving VAD tuning invisible during first-run setup. Built by hand
//! (`InputState`/`NumberInput` directly, following `gpui_component::setting::fields::number::NumberField`'s
//! own vendored technique — source read directly, not through the `SettingField` framework this module
//! doesn't use) but reading/writing the exact same `Settings::voice_options` (`update_voice_options` below,
//! duplicated rather than imported since `ui::settings`'s own helper of the same name is private to that
//! module — both go through the identical `SettingsStore`/`NetworkBridge` calls, so it's the one real
//! setting either way, never a parallel copy). The threshold row only renders in "Voice activation" mode,
//! unlike `ui::settings`'s own "always show" precedent for this field: a first-run wizard defaults to
//! Push-to-talk, and showing an irrelevant threshold slider before VAD mode is even chosen would read as
//! clutter rather than guidance. `ui::vu_meter::VuMeter`'s VAD bar already reads `Settings::
//! voice_options.transmit_mode` live off the same `SettingsStore` global (verified by reading that
//! widget's own `render`, not assumed) — no new cross-thread plumbing needed here, moving the threshold
//! field updates the meter's marker for free.
//!
//! **STEP 7.6 fixes (four real, live-tested bugs)**: (1) `net::voice::TransmitMode::Voice` used to carry
//! the threshold as its own `f32` payload, so editing it while any *other* mode was active (this wizard's
//! own default, `Ptt`) was a silent no-op — `vad_threshold_input`'s change handler now writes the
//! independent `VoiceOptions::vad_threshold` field unconditionally, always editable regardless of the
//! current mode; see `net::voice::TransmitMode`'s own doc. One direct consequence: `render_transmit_mode_
//! field`'s mode dropdown no longer needs to thread a "previous threshold" value through mode switches to
//! avoid losing it (there is nothing mode-specific left to lose) — `transmit_mode_from_key` dropped that
//! parameter entirely. (2) `vad_threshold_input`'s `InputState` builder never called `.step()/.min()/
//! .max()`, so its +/- buttons silently stepped an unclamped raw value that never reached this module's
//! own persist logic at all (an upstream `gpui_component` behavior, see `ui::settings`'s own STEP 7.6 doc
//! for the vendored-source investigation) — fixed by adding those three calls to the existing builder
//! chain below. (3)/(4) were `ui::settings`/`audio::loopback` bugs (duplicate VU-meter, loopback hardcoding
//! VAD off) with no code in this module.
//!
//! **Window kind — `WindowKind::Dialog`, not `Floating`**: source-verified (not assumed) on both Linux
//! backends this project builds for. Wayland (`gpui_linux::linux::wayland::window.rs`): `Dialog` calls
//! `xdg_dialog_v1::set_modal()` when the compositor advertises that protocol, *and* registers itself as
//! a *blocking* child of whichever window currently has keyboard focus (`parent.add_child(id, true)`) —
//! `WaylandWindowState::is_blocked()` is checked before dispatching pointer/keyboard input to a window
//! with such a child, so the parent genuinely stops receiving input while this window is open, even
//! without compositor-side `xdg_dialog_v1` support. X11 (`gpui_linux::linux::x11::window.rs`): sets
//! `WM_TRANSIENT_FOR` to the parent plus `_NET_WM_WINDOW_TYPE_DIALOG`, the standard EWMH modal-dialog
//! hint. This is a materially stronger claim than `ui::talking_ui`'s own `Floating` choice (see that
//! module's doc) — `Floating` only parents for stacking, `Dialog` additionally blocks. **Same accepted,
//! disclosed race as `ui::talking_ui`'s startup-restore path**: parenting resolves to whichever window
//! currently holds Wayland keyboard focus at the moment this window is created (`keyboard_focused_window`,
//! only set reactively by the compositor's own focus-enter event, not synchronously at window-creation
//! time) — opening this immediately after the main window in the same startup sequence could in
//! principle race that focus event and come up unparented (non-blocking, but still visible and
//! functional). Not fixable from here for the same reason already documented there (no public
//! activation-observer hook). **Accepted, not chased further**: true OS-modal blocking is not required
//! by this STEP's own brief when gpui makes it meaningfully harder — this is already about as close as
//! this codebase's Linux backends get without vendoring changes.

use std::cell::RefCell;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, size, AnyElement, App, Bounds, Context, Entity, FontWeight, IntoElement, Render, SharedString, Styled, Subscription,
    Window, WindowBounds, WindowDecorations, WindowKind, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{InputEvent, InputState, NumberInput};
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use gpui_component::switch::Switch;
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, Root, TitleBar};

use crate::audio::loopback::LoopbackOptions;
use crate::audio::{self, AudioController};
use crate::net::{NetworkBridge, TransmitMode};
use crate::state::SettingsStore;
use crate::ui::settings::{
    build_number_input_state, clamp_vad_threshold, device_setting_from_value, device_setting_value, dropdown_options_with_default_label,
    transmit_mode_from_key, transmit_mode_key, transmit_mode_options, update_voice_options,
};
use crate::ui::vu_meter::VuMeter;

const WINDOW_SIZE: gpui::Size<gpui::Pixels> = size(px(480.), px(420.));

/// The wizard's four screens, in order — see the module doc for why this count (not the original
/// `AudioWizard`'s full page list, most of which is out of scope or already covered elsewhere in this
/// port's Settings window).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WizardScreen {
    Welcome,
    Devices,
    Test,
    Done,
}

impl WizardScreen {
    /// `None` at the ends — pure, no `gpui` involved, so it's unit-testable on its own (see the tests
    /// module below) independent of whether the click-through UI itself is exercised.
    fn next(self) -> Option<Self> {
        match self {
            Self::Welcome => Some(Self::Devices),
            Self::Devices => Some(Self::Test),
            Self::Test => Some(Self::Done),
            Self::Done => None,
        }
    }

    fn back(self) -> Option<Self> {
        match self {
            Self::Welcome => None,
            Self::Devices => Some(Self::Welcome),
            Self::Test => Some(Self::Devices),
            Self::Done => Some(Self::Test),
        }
    }

    fn step_number(self) -> u8 {
        match self {
            Self::Welcome => 1,
            Self::Devices => 2,
            Self::Test => 3,
            Self::Done => 4,
        }
    }
}

/// Opens the audio setup wizard. Two callers: `main.rs`, right after the main window opens, when
/// `state::SettingsStore::had_existing_config()` says this is a genuine first run and `Settings::
/// audio_wizard_shown` is still `false` (the *forced* first-run case, mirroring `main.cpp`'s own
/// unconditional trigger — see the module doc's opening quote); and `ui::app_menu`'s "Audio Setup
/// Wizard..." item, letting a user re-run it any time, matching the original client's own re-launchable
/// "Audio Wizard" menu item (as opposed to the *certificate* wizard, deliberately not mirrored here —
/// STEP 7.1 made identity provisioning silent/automatic on purpose, see this module's own "Deliberately
/// separate from identity/certificate provisioning" note above). Both callers get the exact same
/// unconditional `set_audio_wizard_shown(true)`-on-close behavior; for the menu-triggered case this is
/// simply a harmless no-op re-write of a flag that's already `true` (a user can only reach the menu
/// item once the app has fully started, which is only possible after the flag was already set).
///
/// Not a reopenable singleton like `ui::settings`/`ui::talking_ui`: no "bring to front if already
/// open" guard exists, but the window's own `WindowKind::Dialog` modality (see this module's "Window
/// kind" doc section) already blocks the main window's input — including the menu item that would
/// trigger a second call — while one instance is open, so a real double-open from the menu can't
/// actually happen in practice.
pub fn open(net_bridge: Rc<NetworkBridge>, audio_controller: Option<Rc<RefCell<AudioController>>>, cx: &mut App) {
    // Snapshotted once, before any screen can touch it — see `AudioWizard::leave_test_screen`'s doc for
    // why every exit path (Back, Next, or the window closing outright) restores exactly this value
    // rather than a hardcoded "off".
    let original_loopback_options = cx.global::<SettingsStore>().settings().loopback_options;

    let bounds = Bounds::centered(None, WINDOW_SIZE, cx);
    let result = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            // Same rationale as every other top-level window in this codebase (see PLAN.md's UI/UX
            // guidelines): without client-side decorations, `Root`'s `window_border()` draws no resize
            // hitboxes/shadow at all on a compositor without server-side decoration support.
            window_decorations: Some(WindowDecorations::Client),
            // See the module doc's "Window kind" section for the source-verified reasoning.
            kind: WindowKind::Dialog,
            ..Default::default()
        },
        {
            let net_bridge = net_bridge.clone();
            move |window, cx| {
                let wizard = cx.new(|cx| AudioWizard::new(net_bridge.clone(), audio_controller.clone(), original_loopback_options, window, cx));
                cx.new(|cx| Root::new(wizard, window, cx))
            }
        },
    );

    let Ok(handle) = result else { return };
    let window_id = gpui::AnyWindowHandle::from(handle).window_id();
    cx.on_window_closed(move |cx, closed_window_id| {
        if closed_window_id != window_id {
            return;
        }
        // Mirrors `main.cpp`'s own unconditional `audioWizardShown = true` right after `wizard->exec()`
        // returns — see the module doc's opening quote. Runs regardless of *how* the window closed.
        net_bridge.set_loopback_options(original_loopback_options);
        cx.global_mut::<SettingsStore>().set_audio_wizard_shown(true);
    })
    .detach();
}

struct AudioWizard {
    screen: WizardScreen,
    net_bridge: Rc<NetworkBridge>,
    audio_controller: Option<Rc<RefCell<AudioController>>>,
    /// The persisted loopback settings as they were before this wizard ever touched them — see
    /// `leave_test_screen`'s doc.
    original_loopback_options: LoopbackOptions,
    /// Whether the Test screen's "Hear yourself" switch is currently on — local UI state only, never
    /// persisted (the test is transient, unlike `ui::settings`'s own Loopback test group).
    test_enabled: bool,
    /// Live mic/VAD level widget for the Test screen — see `ui::settings::SettingsWindow::vu_meter`'s
    /// doc for the same "built once, not per render" reasoning. `None` when no audio device is
    /// available (mirrors `audio_controller`).
    vu_meter: Option<Entity<VuMeter>>,
    /// The "Voice activation threshold" number field on the Test screen — see the module doc's
    /// "Transmit mode + VAD threshold" section for why this is built by hand (`InputState`/`NumberInput`
    /// directly) rather than through `gpui_component::setting::SettingField::number_input`, and why it's
    /// built once here rather than per-render (same "built once" reasoning as `vu_meter` above — a fresh
    /// `InputState` every render would lose focus/cursor/typed-but-not-yet-committed text on every
    /// keystroke). Its displayed text is kept in sync with the independent `Settings::voice_options::
    /// vad_threshold` field (STEP 7.6: no longer a payload inside `TransmitMode::Voice`, see that type's
    /// doc) purely through `_vad_threshold_subscription`'s `InputEvent::Change` handler (mirroring
    /// `NumberField::render`'s vendored technique) — mode switches from the "Mode" dropdown
    /// (`render_transmit_mode_field`) no longer touch this field at all, since the threshold is no
    /// longer tied to which mode is active.
    vad_threshold_input: Entity<InputState>,
    /// Keeps `vad_threshold_input`'s `Change` subscription alive for the wizard's lifetime — dropping
    /// this would silently stop threshold edits from ever persisting.
    _vad_threshold_subscription: Subscription,
    last_error: Option<String>,
}

impl AudioWizard {
    fn new(
        net_bridge: Rc<NetworkBridge>,
        audio_controller: Option<Rc<RefCell<AudioController>>>,
        original_loopback_options: LoopbackOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let vu_meter = audio_controller.as_ref().map(|c| cx.new(|cx| VuMeter::new(c.borrow().level_stats(), cx)));

        // STEP 7.6 (Bug 1 fix): `vad_threshold` is now independent of `transmit_mode` — always read
        // directly, no mode-dependent fallback needed.
        let initial_threshold = cx.global::<SettingsStore>().settings().voice_options.vad_threshold;
        // STEP 7.6 (Bug 2 fix): `.step()/.min()/.max()` were missing here — see the module doc's STEP
        // 7.6 note for the upstream `gpui_component` behavior this works around (verified reading
        // `InputState::on_number_input_step`/`step_value` in the vendored `number_input.rs`, not
        // assumed): without them, the +/- buttons stepped an unclamped raw value entirely inside
        // `InputState` and never reached this field's own `Change` subscription below at all.
        //
        // STEP 7.6 hotfix: shares `ui::settings::build_number_input_state` with every numeric field on
        // the Settings Voice page, instead of building this `InputState` by hand with `.default_value(...)`
        // — this field used to be the same latent-blank-on-first-paint risk those fields were live-tested
        // to actually hit, just not yet observed here because the `VuMeter` above happens to always be
        // polling nearby and its `cx.notify()` forces the incidental follow-up repaint that field's own
        // fix no longer depends on luck for. See that helper's doc for the full mechanism.
        let vad_threshold_input = build_number_input_state(window, cx, 0.0, 1.0, 0.05, initial_threshold as f64);
        let vad_threshold_subscription = cx.subscribe_in(&vad_threshold_input, window, {
            let net_bridge = net_bridge.clone();
            move |_this, input, event: &InputEvent, window, cx| {
                let InputEvent::Change = event else { return };
                let Ok(typed) = input.read(cx).value().parse::<f64>() else { return };
                let clamped = clamp_vad_threshold(typed);
                // STEP 7.6 (Bug 1 fix): unconditional — `vad_threshold` is always editable now,
                // regardless of the current `transmit_mode` (see `net::voice::TransmitMode`'s doc for
                // the bug this replaces: editing used to be a silent no-op outside `Voice` mode).
                update_voice_options(&net_bridge, cx, |o| o.vad_threshold = clamped);
                if f64::from(clamped) != typed {
                    input.update(cx, |input, cx| {
                        input.set_value(SharedString::from(clamped.to_string()), window, cx);
                    });
                }
            }
        });

        Self {
            screen: WizardScreen::Welcome,
            net_bridge,
            audio_controller,
            original_loopback_options,
            test_enabled: false,
            vu_meter,
            vad_threshold_input,
            _vad_threshold_subscription: vad_threshold_subscription,
            last_error: None,
        }
    }

    /// Turns the live self-loopback path back off (restoring whatever was persisted before this wizard
    /// started, not a hardcoded "disabled" — see `original_loopback_options`'s doc) and resets the local
    /// switch state. Called whenever the Test screen is left by any path (Back, Next) — the window-close
    /// case is handled separately by `open_forced`'s own hook, since by the time that fires this entity
    /// may already be gone.
    fn leave_test_screen(&mut self) {
        if self.test_enabled {
            self.net_bridge.set_loopback_options(self.original_loopback_options);
            self.test_enabled = false;
        }
    }

    fn go_next(&mut self, cx: &mut Context<Self>) {
        if self.screen == WizardScreen::Test {
            self.leave_test_screen();
        }
        if let Some(next) = self.screen.next() {
            self.screen = next;
            cx.notify();
        }
    }

    fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.screen == WizardScreen::Test {
            self.leave_test_screen();
        }
        if let Some(back) = self.screen.back() {
            self.screen = back;
            cx.notify();
        }
    }

    fn render_nav(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_2()
            .justify_end()
            .when(self.screen.back().is_some(), |row| {
                row.child(Button::new("wizard-back").label("Back").on_click(cx.listener(|this, _, _window, cx| this.go_back(cx))))
            })
            .child(match self.screen {
                WizardScreen::Done => {
                    Button::new("wizard-finish").label("Finish").primary().on_click(cx.listener(|_this, _, window, _cx| window.remove_window()))
                }
                _ => Button::new("wizard-next").label("Next").primary().on_click(cx.listener(|this, _, _window, cx| this.go_next(cx))),
            })
    }
}

impl Render for AudioWizard {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();

        let body: AnyElement = match self.screen {
            WizardScreen::Welcome => render_welcome(),
            WizardScreen::Devices => render_devices(self, entity.clone(), cx),
            WizardScreen::Test => render_test(self, entity, cx),
            WizardScreen::Done => render_done(cx),
        };

        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child("Welcome to rumble")))
            .child(
                v_flex()
                    .flex_1()
                    .overflow_hidden()
                    .p_4()
                    .gap_4()
                    .justify_between()
                    .child(
                        v_flex()
                            .gap_3()
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(cx.theme().muted_foreground)
                                    .child(format!("Step {} of 4", self.screen.step_number())),
                            )
                            .child(div().flex_1().child(body)),
                    )
                    .child(self.render_nav(cx)),
            )
    }
}

fn render_welcome() -> AnyElement {
    v_flex()
        .gap_3()
        .child(Icon::empty().path("icons/rumble/volume-2.svg").size_8())
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Set up your audio"))
        .child(div().text_sm().child(
            "Before you connect to a server, let's pick your microphone and speakers and make sure they work. \
             This only runs once — you can always change these later from Settings.",
        ))
        .into_any_element()
}

fn render_done(cx: &App) -> AnyElement {
    let settings = cx.global::<SettingsStore>().settings();
    let hint = done_transmit_hint(
        settings.voice_options.transmit_mode,
        settings.shortcuts.get(&crate::state::ShortcutAction::PushToTalk),
    );
    v_flex()
        .gap_3()
        .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("You're all set"))
        .child(div().text_sm().child(hint))
        .child(div().text_sm().child(
            "You can fine-tune quality, noise suppression, and push-to-talk any time from the Settings window.",
        ))
        .into_any_element()
}

/// The Done screen's "how you will be heard" line (UX-04, STEP 9.5, review F04c): push-to-talk is the
/// default mode, so the key must be named here or a new user may speak and nobody hears them.
fn done_transmit_hint(mode: TransmitMode, ptt: Option<&crate::state::KeyCombo>) -> String {
    match mode {
        TransmitMode::Ptt => match ptt.filter(|combo| !combo.key.is_empty()) {
            Some(combo) => format!(
                "Hold {} to talk. The key works while the rumble window is in front.",
                crate::ui::keystroke_capture::format_combo(combo)
            ),
            None => "Push-to-talk has no key yet. Set one in Settings > Shortcuts before you connect.".to_string(),
        },
        TransmitMode::Voice => "rumble sends your voice when it detects speech.".to_string(),
        TransmitMode::Continuous => "Your microphone is sent all the time while you are connected.".to_string(),
    }
}

fn render_devices(this: &AudioWizard, entity: Entity<AudioWizard>, cx: &App) -> AnyElement {
    let Some(controller) = this.audio_controller.clone() else {
        return v_flex()
            .gap_3()
            .child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Audio devices"))
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child("No audio device available in this session."))
            .into_any_element();
    };

    let mut column = v_flex().gap_3().child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Audio devices"));

    if let Some(error) = this.last_error.clone() {
        column = column.child(div().text_sm().text_color(cx.theme().danger).child(error));
    }

    let selected_backend = cx.global::<SettingsStore>().settings().audio_backend.clone();
    let listing_host = audio::device::resolve_host(selected_backend.as_deref()).unwrap_or_else(|_| cpal::default_host());

    let backend_options = dropdown_options_with_default_label(audio::device::available_host_names(), "Default backend");
    let input_options = dropdown_options_with_default_label(audio::device::list_input_device_names(&listing_host), "System default");
    let output_options = dropdown_options_with_default_label(audio::device::list_output_device_names(&listing_host), "System default");

    let controller_for_backend = controller.clone();
    let entity_for_backend = entity.clone();
    let controller_for_input = controller.clone();
    let entity_for_input = entity.clone();

    column = column
        .child(labeled_field(
            "Backend",
            dropdown_field(
                "wizard-backend",
                backend_options,
                device_setting_value(selected_backend.as_deref().map(audio::device::canonical_host_name).as_deref()),
                move |value, _window, cx| {
                    let name = device_setting_from_value(&value);
                    let result = controller_for_backend.borrow_mut().set_backend(name.clone());
                    apply_device_result(&entity_for_backend, result, name, cx, |settings, name| settings.set_audio_backend(name));
                },
            ),
        ))
        .child(labeled_field(
            "Input (microphone)",
            dropdown_field(
                "wizard-input",
                input_options,
                device_setting_value(cx.global::<SettingsStore>().settings().input_device.as_deref()),
                move |value, _window, cx| {
                    let name = device_setting_from_value(&value);
                    let result = controller_for_input.borrow_mut().set_input_device(name.clone());
                    apply_device_result(&entity_for_input, result, name, cx, |settings, name| settings.set_input_device(name));
                },
            ),
        ))
        .child(labeled_field(
            "Output (speakers)",
            dropdown_field(
                "wizard-output",
                output_options,
                device_setting_value(cx.global::<SettingsStore>().settings().output_device.as_deref()),
                move |value, _window, cx| {
                    let name = device_setting_from_value(&value);
                    let result = controller.borrow_mut().set_output_device(name.clone());
                    apply_device_result(&entity, result, name, cx, |settings, name| settings.set_output_device(name));
                },
            ),
        ));

    column.into_any_element()
}

/// Applies a device/backend switch result the same way on every field of the Devices screen: on success,
/// persists the new selection (`update_settings`, one of `SettingsStore`'s own `set_audio_backend`/
/// `set_input_device`/`set_output_device`) and clears any previous error; on failure, records the error
/// for display without touching the persisted value. Mirrors `ui::settings::audio_devices_page`'s own
/// per-field closures, just against `AudioWizard::last_error` instead of `SettingsWindow::last_error`.
fn apply_device_result(
    entity: &Entity<AudioWizard>,
    result: Result<(), audio::device::AudioError>,
    name: Option<String>,
    cx: &mut App,
    update_settings: impl FnOnce(&mut SettingsStore, Option<String>),
) {
    let error = match result {
        Ok(()) => {
            update_settings(cx.global_mut::<SettingsStore>(), name);
            None
        }
        Err(e) => Some(format!("Unable to apply device change: {e}")),
    };
    entity.update(cx, |this, cx| {
        this.last_error = error;
        cx.notify();
    });
}

fn render_test(this: &AudioWizard, entity: Entity<AudioWizard>, cx: &App) -> AnyElement {
    let mut column =
        v_flex().gap_3().child(div().text_lg().font_weight(FontWeight::SEMIBOLD).child("Test your microphone and voice activation"));

    if this.audio_controller.is_none() {
        return column
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child("No audio device available in this session."))
            .into_any_element();
    }

    let net_bridge = this.net_bridge.clone();
    let original_loopback_options = this.original_loopback_options;
    let test_enabled = this.test_enabled;
    let entity_for_switch = entity.clone();

    column = column
        .child(div().text_sm().child("Turn this on, then speak into your microphone — you should hear yourself through your speakers."))
        .child(
            h_flex()
                .gap_2()
                .items_center()
                .child(Switch::new("wizard-test-switch").checked(test_enabled).on_click(move |checked, _window, cx| {
                    let checked = *checked;
                    let options =
                        if checked { LoopbackOptions { enabled: true, packet_loss: 0.0, max_delay_ms: 0 } } else { original_loopback_options };
                    net_bridge.set_loopback_options(options);
                    entity_for_switch.update(cx, |this, cx| {
                        this.test_enabled = checked;
                        cx.notify();
                    });
                }))
                .child(div().text_sm().child(if test_enabled { "Listening..." } else { "Hear yourself" })),
        )
        .child(render_transmit_mode_field(this, entity, cx));

    // Only shown in "Voice activation" mode — unlike `ui::settings`'s own "always show" precedent for
    // this same field, see this module doc's "Transmit mode + VAD threshold" section for why a first-run
    // wizard reads better hiding it until it's actually relevant. Safe to hide/reveal freely: STEP 7.6's
    // Bug 1 fix made `vad_threshold` independent of `transmit_mode` entirely, so there's no
    // mode-dependent value that could ever go stale behind this toggle.
    if matches!(cx.global::<SettingsStore>().settings().voice_options.transmit_mode, TransmitMode::Voice) {
        column = column.child(labeled_field("Voice activation threshold", NumberInput::new(&this.vad_threshold_input).w_full()));
    }

    if let Some(vu_meter) = this.vu_meter.clone() {
        column = column.child(vu_meter);
    }
    column.into_any_element()
}

/// The "Mode" dropdown on the Test screen — same `ui::settings::{TRANSMIT_MODE_OPTIONS, transmit_mode_key,
/// transmit_mode_from_key}` this module now imports (`pub(crate)`) rather than forking, per this module
/// doc's "Transmit mode + VAD threshold" section: it's the one real setting either way.
///
/// STEP 7.6 (Bug 1 fix): no longer threads a "previous threshold" through mode switches — `vad_threshold`
/// is an independent `VoiceOptions` field now (see `net::voice::TransmitMode`'s doc), so switching modes
/// never touches it and `vad_threshold_input`'s displayed text never goes stale from a mode change alone.
fn render_transmit_mode_field(this: &AudioWizard, entity: Entity<AudioWizard>, cx: &App) -> impl IntoElement {
    let net_bridge = this.net_bridge.clone();
    let current = SharedString::from(transmit_mode_key(cx.global::<SettingsStore>().settings().voice_options.transmit_mode));

    labeled_field(
        "Mode",
        dropdown_field("wizard-transmit-mode", transmit_mode_options(), current, move |value, _window, cx| {
            update_voice_options(&net_bridge, cx, |o| {
                o.transmit_mode = transmit_mode_from_key(value.as_ref());
            });
            // The field's own `SettingsStore` write doesn't by itself notify this entity to re-render —
            // needed here (unlike the Devices screen's dropdowns) because switching modes changes whether
            // the threshold row is shown at all, not just a value inside an already-rendered row.
            entity.update(cx, |_this, cx| cx.notify());
        }),
    )
}

fn labeled_field(label: &'static str, field: impl IntoElement) -> impl IntoElement {
    v_flex().gap_1().child(div().text_xs().child(label)).child(field)
}

/// A plain dropdown button — same `Button` + `menu::DropdownMenu` mechanism
/// `gpui_component::setting::fields::dropdown::DropdownField` uses internally for `SettingField::
/// dropdown` (vendored source read directly, not assumed), just without the surrounding `SettingItem`/
/// `SettingPage` machinery this wizard's bespoke screens don't use. `on_select` fires with the newly
/// picked option's raw `SharedString` value (the same `Option<String>` round-trip convention as
/// `ui::settings`'s own dropdown fields — see `device_setting_value`/`device_setting_from_value`) and the
/// click's own live `&mut Window` — unused by the Devices screen's three fields, but needed by
/// `render_transmit_mode_field` to sync `AudioWizard::vad_threshold_input`'s displayed text on mode
/// switches (`InputState::set_value` requires it).
fn dropdown_field(
    id: &'static str,
    options: Vec<(SharedString, SharedString)>,
    current: SharedString,
    on_select: impl Fn(SharedString, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    let current_label = options.iter().find(|(value, _)| *value == current).map(|(_, label)| label.clone()).unwrap_or_else(|| current.clone());

    Button::new(id).label(current_label).dropdown_caret(true).outline().w_full().dropdown_menu(move |menu, _window, _cx| {
        let on_select = on_select.clone();
        let current = current.clone();
        options.iter().fold(menu, |menu, (value, label)| {
            let value = value.clone();
            let checked = value == current;
            let on_select = on_select.clone();
            menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(move |_, window, cx| on_select(value.clone(), window, cx)))
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_done_screen_names_the_push_to_talk_key() {
        let hint = done_transmit_hint(TransmitMode::Ptt, Some(&crate::state::KeyCombo::bare("f8")));
        assert!(hint.starts_with("Hold F8 to talk."), "{hint}");
        assert!(done_transmit_hint(TransmitMode::Ptt, None).contains("Settings > Shortcuts"));
        assert!(done_transmit_hint(TransmitMode::Ptt, Some(&crate::state::KeyCombo::bare(""))).contains("no key"));
        assert!(!done_transmit_hint(TransmitMode::Voice, None).contains("Hold"));
    }

    #[test]
    fn screens_advance_in_order_from_welcome_to_done() {
        assert_eq!(WizardScreen::Welcome.next(), Some(WizardScreen::Devices));
        assert_eq!(WizardScreen::Devices.next(), Some(WizardScreen::Test));
        assert_eq!(WizardScreen::Test.next(), Some(WizardScreen::Done));
        assert_eq!(WizardScreen::Done.next(), None);
    }

    #[test]
    fn screens_go_back_in_reverse_order_from_done_to_welcome() {
        assert_eq!(WizardScreen::Done.back(), Some(WizardScreen::Test));
        assert_eq!(WizardScreen::Test.back(), Some(WizardScreen::Devices));
        assert_eq!(WizardScreen::Devices.back(), Some(WizardScreen::Welcome));
        assert_eq!(WizardScreen::Welcome.back(), None);
    }

    #[test]
    fn step_numbers_are_one_indexed_and_match_screen_order() {
        assert_eq!(WizardScreen::Welcome.step_number(), 1);
        assert_eq!(WizardScreen::Devices.step_number(), 2);
        assert_eq!(WizardScreen::Test.step_number(), 3);
        assert_eq!(WizardScreen::Done.step_number(), 4);
    }

    // `transmit_mode_key`/`transmit_mode_from_key`/`transmit_mode_options`/`clamp_vad_threshold` are
    // `ui::settings`'s own functions (this module only imports them, see this file's top `use`) — their
    // tests moved to `ui::settings::tests` accordingly, where the implementations actually live.
}
