//! Settings window (PLAN.md STEP 7.1): identity management, audio device selection, voice/DSP knobs,
//! and key bindings — the first real settings surface `rumble` has (STEP 7's `SettingsStore` only ever
//! backed one toggle). Built on `gpui_component::setting::Settings` (sidebar + pages + search, never
//! used before in this project — the library's own purpose-built widget for exactly this kind of
//! screen, discovered reading the vendored source rather than assumed from outside docs, same "read the
//! source first" precedent as every other `gpui-component` integration in this codebase). STEP 7.2 split
//! the push-to-talk key binding off the "Voice" page onto its own "Shortcuts" page, matching the
//! original Mumble client's own structure (`MainWindow.cpp`/`GlobalShortcut.cpp`: shortcuts are their
//! own config page, separate from Audio).
//!
//! **Singleton window, wrapped in `Root`**: unlike `ui::talking_ui`/`ui::image_viewer` (custom chrome,
//! no `Root`), the `setting::Settings` widget's `Input`/`NumberInput`/dropdown fields are
//! `gpui-component` interactive widgets that reach for the window root as a `Root` internally (see
//! `ui::mod`'s established convention, first hit by `Input` in STEP 5) — this window uses a normal
//! `TitleBar` + `Root::new` exactly like the main window, which also means it gets a working native
//! close/minimize/maximize for free, no custom chrome needed (unlike the Talking UI/image viewer, which
//! predate that realization and had to build their own).
//!
//! **Hot-apply, not "restart to take effect"**: every field's `set_value` closure updates
//! `state::SettingsStore` (which saves it shortly after) *and* pushes
//! the change live — `net::NetworkBridge::set_voice_options` for the "Voice" page,
//! `audio::AudioController::set_input_device`/`set_output_device` for the "Audio Devices" page. See
//! PLAN.md's STEP 7.1 entry for why this doesn't need `Arc<Mutex<_>>` anywhere. **Exceptions**: the
//! "Voice" page's jitter buffer margin field (STEP 7.2) and its four "Quality & latency" fields (STEP
//! 7.3: preset, custom bitrate/frame duration, low delay mode) all still persist and reach `net_bridge`
//! like every other field, but `net::voice::VoicePath::update_options` deliberately ignores all five on
//! an already-active connection — see that method's doc — so they only take hold on the *next* connect
//! (jitter's reason is "no cheap rebuild"; the quality/latency four's is stronger — there is no
//! accessor into a live connection's Opus encoder at all).

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::ops::RangeInclusive;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, size, Anchor, App, AsyncApp, Bounds, Context, Entity, Global, IntoElement, PathPromptOptions, Render, SharedString,
    StyleRefinement, Styled, Subscription, Window, WindowBounds, WindowDecorations, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Input, InputState};
use gpui_component::menu::{DropdownMenu, PopupMenuItem};
use gpui_component::slider::{Slider, SliderEvent, SliderState};
use gpui_component::setting::{SettingField, SettingGroup, SettingItem, SettingPage, Settings as SettingsView};
use gpui_component::switch::Switch;
use gpui_component::{
    h_flex, v_flex, ActiveTheme, AxisExt, Disableable, Icon, IconName, Root, Sizable, Theme, ThemeConfig, ThemeMode, ThemeRegistry, TitleBar, WindowExt,
};

use zeroize::Zeroizing;

use crate::audio::capture::CaptureChannels;
use crate::audio::dsp::{NsFilter, NsLevel};
use crate::audio::levels::MAX_VOLUME;
use crate::audio::loopback::LoopbackOptions;
use crate::audio::{self, AudioController};
use crate::global_shortcuts::{self, Status};
use crate::identity::{self, IdentityError, IdentityStore, Migrate, MigratedIdentity, StagedMigration, StoredIdentity};
use crate::keychain::{self, Turn};
use crate::net::{NetworkBridge, QualityPreset, TransmitMode, VoiceOptions};
use crate::servers::Favorite;
use crate::ui::about::version_text;
use crate::ui::number_field::{as_written, NumberField};
use crate::state::{ChatLayout, ClosingWhileConnected, GlobalAction, KeyCombo, KeyOwner, NoticeKind, NoticeSettings, Settings, ShortcutAction, SettingsStore, ThemeModeChoice, Ways};
use crate::ui::keystroke_capture::{format_combo, KeystrokeCapture};
use crate::ui::single_window::SingleWindow;
use crate::ui::positional_audio::{self, TryIt};
use crate::ui::sound_path::{sound_path, Stage};
use crate::ui::target_key_dialog::{open_target_key_dialog, Start};
use crate::ui::vu_meter::{MeterPlace, VuMeter};
use crate::ui::RosterView;
use crate::tray;

/// Of the line with the version, below the sidebar.
const VERSION_HEIGHT: f32 = 32.0;

type SettingsWindowState = SingleWindow<SettingsWindow, Root>;

/// Opens the settings window, or brings it to the front if already open — the one entry point
/// `ui::app_menu`'s new "Settings..." item calls into.
pub fn open(net_bridge: Rc<NetworkBridge>, audio_controller: Option<Rc<RefCell<AudioController>>>, roster: Entity<RosterView>, cx: &mut App) {
    if SettingsWindowState::is_opening(cx) || SettingsWindowState::update_open(cx, |_, window, _cx| window.activate_window()) {
        return;
    }

    let bounds = Bounds::centered(None, size(px(720.0), px(560.0)), cx);
    SettingsWindowState::open(
        cx,
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            let settings_window = cx.new(|cx| SettingsWindow::new(net_bridge.clone(), audio_controller.clone(), roster.clone(), window, cx));
            let frame = cx.new(|_| SettingsFrame { pages: settings_window });
            cx.new(|cx| Root::new(frame, window, cx))
        },
    );
}

/// The content of the window: the title bar, the pages and the level meter, which is drawn over its place on the "Voice"
/// page (see [`MeterPlace`]).
struct SettingsFrame {
    pages: Entity<SettingsWindow>,
}

impl Render for SettingsFrame {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pages = if draws_pages_each_time(window) {
            div().size_full().child(self.pages.clone()).into_any_element()
        } else {
            self.pages.clone().cached(StyleRefinement::default().size_full()).into_any_element()
        };
        let settings = self.pages.read(cx);
        let meter = settings.vu_meter.clone().map(|meter| settings.meter_place.fill(meter, self.pages.clone()));
        // In the space that the sidebar leaves free, which has no footer of its own.
        let version = div()
            .absolute()
            .left_0()
            .bottom_0()
            .h(px(VERSION_HEIGHT))
            .px_3()
            .flex()
            .items_center()
            .text_xs()
            .text_color(cx.theme().muted_foreground)
            .child(version_text());

        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child("Settings")))
            .child(div().relative().flex_1().overflow_hidden().child(pages).child(version).children(meter))
    }
}

/// gpui leaves what it does not draw again out of the accessibility tree, so with a screen reader the pages are drawn each
/// time, and contain the meter.
fn draws_pages_each_time(window: &Window) -> bool {
    window.is_a11y_active()
}

struct SettingsWindow {
    net_bridge: Rc<NetworkBridge>,
    /// The users and channels to choose from for a key.
    roster: Entity<RosterView>,
    audio_controller: Option<Rc<RefCell<AudioController>>>,
    identity_store: Option<Arc<IdentityStore>>,
    identities: Vec<StoredIdentity>,
    /// How much of what was asked about the identities is not done yet.
    identity_work: usize,
    /// A dedicated error slot for the "Servers" page's Keychain toggle — kept separate from
    /// `last_error` (identity/audio) so a failed favorites migration never shows up mislabeled on an
    /// unrelated page.
    servers_error: Option<String>,
    /// STEP 9: one `KeystrokeCapture` per `ShortcutAction`, built once here (not re-created per render
    /// like other settings fields' plain closures) since each owns real entity state — recording in
    /// progress, its own focus handle/subscriptions — that a fresh closure invocation on every render
    /// must not reset. See `ui::keystroke_capture`'s own doc. Replaces STEP 7.2's single dedicated
    /// `ptt_capture` field now that every action (PTT included) binds through the same mechanism.
    shortcut_captures: BTreeMap<ShortcutAction, Entity<KeystrokeCapture>>,
    /// STEP 7.2 (VU-meter): live mic/VAD level widget, built once here (same "owns real entity state,
    /// don't rebuild per render" reasoning as the shortcut captures — this one owns a self-perpetuating polling
    /// loop, see `ui::vu_meter`'s doc). Shown on the "Voice" page, in the "Transmission" group near the VAD
    /// threshold field, but drawn by [`SettingsFrame`], over `meter_place`. `None` when no audio device is
    /// available at all (`audio_controller` is `None`) — there's no `LevelStats` to poll in that case.
    vu_meter: Option<Entity<VuMeter>>,
    /// Where the "Voice" page leaves the space for the meter.
    meter_place: MeterPlace,
    /// The stage of the sound path on the "Voice" page whose details are shown, and the options it was last drawn with.
    sound_stage: Stage,
    voice_options: VoiceOptions,
    /// Surfaced from the last failed identity/device action (a device that disappeared, a corrupt
    /// backup file, …) — shown at the top of the affected page rather than only logged, since this
    /// window is the one place a user actively troubleshooting audio/identity issues is looking.
    last_error: Option<String>,
    /// What the Appearance page has to choose from, computed once here rather than on every render — `SettingsWindow::render` re-runs every page
    /// builder unconditionally on *any* re-render, and it does not change for the life of this window
    /// (`load_user_themes` above is itself only ever called once, at construction).
    themes: Themes,
    try_positional_audio: Entity<TryIt>,
    _subscriptions: [Subscription; 3],
}

impl SettingsWindow {
    fn new(net_bridge: Rc<NetworkBridge>, audio_controller: Option<Rc<RefCell<AudioController>>>, roster: Entity<RosterView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // STEP 9 follow-up: re-scans the user themes folder every time this window opens, so a theme
        // dropped in since the last time Settings was open (or since startup) shows up on the Appearance
        // page without needing to restart the app — see `load_user_themes`'s own doc.
        load_user_themes(cx);

        let identity_store = keychain::identity_store(cx).ok();
        Self::with_store(identity_store, net_bridge, audio_controller, roster, window, cx)
    }

    fn with_store(
        identity_store: Option<Arc<IdentityStore>>,
        net_bridge: Rc<NetworkBridge>,
        audio_controller: Option<Rc<RefCell<AudioController>>>,
        roster: Entity<RosterView>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let identities = identity_store.as_ref().and_then(|s| s.list().ok()).unwrap_or_default();

        let entity = cx.entity();
        let shortcut_captures = ShortcutAction::ALL
            .into_iter()
            .map(|action| {
                let initial = cx.global::<SettingsStore>().settings().shortcuts.get(&action).cloned().unwrap_or_default();
                let capture = cx.new(|cx| KeystrokeCapture::new(initial, make_shortcut_on_change(action, entity.clone()), window, cx));
                (action, capture)
            })
            .collect();
        let vu_meter = audio_controller.as_ref().map(|c| cx.new(|cx| VuMeter::new(c.borrow().level_stats(), cx)));

        // STEP 9 follow-up: computed once (see the fields' own doc) — `load_user_themes` above has
        // already loaded everything there is to split by this point.
        let themes = Themes::of(cx);

        // A key can also lose its action, or get one, in the dialog for the keys of users and channels.
        let settings_subscription = cx.observe_global::<SettingsStore>(|this, cx| {
            for action in ShortcutAction::ALL {
                this.sync_shortcut_capture(action, cx);
            }
            let options = cx.global::<SettingsStore>().settings().voice_options;
            if let Some(stage) = Stage::changed(&this.voice_options, &options) {
                this.sound_stage = stage;
            }
            this.voice_options = options;
            cx.notify();
        });

        let try_positional_audio = cx.new(|_| TryIt::new(net_bridge.clone(), audio_controller.clone()));
        let mut this = Self {
            net_bridge,
            roster,
            audio_controller,
            identity_store,
            identities,
            identity_work: 0,
            servers_error: None,
            shortcut_captures,
            vu_meter,
            meter_place: MeterPlace::default(),
            sound_stage: Stage::default(),
            voice_options: cx.global::<SettingsStore>().settings().voice_options,
            last_error: None,
            themes,
            try_positional_audio,
            _subscriptions: [settings_subscription, cx.observe_global::<Moving>(|_, cx| cx.notify()), positional_audio::observe(cx, |_, cx| cx.notify())],
        };
        this.finish_moves(cx);
        this
    }

    /// Finishes the moves between files and Keychain that were interrupted. Not with the default choices of a session whose
    /// settings could not be loaded: they would move the secrets where the user does not want them.
    fn finish_moves(&mut self, cx: &mut Context<Self>) {
        if cx.global::<SettingsStore>().load_problem().is_some() {
            return;
        }
        let settings = cx.global::<SettingsStore>().settings();
        let (identities_in_keychain, servers_in_keychain) = (settings.use_keychain_for_identities, settings.use_keychain_for_servers);
        let servers_left = settings.favorites.iter().any(|favorite| favorite.has_secret_to_move(servers_in_keychain));
        let identities_left = self
            .identity_store
            .as_ref()
            .is_some_and(|store| store.to_migrate(identities_in_keychain, Migrate::Unfinished).is_ok_and(|left| !left.is_empty()));
        if identities_left && Moving::of(cx).identities.is_none() {
            self.move_identities(Move::Unfinished, cx);
        }
        if servers_left && Moving::of(cx).servers.is_none() {
            self.move_servers(Move::Unfinished, cx);
        }
    }

    fn refresh_identities(&mut self) {
        self.identities = self.identity_store.as_ref().and_then(|s| s.list().ok()).unwrap_or_default();
    }

    /// Whether something changes the identities or their files, so that nothing else should be asked about them.
    fn identities_busy(&self, cx: &App) -> bool {
        self.identity_work > 0 || Moving::of(cx).identities.is_some()
    }

    /// Runs `work` with the store of the identities: at once if it does not ask the Keychain (`asks_keychain`) and no turn is
    /// taken, otherwise in a turn. Then `then` runs, also if the window was closed meanwhile, and what it returns is shown as
    /// an error.
    fn with_identities<T: Send + 'static>(
        &mut self,
        asks_keychain: bool,
        work: impl FnOnce(&IdentityStore) -> T + Send + 'static,
        then: impl FnOnce(T, &mut App) -> Option<String> + 'static,
        cx: &mut Context<Self>,
    ) {
        let Some(store) = self.identity_store.clone() else { return };
        // The switch can have changed since the window was opened.
        let in_present_mode = |store: &IdentityStore, cx: &App| store.set_use_keychain(cx.global::<SettingsStore>().settings().use_keychain_for_identities);
        if !asks_keychain && keychain::is_idle(cx) {
            in_present_mode(&store, cx);
            let result = work(&store);
            self.last_error = then(result, cx);
            self.refresh_identities();
            return cx.notify();
        }
        self.identity_work += 1;
        cx.notify();
        let window = cx.entity().downgrade();
        keychain::take_turn(cx, async move |turn, cx| {
            cx.update(|cx| in_present_mode(&store, cx));
            let result = turn.call(move || work(&store)).await;
            cx.update(|cx| {
                let error = then(result, cx);
                let shown = window.update(cx, |this, cx| {
                    this.identity_work -= 1;
                    this.last_error = error.clone();
                    this.refresh_identities();
                    cx.notify();
                });
                if let (Err(_), Some(error)) = (shown, error) {
                    tracing::warn!("after the Settings window was closed: {error}");
                }
            });
        });
    }

    /// Whether a new identity goes to the Keychain.
    fn new_identity_asks_keychain(cx: &App) -> bool {
        cx.global::<SettingsStore>().settings().use_keychain_for_identities
    }

    /// Makes a new identity, and the active one of it, unless the user chooses another meanwhile.
    fn create_identity(&mut self, subject: identity::CertificateSubject, cx: &mut Context<Self>) {
        let label = format!("rumble-{}", chrono_like_label());
        let active = cx.global::<SettingsStore>().settings().active_identity_path.clone();
        let created = move |created: Result<StoredIdentity, IdentityError>, cx: &mut App| match created {
            Ok(stored) => {
                let settings = cx.global_mut::<SettingsStore>();
                let present = settings.settings().active_identity_path.as_deref();
                if present.map(same_identity) == active.as_deref().map(same_identity) {
                    settings.set_active_identity_path(Some(stored.path));
                }
                None
            }
            Err(e) => Some(format!("Unable to generate identity: {e}")),
        };
        self.with_identities(Self::new_identity_asks_keychain(cx), move |store| store.generate(&label, subject), created, cx);
    }

    /// Copies the identity in the file at `path` to the store.
    fn import_identity(
        &mut self,
        path: std::path::PathBuf,
        password: Zeroizing<String>,
        label: String,
        then: impl FnOnce(Option<IdentityError>, &mut App) -> Option<String> + 'static,
        cx: &mut Context<Self>,
    ) {
        let import = move |store: &IdentityStore| identity::import_official_backup(store, &path, &password, &label).err();
        self.with_identities(Self::new_identity_asks_keychain(cx), import, then, cx);
    }

    /// Writes a copy of the identity at `path` to `destination`.
    fn export_identity(&mut self, path: std::path::PathBuf, destination: std::path::PathBuf, cx: &mut Context<Self>) {
        self.with_identities(
            identity::is_keychain_backed(&identity::current_path(&path)),
            move |store| store.export(&path, &destination),
            |exported, _| exported.err().map(|e| format!("Unable to export identity: {e}")),
            cx,
        );
    }

    /// Deletes the identity at `path` (after the UX-02 confirmation) and clears the active-identity setting
    /// if it pointed there.
    fn delete_identity(&mut self, path: &std::path::Path, cx: &mut Context<Self>) {
        // It may move to another file before its turn comes.
        let asked = path.to_path_buf();
        let delete = move |store: &IdentityStore| {
            let path = identity::current_path(&asked);
            let deleted = store.delete(&path);
            (deleted, path)
        };
        let deleted = |(deleted, path): (Result<(), IdentityError>, std::path::PathBuf), cx: &mut App| {
            let settings = cx.global_mut::<SettingsStore>();
            let active = settings.settings().active_identity_path.as_deref().filter(|active| same_identity(active) == same_identity(&path));
            // Also when only its key could not be deleted: the identity is gone.
            if active.is_some_and(|active| !identity::current_path(active).exists()) {
                settings.set_active_identity_path(None);
            }
            deleted.err().map(|e| match e {
                IdentityError::KeyLeftInKeychain(_) => format!("The identity was deleted, but {e}"),
                _ => format!("Unable to delete identity: {e}"),
            })
        };
        self.with_identities(identity::is_keychain_backed(&identity::current_path(path)), delete, deleted, cx);
    }

    /// "Use system Keychain" for the identities. If it fails nothing changed, and the switch, which shows the setting when
    /// nothing is moving, goes back.
    fn move_identities(&mut self, wanted: Move, cx: &mut Context<Self>) {
        let Some(store) = self.identity_store.clone() else { return };
        cx.default_global::<Moving>().identities = Some(wanted.shown(cx.global::<SettingsStore>().settings().use_keychain_for_identities));
        let window = cx.entity().downgrade();
        keychain::take_turn(cx, async move |turn, cx| {
            let moved = move_identities(turn, store, wanted, cx).await;
            cx.update(|cx| {
                cx.default_global::<Moving>().identities = None;
                log_failure(&moved);
                let _ = window.update(cx, |this, cx| {
                    this.last_error = moved.err();
                    this.refresh_identities();
                    cx.notify();
                });
            });
        });
    }

    /// The same for the passwords and access tokens of the saved servers.
    fn move_servers(&mut self, wanted: Move, cx: &mut Context<Self>) {
        cx.default_global::<Moving>().servers = Some(wanted.shown(cx.global::<SettingsStore>().settings().use_keychain_for_servers));
        let window = cx.entity().downgrade();
        keychain::take_turn(cx, async move |turn, cx| {
            let moved = move_servers(turn, wanted, cx).await;
            cx.update(|cx| {
                cx.default_global::<Moving>().servers = None;
                log_failure(&moved);
                let _ = window.update(cx, |this, cx| {
                    this.servers_error = moved.err();
                    cx.notify();
                });
            });
        });
    }

    /// STEP 9: re-syncs one shortcut row's *displayed* value from `SettingsStore` without going through
    /// a real capture — used both to revert a row the user canceled reassigning away from (nothing was
    /// persisted in that path, so this just redraws the pre-capture value already in the store) and to
    /// refresh the "loser" row after a *different* row's confirmed reassignment took its binding away.
    fn sync_shortcut_capture(&mut self, action: ShortcutAction, cx: &mut Context<Self>) {
        let combo = cx.global::<SettingsStore>().settings().shortcuts.get(&action).cloned().unwrap_or_default();
        if let Some(capture) = self.shortcut_captures.get(&action) {
            capture.update(cx, |capture, cx| capture.set_value(combo, cx));
        }
    }
}

/// STEP 9: builds the `on_change` callback for one Shortcuts-page row. A captured combo already bound
/// to a *different* action opens a confirmation `AlertDialog` (single-owner-per-combo, reassigning
/// requires an explicit confirm — see PLAN.md's STEP 9 entry); confirming clears the old owner and
/// binds the new one, canceling reverts this row's display via `sync_shortcut_capture` (nothing was
/// ever persisted in that path). No conflict — the common case — just binds immediately.
fn make_shortcut_on_change(action: ShortcutAction, entity: Entity<SettingsWindow>) -> impl Fn(KeyCombo, &mut Window, &mut App) + 'static {
    move |combo, window, cx| {
        // F27 (STEP 9.8): an empty combo is the row's Clear button.
        if combo.key.is_empty() {
            cx.global_mut::<SettingsStore>().unbind_shortcut(action);
            return;
        }
        let store = cx.global::<SettingsStore>();
        let conflict = store.key_owner(&combo).filter(|owner| *owner != KeyOwner::Shortcut(action));
        let Some(other) = conflict else {
            cx.global_mut::<SettingsStore>().bind_shortcut(action, combo);
            return;
        };

        let other_label = store.key_owner_label(other);
        let combo_label = format_combo(&combo);
        let entity_for_cancel = entity.clone();
        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let combo = combo.clone();
            let entity_for_cancel = entity_for_cancel.clone();
            alert
                .confirm()
                .title("Shortcut already in use")
                .description(format!("{combo_label} is already bound to \"{}\". Reassign it to \"{}\"?", other_label, action.label()))
                .on_ok(move |_, _window, cx| {
                    cx.global_mut::<SettingsStore>().free_key(other);
                    cx.global_mut::<SettingsStore>().bind_shortcut(action, combo.clone());
                    true
                })
                .on_cancel(move |_, _window, cx| {
                    entity_for_cancel.update(cx, |this, cx| this.sync_shortcut_capture(action, cx));
                    true
                })
        });
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let entity = cx.entity();
        self.meter_place.clear();

        SettingsView::new("rumble-settings")
            // A border keeps the list above the version: the sidebar throws a padding away.
            .sidebar_style(&StyleRefinement::default().border_b(px(VERSION_HEIGHT)).border_color(gpui::transparent_black()))
            .page(identity_page(self, entity.clone(), cx))
            .page(servers_page(self, entity.clone(), cx))
            .page(audio_devices_page(self, entity.clone()))
            .page(voice_page(self, entity.clone(), cx))
            .page(positional_audio::page(&self.net_bridge, &self.try_positional_audio, cx))
            .page(shortcuts_page(self, entity.clone(), cx))
            .page(notifications_page())
            .page(network_page(self))
            .page(appearance_page(self, entity, cx))
    }
}

/// The switches "Use system Keychain" that wait for the Keychain, each with what it shows meanwhile. The moves go on when the
/// Settings window is closed, and one opened again shows them.
#[derive(Default)]
struct Moving {
    identities: Option<bool>,
    servers: Option<bool>,
}

impl Global for Moving {}

impl Moving {
    fn of(cx: &App) -> &Self {
        const NOTHING: &Moving = &Moving { identities: None, servers: None };
        cx.try_global::<Self>().unwrap_or(NOTHING)
    }
}

/// Which move of secrets between files and Keychain is wanted.
#[derive(Clone, Copy)]
enum Move {
    /// The user flipped a switch: into the Keychain, or out of it.
    To(bool),
    /// The rest of one that was interrupted, to where the settings say.
    Unfinished,
}

impl Move {
    /// What the switch shows meanwhile, given the setting.
    fn shown(self, setting: bool) -> bool {
        match self {
            Self::To(use_keychain) => use_keychain,
            Self::Unfinished => setting,
        }
    }
}

fn log_failure(moved: &Result<(), String>) {
    if let Err(e) = moved {
        tracing::warn!("{e}");
    }
}

/// What the files of one identity have in common, whether its key is in the Keychain or not.
fn same_identity(path: &std::path::Path) -> std::path::PathBuf {
    path.with_extension("")
}

/// Moves the identities and saves the choice with their new paths, or changes nothing. The error is for the user.
async fn move_identities(turn: &Turn, store: Arc<IdentityStore>, wanted: Move, cx: &mut AsyncApp) -> Result<(), String> {
    let before = cx.update(|cx| cx.global::<SettingsStore>().settings().use_keychain_for_identities);
    let (use_keychain, which) = match wanted {
        Move::To(use_keychain) => (use_keychain, Migrate::All),
        Move::Unfinished => (before, Migrate::Unfinished),
    };
    let staging = store.clone();
    let staged = match turn.call(move || staging.stage_migration(use_keychain, which)).await {
        Ok(staged) => staged,
        Err(outcome) => return migration_result(&outcome, "identity", "identities"),
    };
    let moved: Vec<MigratedIdentity> = staged.items().iter().map(StagedMigration::moved).collect();
    let back: Vec<MigratedIdentity> = moved.iter().map(|m| MigratedIdentity { old_path: m.new_path.clone(), new_path: m.old_path.clone() }).collect();
    let record = |settings: &mut Settings| {
        settings.use_keychain_for_identities = use_keychain;
        settings.identities_moved(&moved);
    };
    let take_back = |settings: &mut Settings| {
        settings.use_keychain_for_identities = before;
        settings.identities_moved(&back);
    };
    let recorded = turn.change_and_save(cx, record, take_back).await;
    let outcome = turn.call(move || store.conclude_migration(staged, use_keychain, recorded)).await;
    migration_result(&outcome, "identity", "identities")
}

/// Moves the secrets of the saved servers and saves the choice, or changes nothing. The error is for the user.
async fn move_servers(turn: &Turn, wanted: Move, cx: &mut AsyncApp) -> Result<(), String> {
    let (store, favorites, before) = cx.update(|cx| {
        let settings = cx.global::<SettingsStore>().settings();
        let (favorites, before) = (settings.favorites.clone(), settings.use_keychain_for_servers);
        (keychain::favorites_store(cx), favorites, before)
    });
    let use_keychain = wanted.shown(before);
    let staging = store.clone();
    let staged = match turn.call(move || staging.stage_migration(&favorites, use_keychain)).await {
        Ok(staged) => staged,
        Err(outcome) => return migration_result(&outcome, "server", "servers"),
    };
    let record = |settings: &mut Settings| {
        settings.use_keychain_for_servers = use_keychain;
        put_secrets_of(&mut settings.favorites, staged.items().iter().map(|s| &s.migrated));
    };
    let take_back = |settings: &mut Settings| {
        settings.use_keychain_for_servers = before;
        put_secrets_of(&mut settings.favorites, staged.items().iter().map(|s| &s.original));
    };
    let recorded = turn.change_and_save(cx, record, take_back).await;
    let outcome = turn.call(move || store.conclude_migration(staged, use_keychain, recorded)).await;
    migration_result(&outcome, "server", "servers")
}

/// `outcome` in words for the user, unless all went well.
fn migration_result<E: std::fmt::Display>(outcome: &crate::migration::MigrationOutcome<E>, singular: &str, plural: &str) -> Result<(), String> {
    if !outcome.all_succeeded() {
        return Err(migration_failure_message(outcome, singular, plural));
    }
    match outcome.leftovers.first() {
        Some(leftover) => Err(format!("The {plural} were moved, but {leftover}")),
        None => Ok(()),
    }
}

/// A user-facing message for a failed [`crate::migration::MigrationOutcome`] (identities or favorites —
/// both are type aliases over the same generic outcome, see `crate::migration`'s own doc) — a migration
/// is atomic in both cases, so a non-empty `failures` list means nothing at all was changed, not just
/// "some were skipped"; the message says so explicitly rather than leaving the user to guess what moved.
/// `singular`/`plural` name whatever's being migrated ("identity"/"identities", "server"/"servers").
fn migration_failure_message<E: std::fmt::Display>(
    outcome: &crate::migration::MigrationOutcome<E>,
    singular: &str,
    plural: &str,
) -> String {
    let detail = outcome.failures.first().map(|e| e.to_string()).unwrap_or_default();
    let count = outcome.failures.len();
    let noun = if count == 1 { singular } else { plural };
    format!("Unable to migrate {count} {noun}, nothing was changed: {detail}")
}

/// Title and description of the identity-delete confirmation (UX-02, STEP 9.5; wording from the review's
/// F02 recommendation): names the identity and says what is lost.
fn delete_identity_copy(label: &str) -> (String, String) {
    (
        format!("Delete identity \u{201c}{label}\u{201d}?"),
        "Its private key is deleted. Servers where you registered an account with this identity will no longer recognise you. This can't be undone.".to_string(),
    )
}

/// The details of a saved identity's row (UX-36), each with its icon: the certificate's email, when the
/// identity was added and the first digits of its SHA-256 fingerprint, in that order and only those that are
/// known. Rendered as separate items, not joined by a text separator (owner's rule, 2026-12-12).
fn identity_details(stored: &StoredIdentity) -> Vec<(&'static str, String)> {
    [
        stored.summary.email.clone().map(|email| ("icons/rumble/mail.svg", email)),
        stored
            .added_local()
            .map(|added| ("icons/rumble/calendar.svg", format!("Added {added}"))),
        stored
            .summary
            .fingerprint_prefix
            .as_ref()
            .map(|fingerprint| ("icons/rumble/fingerprint.svg", format!("SHA-256 {fingerprint}"))),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn identity_page(this: &SettingsWindow, entity: Entity<SettingsWindow>, cx: &App) -> SettingPage {
    let active_path = cx.global::<SettingsStore>().settings().active_identity_path.clone();
    let busy = this.identities_busy(cx);

    let entity_for_keychain_toggle = entity.clone();
    let storage_group = SettingGroup::new().title("Storage").item(
        SettingItem::new(
            "Use system Keychain",
            SettingField::switch(
                |cx: &App| Moving::of(cx).identities.unwrap_or(cx.global::<SettingsStore>().settings().use_keychain_for_identities),
                move |enabled: bool, cx: &mut App| {
                    entity_for_keychain_toggle.update(cx, |this, cx| this.move_identities(Move::To(enabled), cx));
                },
            ),
        )
        .disabled(busy)
        .description(
            "Store each identity's private key in the operating system's Keychain instead of a plain file. Existing identities are migrated immediately when you flip this switch, all at once. If even one fails (e.g. the Keychain isn't reachable), nothing is changed and the switch reverts, with an error shown on this page.",
        ),
    );

    let mut group = SettingGroup::new().title("Saved identities");
    if let Some(error) = this.last_error.clone() {
        group = group.item(SettingItem::render(move |_, _, cx| div().text_sm().text_color(crate::ui::colors::status_text(cx.theme().danger, cx)).child(error.clone())));
    }
    if this.identity_store.is_none() {
        group = group.item(SettingItem::render(|_, _, cx| {
            div().text_sm().text_color(cx.theme().muted_foreground).child("Unable to open the identity store.")
        }));
    }

    for stored in this.identities.clone() {
        let is_active = active_path.as_deref() == Some(stored.path.as_path());
        let entity_for_select = entity.clone();
        let entity_for_delete = entity.clone();
        let entity_for_export = entity.clone();
        let path_for_export = stored.path.clone();
        let path_for_select = stored.path.clone();
        let path_for_delete = stored.path.clone();
        let name = stored.display_name().to_string();
        let distinct_name = stored.distinct_name();
        let details = identity_details(&stored);
        let file_stem = stored.file_stem.clone();

        group = group.item(SettingItem::render(move |_, _, cx| {
            let path_for_select = path_for_select.clone();
            let path_for_delete = path_for_delete.clone();
            let entity_for_select = entity_for_select.clone();
            let entity_for_delete = entity_for_delete.clone();
            let entity_for_export = entity_for_export.clone();
            let path_for_export = path_for_export.clone();
            h_flex()
                .gap_2()
                .items_center()
                .justify_between()
                .child(
                    // UX-36: name, then email, added and fingerprint as separate items, then the file stem, muted. The text
                    // column takes the free width and may shrink below its longest line (`flex_1` +
                    // `min_w_0`, as in `ui::cert_trust`), so a long name or email wraps instead of
                    // pushing the buttons out of the row.
                    h_flex()
                        .flex_1()
                        .min_w_0()
                        .gap_1p5()
                        .items_start()
                        .child(Icon::new(IconName::CircleUser).text_color(cx.theme().muted_foreground))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .items_center()
                                        .flex_wrap()
                                        .child(div().min_w_0().child(name.clone()))
                                        .when(is_active, |this| {
                                            this.child(
                                                div()
                                                    .text_xs()
                                                    .text_color(crate::ui::colors::status_text(
                                                        cx.theme().success,
                                                        cx,
                                                    ))
                                                    .child("(active)"),
                                            )
                                        }),
                                )
                                .when(!details.is_empty(), |this| {
                                    // Spacing and an icon per item separate the details, not a text character.
                                    this.child(
                                        h_flex()
                                            .min_w_0()
                                            .flex_wrap()
                                            .gap_x_3()
                                            .gap_y_0p5()
                                            .text_xs()
                                            .text_color(cx.theme().muted_foreground)
                                            .children(details.iter().map(|(icon, text)| {
                                                h_flex()
                                                    .min_w_0()
                                                    .gap_1()
                                                    .items_center()
                                                    .child(Icon::empty().path(*icon).xsmall())
                                                    .child(div().min_w_0().child(text.clone()))
                                            })),
                                    )
                                })
                                .child(
                                    div()
                                        .min_w_0()
                                        .text_xs()
                                        .text_color(cx.theme().muted_foreground)
                                        .child(file_stem.clone()),
                                ),
                        ),
                )
                .child(
                    // Two rows: three buttons side by side would leave the details no width in a small window.
                    v_flex()
                        .flex_none()
                        .items_end()
                        .gap_1()
                        .child(Button::new("select").small().label("Use this identity").disabled(is_active || busy).on_click(
                            move |_, _, cx| {
                                cx.global_mut::<SettingsStore>().set_active_identity_path(Some(path_for_select.clone()));
                                entity_for_select.update(cx, |_, cx| cx.notify());
                            },
                        ))
                        .child(
                            h_flex()
                                .gap_1()
                                // The registrations on every server are lost with the key, so a copy is worth keeping.
                                .child(Button::new("export").small().label("Export…").on_click({
                                    let suggested_name = format!("{}.p12", file_name_for(&name));
                                    move |_, _, cx| export_identity(entity_for_export.clone(), path_for_export.clone(), &suggested_name, cx)
                                }))
                                // UX-02 (STEP 9.5, review F02): deleting an identity destroys the private key that servers
                                // use to recognise registered accounts, so it is confirmed first — same `AlertDialog`
                                // pattern as `ui::server_list`'s "Remove favorite?" confirmation.
                                .child(Button::new("delete").small().danger().label("Delete…").disabled(busy).on_click({
                                    let distinct_name = distinct_name.clone();
                                    move |_, window, cx| {
                                        let entity_for_delete = entity_for_delete.clone();
                                        let path_for_delete = path_for_delete.clone();
                                        let (title, description) = delete_identity_copy(&distinct_name);
                                        window.open_alert_dialog(cx, move |alert, _window, _cx| {
                                            let entity_for_delete = entity_for_delete.clone();
                                            let path_for_delete = path_for_delete.clone();
                                            alert
                                                .title(title.clone())
                                                .description(description.clone())
                                                .ok_text("Delete identity")
                                                .ok_variant(ButtonVariant::Danger)
                                                .show_cancel(true)
                                                .on_ok(move |_, _window, cx| {
                                                    entity_for_delete.update(cx, |this, cx| this.delete_identity(&path_for_delete, cx));
                                                    true
                                                })
                                        });
                                    }
                                })),
                        ),
                )
                .into_any_element()
        }));
    }

    let entity_for_create = entity.clone();
    let entity_for_import = entity.clone();
    group = group.item(SettingItem::render(move |_, _, _cx| {
        let entity_for_create = entity_for_create.clone();
        let entity_for_import = entity_for_import.clone();
        let backup_path = identity::find_official_backup();
        h_flex()
            .gap_2()
            .child(Button::new("create-identity").label("Create new identity").disabled(busy).on_click(move |_, window, cx| {
                // Both fields optional (see `identity::CertificateSubject`), so the created entities
                // start blank rather than pre-filled — matching the original `CertWizard`'s own
                // Name/Email page.
                let name_input = cx.new(|cx| InputState::new(window, cx).placeholder("Name (optional)"));
                let email_input = cx.new(|cx| InputState::new(window, cx).placeholder("Email (optional)"));
                let entity_for_create = entity_for_create.clone();

                // Fix: a plain `Dialog`'s `.on_ok(...)` alone renders no visible button (only wires
                // Enter) — `AlertDialog` builds a real footer from `.button_props(...)`/`.show_cancel`
                // and accepts arbitrary child content just like `Dialog` does, so it's used here in place
                // of `Dialog` even though this isn't a literal alert.
                window.open_alert_dialog(cx, move |alert, _window, _cx| {
                    let name_input = name_input.clone();
                    let email_input = email_input.clone();
                    let entity_for_create = entity_for_create.clone();
                    alert
                        .title("Create new identity")
                        .close_button(true)
                        .child(
                            v_flex()
                                .gap_3()
                                .child(v_flex().gap_1().child(div().text_sm().child("Name")).child(Input::new(&name_input)))
                                .child(v_flex().gap_1().child(div().text_sm().child("Email")).child(Input::new(&email_input))),
                        )
                        .button_props(DialogButtonProps::default().ok_text("Create").show_cancel(true))
                        .on_ok(move |_, _window, cx| {
                            let name = name_input.read(cx).value().to_string();
                            let email = email_input.read(cx).value().to_string();
                            let subject = identity::CertificateSubject {
                                common_name: (!name.trim().is_empty()).then_some(name),
                                email: (!email.trim().is_empty()).then_some(email),
                            };
                            entity_for_create.update(cx, |this, cx| this.create_identity(subject, cx));
                            true
                        })
                });
            }))
            .when_some(backup_path, |row, backup_path| {
                let entity_for_import = entity_for_import.clone();
                row.child(
                    Button::new("import-identity").label("Import from Mumble backup").disabled(busy).on_click(move |_, _, cx| {
                        let backup_path = backup_path.clone();
                        entity_for_import.update(cx, |this, cx| {
                            let imported = |error: Option<IdentityError>, _: &mut App| error.map(|e| format!("Unable to import backup: {e}"));
                            this.import_identity(backup_path, Zeroizing::default(), "imported".to_string(), imported, cx);
                        });
                    }),
                )
            })
            .child(
                // Mirrors `CertWizard::on_qpbImportFile_clicked` (`mumble/src/mumble/Cert.cpp`): a
                // native file picker, PKCS#12-only like the original (and like `import_official_backup`
                // itself — no bare-PEM path exists on either side). `PathPromptOptions` has no filter
                // field in this `gpui` version, so any file is accepted; `pkcs12::read` degrades
                // cleanly (a plain `IdentityError`, not a panic) on a non-PKCS12 file.
                Button::new("import-identity-file").label("Import from file...").disabled(busy).on_click(move |_, _window, cx| {
                    let entity_for_import = entity_for_import.clone();
                    let rx = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
                    cx.spawn(async move |cx| {
                        let Ok(Ok(Some(mut paths))) = rx.await else { return };
                        let Some(path) = paths.pop() else { return };
                        cx.update(|cx| import_from_picked_file(entity_for_import, path, cx));
                    })
                    .detach();
                }),
            )
            .into_any_element()
    }));

    SettingPage::new("Identity").icon(IconName::CircleUser).default_open(true).group(storage_group).group(group)
}

/// STEP 8 fix: the "Use system Keychain for saved passwords" toggle, moved here from
/// `ui::server_list::ServerListWindow` — a per-favorite storage toggle belongs next to every other
/// storage-location toggle (`identity_page`'s own), not inside the window used for actually picking a
/// server to connect to. Same shape as `identity_page`'s `storage_group` exactly, one level removed
/// (`Favorite` instead of `StoredIdentity`).
fn servers_page(this: &SettingsWindow, entity: Entity<SettingsWindow>, cx: &App) -> SettingPage {
    let entity_for_keychain_toggle = entity.clone();
    let storage_group = SettingGroup::new().title("Storage").item(
        SettingItem::new(
            "Use system Keychain",
            SettingField::switch(
                |cx: &App| Moving::of(cx).servers.unwrap_or(cx.global::<SettingsStore>().settings().use_keychain_for_servers),
                move |enabled: bool, cx: &mut App| {
                    entity_for_keychain_toggle.update(cx, |this, cx| this.move_servers(Move::To(enabled), cx));
                },
            ),
        )
        .disabled(Moving::of(cx).servers.is_some())
        .description(
            "Store each saved server's password and access tokens in the operating system's Keychain instead of settings.toml. Existing saved passwords are migrated immediately when you flip this switch, all at once. If even one fails (e.g. the Keychain isn't reachable), nothing is changed and the switch reverts, with an error shown on this page.",
        ),
    );

    let mut group = SettingGroup::new().title("Saved servers");
    if let Some(error) = this.servers_error.clone() {
        group = group.item(SettingItem::render(move |_, _, cx| div().text_sm().text_color(crate::ui::colors::status_text(cx.theme().danger, cx)).child(error.clone())));
    }
    group = group.item(SettingItem::render(|_, _, cx| {
        div()
            .text_sm()
            .text_color(cx.theme().muted_foreground)
            .child("Manage the saved server list itself from the \"Server\" menu's \"Connect...\" window.")
    }));

    SettingPage::new("Servers").icon(IconName::Globe).group(storage_group).group(group)
}

/// Gives each favorite the secrets of the one of `from` with the same id.
fn put_secrets_of<'a>(favorites: &mut [Favorite], from: impl Iterator<Item = &'a Favorite> + Clone) {
    for favorite in favorites {
        if let Some(from) = from.clone().find(|from| from.id == favorite.id) {
            favorite.take_secrets_of(from);
        }
    }
}

/// Cheap, dependency-free "unique enough for a default label" stamp — this project has no `chrono`
/// dependency and doesn't need one just for a default identity label a user can't even see again later
/// (see `identity::store`'s own doc: the label isn't round-tripped from the `.p12` file after creation).
fn chrono_like_label() -> String {
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
    format!("{nanos}")
}

/// `name` as a file name: what a file system or a shell could misread becomes a dash.
fn file_name_for(name: &str) -> String {
    let safe: String = name.chars().take(64).map(|c| if c.is_alphanumeric() || matches!(c, ' ' | '_' | '-') { c } else { '-' }).collect();
    match safe.trim() {
        "" => "identity".to_string(),
        safe => safe.to_string(),
    }
}

/// Asks where to put a copy of the identity at `path` and writes it there.
fn export_identity(entity: Entity<SettingsWindow>, path: std::path::PathBuf, suggested_name: &str, cx: &mut App) {
    let start_dir = directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()).unwrap_or_default();
    let destination = cx.prompt_for_new_path(&start_dir, Some(suggested_name));
    cx.spawn(async move |cx| {
        let destination = match destination.await {
            Ok(Ok(Some(destination))) => Ok(destination),
            Ok(Err(e)) => Err(format!("Unable to open the file chooser: {e}")),
            // Cancelled.
            Ok(Ok(None)) | Err(_) => return,
        };
        entity.update(cx, |this, cx| {
            match destination {
                Ok(destination) => this.export_identity(path, destination, cx),
                Err(error) => {
                    this.last_error = Some(error);
                    cx.notify();
                }
            }
        });
    })
    .detach();
}

/// Default label for an identity imported from an arbitrary user-picked file — derived from the
/// filename since there's no "backup"/"imported" convention to fall back on like the auto-detected
/// button has. Same round-trip caveat as `chrono_like_label`: see `identity::store`'s doc.
fn default_label_for_path(path: &std::path::Path) -> String {
    let stem = path.file_stem().and_then(|s| s.to_str()).filter(|s| !s.is_empty()).unwrap_or("identity");
    format!("imported-{stem}")
}

/// Drives the "Import from file..." button's flow after the native file picker returns a path: try
/// the empty password first (same convention as "Import from Mumble backup", the original client's
/// own default — `CertWizard::exportCert`'s `PKCS12_create(SSL_STRING(""), ...)`), and only if that
/// fails, prompt for a password with a `Dialog` (same pattern as `identity_page`'s "Create new
/// identity" and `chat.rs::handle_link_click`) and retry once with it.
fn import_from_picked_file(entity: Entity<SettingsWindow>, path: std::path::PathBuf, cx: &mut App) {
    let label = default_label_for_path(&path);

    let window = entity.downgrade();
    let (first_path, first_label) = (path.clone(), label.clone());
    let imported = move |error: Option<IdentityError>, cx: &mut App| {
        if let (Some(_), Some(entity)) = (error, window.upgrade()) {
            // The Settings window may be in the middle of an update.
            cx.defer(move |cx| ask_for_import_password(entity, path, label, cx));
        }
        None
    };
    entity.update(cx, |this, cx| this.import_identity(first_path, Zeroizing::default(), first_label, imported, cx));
}

/// Asks for the password of the identity file at `path`, and imports it with that one.
fn ask_for_import_password(entity: Entity<SettingsWindow>, path: std::path::PathBuf, label: String, cx: &mut App) {
    let Some(handle) = SettingsWindowState::handle(cx) else { return };
    let _ = handle.update(cx, |_, window, cx| {
        let password_input = cx.new(|cx| InputState::new(window, cx).placeholder("Password").masked(true));
        let entity = entity.clone();
        let path = path.clone();
        let label = label.clone();
        // Fix: see the "Create new identity" dialog's own comment above for why this is `AlertDialog`
        // rather than a plain `Dialog` — the latter renders no visible button on its own.
        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let password_input = password_input.clone();
            let entity = entity.clone();
            let path = path.clone();
            let label = label.clone();
            alert
                .title("Import from file")
                .close_button(true)
                .child(
                    v_flex()
                        .gap_3()
                        .child("This file needs a password to decrypt:")
                        // UX-05 (STEP 9.5): GPUI Kit's own eye toggle, named "Show password"/"Hide password".
                        .child(Input::new(&password_input).mask_toggle()),
                )
                .button_props(DialogButtonProps::default().ok_text("Import").show_cancel(true))
                .on_ok(move |_, _window, cx| {
                    let password = Zeroizing::new(password_input.read(cx).value().to_string());
                    let (path, label) = (path.clone(), label.clone());
                    let imported = |error: Option<IdentityError>, _: &mut App| error.map(|e| format!("Unable to import file: {e}"));
                    entity.update(cx, |this, cx| this.import_identity(path, password, label, imported, cx));
                    true
                })
        });
    });
}

fn audio_devices_page(this: &SettingsWindow, entity: Entity<SettingsWindow>) -> SettingPage {
    let mut group = SettingGroup::new().title("Devices");

    if this.audio_controller.is_none() {
        group = group.item(SettingItem::render(|_, _, cx| {
            div().text_sm().text_color(cx.theme().muted_foreground).child("No audio device available in this session.")
        }));
        return SettingPage::new("Audio Devices").icon(device_icon()).group(volume_group(this.net_bridge.clone())).group(group);
    }
    if let Some(error) = this.last_error.clone() {
        group = group.item(SettingItem::render(move |_, _, cx| div().text_sm().text_color(crate::ui::colors::status_text(cx.theme().danger, cx)).child(error.clone())));
    }

    let backend_options = dropdown_options_with_default_label(audio::device::available_host_names(), "Default backend");
    let controller_for_backend = this.audio_controller.clone().unwrap();
    let entity_for_backend = entity.clone();
    group = group.item(
        SettingItem::new(
            "Backend",
            SettingField::dropdown(
                backend_options,
                |cx: &App| {
                    let backend = cx.global::<SettingsStore>().settings().audio_backend.as_deref().map(audio::device::canonical_host_name);
                    device_setting_value(backend.as_deref())
                },
                move |value: SharedString, cx: &mut App| {
                    let name = device_setting_from_value(&value);
                    let controller = controller_for_backend.clone();
                    let entity = entity_for_backend.clone();
                    let result = controller.borrow_mut().set_backend(name.clone());
                    entity.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                cx.global_mut::<SettingsStore>().set_audio_backend(name);
                                this.last_error = None;
                            }
                            Err(e) => this.last_error = Some(format!("Unable to switch audio backend: {e}")),
                        }
                        cx.notify();
                    });
                },
            ),
        )
        .description("Audio backend ('host' in cpal terms) devices are opened through. Applied immediately. Most platforms only ever offer one."),
    );

    let controller_for_input = this.audio_controller.clone().unwrap();
    let entity_for_input = entity.clone();
    group = group.item(
        SettingItem::new(
            "Input (microphone)",
            device_field(
                "Input (microphone)",
                audio::device::list_input_device_names,
                |cx| cx.global::<SettingsStore>().settings().input_device.clone(),
                move |name, cx| {
                    let controller = controller_for_input.clone();
                    let entity = entity_for_input.clone();
                    let result = controller.borrow_mut().set_input_device(name.clone());
                    entity.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                cx.global_mut::<SettingsStore>().set_input_device(name);
                                this.last_error = None;
                            }
                            Err(e) => this.last_error = Some(format!("Unable to open input device: {e}")),
                        }
                        cx.notify();
                    });
                },
            ),
        )
        .description("Microphone capture device. Applied immediately."),
    );

    let controller_for_output = this.audio_controller.clone().unwrap();
    let entity_for_output = entity.clone();
    group = group.item(
        SettingItem::new(
            "Output (speakers)",
            device_field(
                "Output (speakers)",
                audio::device::list_output_device_names,
                |cx| cx.global::<SettingsStore>().settings().output_device.clone(),
                move |name, cx| {
                    let controller = controller_for_output.clone();
                    let entity = entity_for_output.clone();
                    let result = controller.borrow_mut().set_output_device(name.clone());
                    entity.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                cx.global_mut::<SettingsStore>().set_output_device(name);
                                this.last_error = None;
                            }
                            Err(e) => this.last_error = Some(format!("Unable to open output device: {e}")),
                        }
                        cx.notify();
                    });
                },
            ),
        )
        .description("If the channel count changes, a call already in progress stays on the previous mixer until reconnection."),
    );

    // STEP 7.5: Mono/Stereo capture — a fixed 2-option list, not device-derived, so this mirrors the
    // plain-enum dropdown idiom used by `voice_page`'s `ns_filter_field`/`quality_preset_field` rather
    // than the `dropdown_options_with_default_label`/`device_setting_value` sentinel-empty-string
    // convention the device/backend fields above use (there is no "system default" case here).
    let capture_channels_options =
        CAPTURE_CHANNELS_OPTIONS.iter().map(|(v, l)| (SharedString::from(*v), SharedString::from(*l))).collect();
    let controller_for_capture_channels = this.audio_controller.clone().unwrap();
    let entity_for_capture_channels = entity.clone();
    group = group.item(
        SettingItem::new(
            "Capture channels",
            SettingField::dropdown(
                capture_channels_options,
                |cx: &App| match cx.global::<SettingsStore>().settings().capture_channels {
                    CaptureChannels::Mono => SharedString::from("mono"),
                    CaptureChannels::Stereo => SharedString::from("stereo"),
                },
                move |value: SharedString, cx: &mut App| {
                    let mode = if value.as_ref() == "stereo" { CaptureChannels::Stereo } else { CaptureChannels::Mono };
                    let controller = controller_for_capture_channels.clone();
                    let entity = entity_for_capture_channels.clone();
                    let result = controller.borrow_mut().set_capture_channels(mode);
                    entity.update(cx, |this, cx| {
                        match result {
                            Ok(()) => {
                                cx.global_mut::<SettingsStore>().set_capture_channels(mode);
                                this.last_error = None;
                            }
                            Err(e) => this.last_error = Some(format!("Unable to switch capture channels: {e}")),
                        }
                        cx.notify();
                    });
                },
            ),
        )
        .description(
            "Stereo captures two channels from the microphone. Noise suppression/AGC/echo cancellation run independently on each channel. Applied immediately.",
        ),
    );

    // STEP 7.5: only shown while it's actually true (`AudioController::capture_duplicated_from_mono`,
    // recomputed on every device/mode change) — a one-channel device selected under `Stereo` still
    // captures (both channels carry the duplicated mono signal), but this is not real stereo separation.
    if this.audio_controller.as_ref().is_some_and(|c| c.borrow().capture_duplicated_from_mono()) {
        group = group.item(SettingItem::render(|_, _, cx| {
            div()
                .text_sm()
                .text_color(crate::ui::colors::status_text(cx.theme().warning, cx))
                .child("Stereo is selected, but the current input device only has one channel, so the same signal is duplicated into both channels. This is not real stereo separation.")
        }));
    }

    SettingPage::new("Audio Devices").icon(device_icon()).group(volume_group(this.net_bridge.clone())).group(group)
}

/// A dropdown to choose one of the devices that `list` finds, or the system default. They are looked for when the menu
/// opens, not each time the page is drawn: asking the system takes long, and the menu shows a device plugged in just before.
fn device_field(
    title: &'static str,
    list: fn(&cpal::Host) -> Vec<String>,
    saved: fn(&App) -> Option<String>,
    choose: impl Fn(Option<String>, &mut App) + 'static,
) -> SettingField<SharedString> {
    const DEFAULT: &str = "System default";
    let choose = Rc::new(choose);
    SettingField::render(move |options, _, cx| {
        let current = saved(cx);
        let label = SharedString::from(current.clone().unwrap_or_else(|| DEFAULT.to_string()));
        let choose = choose.clone();
        Button::new("btn")
            .debug_selector(move || format!("device-field-{title}"))
            .when(options.layout().is_vertical(), |button| button.w_full())
            .accessibility_label(format!("{title}: {label}"))
            .label(label)
            .dropdown_caret(true)
            .outline()
            .disabled(options.is_disabled())
            .with_size(options.size())
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, cx| {
                let devices = dropdown_options_with_default_label(list(&listing_host(cx)), DEFAULT);
                devices.into_iter().fold(menu, |menu, (value, label)| {
                    let (name, choose) = (device_setting_from_value(&value), choose.clone());
                    menu.item(PopupMenuItem::new(label).checked(name == current).on_click(move |_, _, cx| choose(name.clone(), cx)))
                })
            })
    })
}

/// The backend whose devices are listed: the chosen one, or the default if its name has gone stale (e.g. copied from another
/// machine). Opening a device still reports a stale name as an error (see [`audio::device::resolve_host`]).
fn listing_host(cx: &App) -> cpal::Host {
    let chosen = cx.global::<SettingsStore>().settings().audio_backend.as_deref();
    audio::device::resolve_host(chosen).unwrap_or_else(|_| cpal::default_host())
}

fn volume_group(net_bridge: Rc<NetworkBridge>) -> SettingGroup {
    SettingGroup::new().title("Volume").item(
        SettingItem::new("Output volume", output_volume_field(net_bridge)).description("The voices and the sounds of rumble."),
    )
}

/// The slider's state and the value it last showed or set.
struct SliderRow {
    slider: Entity<SliderState>,
    value: f32,
    _subscription: Subscription,
}

/// Applied while the slider moves, saved when it stops.
fn output_volume_field(net_bridge: Rc<NetworkBridge>) -> SettingField<SharedString> {
    volume_field(
        "Output volume",
        MAX_VOLUME,
        |cx| cx.global::<SettingsStore>().settings().output_volume,
        move |volume, _| net_bridge.output_volume().set(volume),
        |volume, cx| cx.global_mut::<SettingsStore>().set_output_volume(volume),
    )
}

/// A slider for a volume up to `max`. `apply` is called while it moves, `save` when it stops.
fn volume_field(
    name: &'static str,
    max: f32,
    saved: impl Fn(&App) -> f32 + 'static,
    apply: impl Fn(f32, &mut App) + Clone + 'static,
    save: impl Fn(f32, &mut App) + Clone + 'static,
) -> SettingField<SharedString> {
    let text = |percent| crate::ui::percent_text(percent / 100.0);
    let percent = move |cx: &App| saved(cx) * 100.0;
    slider_field(name, 0.0..=max * 100.0, 5.0, text, percent, move |percent, cx| apply(percent / 100.0, cx), move |percent, cx| save(percent / 100.0, cx))
}

/// A slider with its value as `text` beside it. `apply` is called while it moves, `save` when it stops.
pub(super) fn slider_field(
    name: &'static str,
    range: RangeInclusive<f32>,
    step: f32,
    text: fn(f32) -> String,
    saved: impl Fn(&App) -> f32 + 'static,
    apply: impl Fn(f32, &mut App) + Clone + 'static,
    save: impl Fn(f32, &mut App) + Clone + 'static,
) -> SettingField<SharedString> {
    SettingField::render(move |_, window, cx| {
        let current = saved(cx);
        let (apply, save, range) = (apply.clone(), save.clone(), range.clone());
        let state = window.use_keyed_state(name, cx, move |_, cx| {
            let slider = cx.new(|_| SliderState::new().min(*range.start()).max(*range.end()).step(step).default_value(current));
            let subscription = cx.subscribe(&slider, move |state: &mut SliderRow, _, event: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
                state.value = value.end();
                apply(state.value, cx);
                if matches!(event, SliderEvent::Release(_)) {
                    save(state.value, cx);
                }
                cx.notify();
            });
            SliderRow { slider, value: current, _subscription: subscription }
        });
        // The value can change elsewhere too, by a shortcut, but not while the slider moves: what it shows isn't saved yet.
        let last_saved = window.use_keyed_state(SharedString::from(format!("{name} saved")), cx, |_, _| current);
        if *last_saved.read(cx) != current {
            last_saved.update(cx, |saved, _| *saved = current);
            state.update(cx, |state, cx| {
                state.value = current;
                state.slider.update(cx, |slider, cx| slider.set_value(current, window, cx));
            });
        }
        let (slider, value) = (state.read(cx).slider.clone(), state.read(cx).value);
        h_flex()
            .gap_3()
            .w(px(260.))
            .child(Slider::new(&slider).accessibility_label(name))
            .child(div().w(px(44.)).flex_none().text_sm().text_right().child(text(value)))
    })
}

const CAPTURE_CHANNELS_OPTIONS: &[(&str, &str)] = &[("mono", "Mono"), ("stereo", "Stereo")];

/// `None` (system default, or STEP 7.4's "default/only backend") round-trips through a dropdown as an
/// empty-string sentinel value, paired with a "default" label — see `gpui_component::setting`'s
/// `SettingField::dropdown` doc: options are matched by exact `SharedString` equality against the
/// field's own value. Shared by the audio device fields and the STEP 7.4 backend field below — the
/// `Option<String>` round-trip is identical, only the default-label text differs. `pub(crate)`: STEP
/// 7.2's `ui::audio_wizard` reuses this trio for its own Devices screen instead of re-deriving the same
/// `Option<String>`-as-dropdown-value convention independently.
pub(crate) fn device_setting_value(name: Option<&str>) -> SharedString {
    name.unwrap_or("").into()
}

pub(crate) fn device_setting_from_value(value: &SharedString) -> Option<String> {
    if value.is_empty() { None } else { Some(value.to_string()) }
}

/// Builds `(value, label)` dropdown options from `names` (device names, or STEP 7.4's backend/host
/// names) with a leading empty-string-sentinel entry labeled `default_label` for the `None` case (see
/// [`device_setting_value`]).
pub(crate) fn dropdown_options_with_default_label(names: Vec<String>, default_label: &str) -> Vec<(SharedString, SharedString)> {
    let mut options = vec![(SharedString::from(""), SharedString::from(default_label.to_string()))];
    options.extend(names.into_iter().map(|n| (SharedString::from(n.clone()), SharedString::from(n))));
    options
}

/// No `IconName` variant covers a generic audio-device concept (verified against the full enum in
/// STEP 5.5 — see PLAN.md's UI/UX guidelines) — reuses the already-vendored `mic.svg` (STEP 6b, for the
/// roster's mute icon family) rather than adding a new SVG asset just for a page icon.
fn device_icon() -> Icon {
    Icon::empty().path("icons/rumble/mic.svg")
}

/// Unlike `identity_page`/`audio_devices_page`, most fields here don't need to mutate `SettingsWindow`
/// itself (no list to refresh, no `last_error` to set) — they write straight through `SettingsStore`/
/// `NetworkBridge`. The push-to-talk key binding itself lives on the dedicated "Shortcuts" page
/// (`shortcuts_page`), mirroring the original Mumble client's own split between an "Audio" page (mode
/// dropdown only) and a separate "Shortcuts" page for key bindings.
fn voice_page(this: &SettingsWindow, entity: Entity<SettingsWindow>, cx: &App) -> SettingPage {
    let net_bridge = this.net_bridge.clone();

    let mut transmit_group = SettingGroup::new()
        .title("Transmission")
        .item(transmit_mode_field(net_bridge.clone()))
        .item(vad_threshold_field(net_bridge.clone()));
    if let Some(vu_meter) = this.vu_meter.clone() {
        transmit_group = transmit_group.item(vu_meter_item(vu_meter, this.meter_place.clone()));
    }

    let priority_group = SettingGroup::new().title("Priority speaker").item(
        SettingItem::new(
            "Lower the others while I talk",
            SettingField::switch(
                |cx: &App| cx.global::<SettingsStore>().settings().voice_options.lower_others_with_priority,
                {
                    let net_bridge = net_bridge.clone();
                    move |enabled: bool, cx: &mut App| {
                        update_voice_options(&net_bridge, cx, |o| o.lower_others_with_priority = enabled);
                    }
                },
            ),
        )
        .description("When you are the priority speaker. While another priority speaker talks, the others are always lower."),
    );

    let listening_group = SettingGroup::new().title("Listened channels").item(
        SettingItem::new(
            "Lower listened channels while mine talks",
            SettingField::switch(
                |cx: &App| cx.global::<SettingsStore>().settings().voice_options.lower_listened_channels,
                {
                    let net_bridge = net_bridge.clone();
                    move |enabled: bool, cx: &mut App| {
                        update_voice_options(&net_bridge, cx, |o| o.lower_listened_channels = enabled);
                    }
                },
            ),
        )
        .description("Also while someone whispers to you. Each listened channel has its own volume in its menu, too."),
    );

    let whisper_group = SettingGroup::new().title("Whispers").item(
        SettingItem::new(
            "Whispers only from friends",
            SettingField::switch(|cx: &App| cx.global::<SettingsStore>().settings().voice_options.whispers_only_from_friends, {
                let net_bridge = net_bridge.clone();
                move |enabled: bool, cx: &mut App| update_voice_options(&net_bridge, cx, |o| o.whispers_only_from_friends = enabled)
            }),
        )
        .description("You do not hear the whispers of anybody else. Shouts to your channel are always heard."),
    );

    let quality_group = SettingGroup::new()
        .title("Quality & latency")
        .item(quality_preset_field(net_bridge.clone()))
        .item(custom_bitrate_field(net_bridge.clone(), cx))
        .item(custom_frame_duration_field(net_bridge.clone(), cx))
        .item(low_delay_mode_field(net_bridge.clone()));

    let processing_group = SettingGroup::new()
        .title("Audio processing")
        .item(sound_path_item(this.voice_options, this.sound_stage, entity))
        .item(SettingItem::new(
            "Echo cancellation",
            SettingField::switch(
                |cx: &App| cx.global::<SettingsStore>().settings().voice_options.aec_enabled,
                {
                    let net_bridge = net_bridge.clone();
                    move |enabled: bool, cx: &mut App| {
                        update_voice_options(&net_bridge, cx, |o| o.aec_enabled = enabled);
                    }
                },
            ),
        ))
        .item(ns_filter_field(net_bridge.clone()))
        .item(ns_level_field(net_bridge.clone(), cx))
        .item(SettingItem::new(
            "Automatic gain control",
            SettingField::switch(
                |cx: &App| cx.global::<SettingsStore>().settings().voice_options.agc_enabled,
                {
                    let net_bridge = net_bridge.clone();
                    move |enabled: bool, cx: &mut App| {
                        update_voice_options(&net_bridge, cx, |o| o.agc_enabled = enabled);
                    }
                },
            ),
        ))
        .item(
            SettingItem::new(
                "Maximum gain (dB)",
                number_field(
                    "agc-max-gain",
                    0.0,
                    90.0,
                    1.0,
                    |cx: &App| as_written(cx.global::<SettingsStore>().settings().voice_options.agc_max_gain_db),
                    {
                        let net_bridge = net_bridge.clone();
                        move |value: f64, cx: &mut App| {
                            update_voice_options(&net_bridge, cx, |o| o.agc_max_gain_db = value as f32);
                        }
                    },
                ),
            )
            .description("Maximum digital gain applied by the AGC before the limiter."),
        );

    let playback_group = SettingGroup::new().title("Receive buffering").item(jitter_buffer_margin_field(net_bridge.clone()));

    let loopback_group = loopback_test_group(net_bridge.clone(), cx);

    SettingPage::new("Voice")
        .icon(voice_icon())
        .group(transmit_group)
        .group(priority_group)
        .group(listening_group)
        .group(whisper_group)
        .group(quality_group)
        .group(processing_group)
        .group(playback_group)
        .group(loopback_group)
}

/// STEP 7.2: self-loopback ("echo test") — mirrors the original client's "Loopback" group box on its
/// Audio Output page (`AudioOutput.ui`'s `qgbLoopback`: a loop-mode combo + packet delay/loss sliders,
/// `AudioConfigDialog.cpp`). `rumble` only ever implements the `Local` loop mode (hear yourself,
/// replacing rather than supplementing whatever would otherwise be sent — see `audio::loopback`'s
/// module doc); the original's `Server` mode (round-trip a real send through the server) isn't part of
/// this STEP's ask. The two impairment sliders mirror `qsPacketDelay`/`qsPacketLoss`'s own ranges
/// exactly (0-100ms, 0-50%) and are disabled (not hidden — same "always show" precedent as the VAD
/// threshold/quality fields elsewhere on this page) while loopback itself is off.
fn loopback_test_group(net_bridge: Rc<NetworkBridge>, cx: &App) -> SettingGroup {
    let enabled = cx.global::<SettingsStore>().settings().loopback_options.enabled;

    SettingGroup::new()
        .title("Loopback test")
        .item(
            SettingItem::new(
                "Enable loopback",
                SettingField::switch(
                    |cx: &App| cx.global::<SettingsStore>().settings().loopback_options.enabled,
                    {
                        let net_bridge = net_bridge.clone();
                        move |enabled: bool, cx: &mut App| {
                            update_loopback_options(&net_bridge, cx, |o| o.enabled = enabled);
                        }
                    },
                ),
            )
            .description("Hear your own microphone through this device's speakers instead of sending it anywhere. While on, it replaces sending to a server. With voice activation, you hear only what it lets through."),
        )
        .item(
            SettingItem::new(
                "Simulated packet loss (%)",
                number_field(
                    "loopback-packet-loss",
                    0.0,
                    50.0,
                    1.0,
                    |cx: &App| (cx.global::<SettingsStore>().settings().loopback_options.packet_loss * 100.0).round() as f64,
                    {
                        let net_bridge = net_bridge.clone();
                        move |value: f64, cx: &mut App| {
                            update_loopback_options(&net_bridge, cx, |o| o.packet_loss = (value as f32 / 100.0).clamp(0.0, 1.0));
                        }
                    },
                ),
            )
            .disabled(!enabled)
            .description("Chance each looped frame is dropped entirely, for testing resilience to bad network conditions."),
        )
        .item(
            SettingItem::new(
                "Simulated max delay (ms)",
                number_field(
                    "loopback-max-delay",
                    0.0,
                    100.0,
                    1.0,
                    |cx: &App| cx.global::<SettingsStore>().settings().loopback_options.max_delay_ms as f64,
                    {
                        let net_bridge = net_bridge.clone();
                        move |value: f64, cx: &mut App| {
                            update_loopback_options(&net_bridge, cx, |o| o.max_delay_ms = value.max(0.0) as u32);
                        }
                    },
                ),
            )
            .disabled(!enabled)
            .description("Each looped frame is delayed by a random amount up to this, simulating network jitter."),
        )
}

/// A raw (untitled — `ui::vu_meter::VuMeter` draws its own per-bar labels) `SettingItem::render` row
/// with the place of the meter, or with the meter itself where the pages are drawn each time anyway.
fn vu_meter_item(vu_meter: Entity<VuMeter>, place: MeterPlace) -> SettingItem {
    SettingItem::render(move |_options, window, _cx| {
        if draws_pages_each_time(window) { vu_meter.clone().into_any_element() } else { place.reserve().into_any_element() }
    })
}

/// Applies `f` to a copy of the current persisted `LoopbackOptions`, then both persists it
/// (`SettingsStore`) and hot-applies it (`NetworkBridge::set_loopback_options`) — same shape as
/// `update_voice_options`, one level down.
fn update_loopback_options(net_bridge: &Rc<NetworkBridge>, cx: &mut App, f: impl FnOnce(&mut LoopbackOptions)) {
    let mut options = cx.global::<SettingsStore>().settings().loopback_options;
    f(&mut options);
    cx.global_mut::<SettingsStore>().set_loopback_options(options);
    net_bridge.set_loopback_options(options);
}

fn voice_icon() -> Icon {
    Icon::empty().path("icons/rumble/volume-2.svg")
}

/// STEP 9: dedicated key-binding page, mirroring the original Mumble client's structure
/// (`GlobalShortcutType`'s actions are all bound through the same general shortcut-recording mechanism,
/// on their own "Shortcuts" config page — `MainWindow.cpp`/`GlobalShortcut.cpp` — the "Audio" page there
/// has no key-binding field). One row per [`ShortcutAction`], in [`ShortcutAction::ALL`] order — a flat
/// list, no sub-grouping, since every row shares the exact same "click Record, press a combo" shape and
/// the action set is still small (see PLAN.md's STEP 9 entry for why it was scoped to seven actions; STEP 9.8 added "Clear chat log").
/// Capturing a combo already bound to a different action doesn't happen inline here — see
/// `make_shortcut_on_change`'s doc for the confirm-and-reassign flow.
fn shortcuts_page(this: &SettingsWindow, _entity: Entity<SettingsWindow>, cx: &App) -> SettingPage {
    // UX-04 (STEP 9.5, review F04d/F27): the instructions are said once for the group instead of on every
    // row, together with the window-focus limit (no global shortcuts yet, PLAN.md STEP 12).
    let follow_rumble = global_shortcuts::follow_rumble(cx);
    let reach = if follow_rumble && global_shortcuts::status(cx) == Status::On { "" } else { "Keys recorded here work only while the rumble window is in front. " };
    let mut group = SettingGroup::new().title("Key bindings").description(format!(
        "Select Record, then press the key combination. Esc cancels and keeps the previous binding; Clear removes it. {reach}Function keys (such as F8) also work while you type a message; other shortcuts don't.",
    ));
    for action in ShortcutAction::ALL {
        if let Some(key) = global_shortcuts::key_of(&GlobalAction::Shortcut(action), cx).filter(|_| !follow_rumble) {
            group = group.item(SettingItem::new(action.label(), desktop_key_field(key)));
            continue;
        }
        let capture = this.shortcut_captures.get(&action).expect("every ShortcutAction has a capture entity, built in SettingsWindow::new").clone();
        group = group.item(SettingItem::new(action.label(), SettingField::render(move |_options, _window, _cx| capture.clone())));
    }

    SettingPage::new("Shortcuts").icon(shortcuts_icon()).group(everywhere_group(cx)).group(group).group(target_keys_group(this, cx))
}

/// The shortcuts that work while another program is in front (STEP 12).
fn everywhere_group(cx: &App) -> SettingGroup {
    let status = global_shortcuts::status(cx);
    let switch = SettingField::switch(
        |cx: &App| cx.global::<SettingsStore>().settings().global_shortcuts,
        |wanted: bool, cx: &mut App| cx.global_mut::<SettingsStore>().set_global_shortcuts(wanted),
    );
    let can_configure = global_shortcuts::can_configure(cx);
    let description: SharedString = match status {
        Status::Off if global_shortcuts::follow_rumble(cx) => {
            "Push-to-talk and the others work without the rumble window too. Other programs then no longer get these keys.".into()
        }
        Status::Asking | Status::On if global_shortcuts::follow_rumble(cx) => {
            let missed = match global_shortcuts::missed(cx)[..] {
                [] => String::new(),
                ref actions => format!(" Another program already has the key for: {}.", actions.join(", ")),
            };
            format!("The keys below work in every program, and other programs no longer get them. Keys that type text work only in the rumble window.{missed}").into()
        }
        status => desktop_description(status, can_configure).into(),
    };
    let item = SettingItem::new("Use shortcuts in other programs", switch).description(description).disabled(status == Status::Unavailable);
    let group = SettingGroup::new().title("Other programs").item(item);
    if !can_configure {
        return group;
    }
    group.item(SettingItem::render(|_, _, _| {
        h_flex().child(Button::new("configure-global-shortcuts").small().label("Change the keys…").on_click(|_, _, cx| global_shortcuts::configure(cx)))
    }))
}

/// Where the shortcuts stand on a desktop that has the keys.
fn desktop_description(status: Status, can_configure: bool) -> &'static str {
    match status {
        Status::Unavailable => "This desktop does not offer shortcuts that work in other programs.",
        Status::Off => "Push-to-talk and the others work without the rumble window too. Your desktop asks you to confirm the keys.",
        Status::Asking => "Confirm the keys in the dialog of your desktop.",
        Status::On if can_configure => "Your desktop holds these keys. For push-to-talk choose one without Ctrl, Alt or Shift.",
        Status::On => {
            "Your desktop holds these keys. To change them, open its settings and look for rumble among the apps. For push-to-talk choose one without Ctrl, Alt or Shift."
        }
        Status::Refused => "The keys were not confirmed. Turn this on to be asked again.",
        Status::Failed => "Your desktop could not set the keys. Turn this off and on to try again.",
    }
}

/// The desktop's key for an action, which only the desktop can change.
fn desktop_key_field(key: &str) -> SettingField<SharedString> {
    let key = SharedString::from(key.to_string());
    SettingField::render(move |_, _, cx| {
        h_flex()
            .gap_2()
            .items_center()
            .child(div().px_2().py_1().rounded_md().border_1().border_color(cx.theme().border).bg(cx.theme().muted).text_sm().child(key.clone()))
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child("In every program"))
    })
}

/// The keys that whisper, shout, listen and join.
fn target_keys_group(this: &SettingsWindow, cx: &App) -> SettingGroup {
    let keys = &cx.global::<SettingsStore>().settings().target_keys;
    let mut group = SettingGroup::new().title("Users and channels").description("Keys to whisper to users, shout to a channel, listen to one or join it.");
    for (index, key) in keys.iter().enumerate() {
        let desktop_key = global_shortcuts::key_of(&GlobalAction::Target(key.id.clone()), cx);
        let combo = desktop_key.map_or_else(|| format_combo(&key.combo), |key| key.to_string().into());
        let roster = this.roster.clone();
        let buttons = SettingField::render(move |_, _, cx| {
            let roster = roster.clone();
            h_flex()
                .gap_2()
                .items_center()
                .child(div().px_2().py_1().rounded_md().border_1().border_color(cx.theme().border).bg(cx.theme().muted).text_sm().child(combo.clone()))
                .child(Button::new(("edit-key", index)).small().label("Edit…").on_click(move |_, window, cx| {
                    open_target_key_dialog(Start::Edit(index), roster.clone(), window, cx);
                }))
                .child(Button::new(("remove-key", index)).small().ghost().label("Remove").on_click(move |_, _, cx| {
                    cx.global_mut::<SettingsStore>().remove_target_key(index);
                }))
        });
        let item = SettingItem::new(key.action.label(), buttons);
        group = group.item(match key.action.server() {
            Some(server) => item.description(format!("On {server}")),
            None => item,
        });
    }
    let roster = this.roster.clone();
    group.item(SettingItem::render(move |_, _, _| {
        let roster = roster.clone();
        h_flex().child(Button::new("add-key").small().label("Add…").on_click(move |_, window, cx| open_target_key_dialog(Start::New, roster.clone(), window, cx)))
    }))
}

/// No `IconName` variant covers a keyboard/shortcuts concept (checked against the full enum, same as
/// `device_icon`'s note) — vendors a Lucide-style `keyboard.svg`, matching the stroke/viewBox
/// conventions of the icons already vendored in STEP 7.1.
fn shortcuts_icon() -> Icon {
    Icon::empty().path("icons/rumble/keyboard.svg")
}

/// User-visible text of the Force TCP switch's description, upstream's tooltip in short.
const FORCE_TCP_DESCRIPTION: &str =
    "Use only TCP to talk to the server. More overhead, and a lost packet causes a noticeable pause; use it only if UDP does not work.";

const PING_DESCRIPTION: &str =
    "While the server list is open, asks your saved servers for them. Each server sees your IP address. Force TCP mode turns this off.";

fn notices(cx: &App) -> &NoticeSettings {
    &cx.global::<SettingsStore>().settings().notices
}

fn change_notices(cx: &mut App, change: impl FnOnce(&mut NoticeSettings)) {
    cx.global_mut::<SettingsStore>().change_notices(change);
}

/// What rumble tells about, and how.
fn notifications_page() -> SettingPage {
    let volume = volume_field(
        "Volume of the sounds",
        1.0,
        |cx| notices(cx).volume,
        |_, _| {},
        |volume, cx| change_notices(cx, |notices| notices.volume = volume),
    );
    let quiet = SettingField::switch(|cx: &App| notices(cx).quiet_in_a_crowd, |on: bool, cx: &mut App| change_notices(cx, |notices| notices.quiet_in_a_crowd = on));
    let crowd = number_field("crowd", 1.0, 1000.0, 1.0, |cx: &App| f64::from(notices(cx).crowd), |value: f64, cx: &mut App| {
        // Within the limits just given.
        change_notices(cx, |notices| notices.crowd = value as u32);
    });
    let sounds = SettingGroup::new()
        .title("Sounds")
        .item(SettingItem::new("Volume", volume).description("Of the sounds of rumble only, not of the voices."))
        .item(SettingItem::new("Quiet on a full server", quiet).description("People coming and going make no sound while many are connected. Friends still do."))
        .item(SettingItem::new("Full above this number of users", crowd));
    let show_text = SettingField::switch(|cx: &App| notices(cx).show_message_text, |on: bool, cx: &mut App| change_notices(cx, |notices| notices.show_message_text = on));
    let desktop = SettingGroup::new()
        .title("Desktop notifications")
        .description("They come only while rumble is not in front.")
        .item(SettingItem::new("Show the text of messages", show_text).description("It may be seen on the lock screen. Otherwise only who wrote is shown."));
    let events = SettingGroup::new().title("Events").item(SettingItem::render(|_, _, cx| events_table(cx)));
    SettingPage::new("Notifications").icon(Icon::empty().path("icons/rumble/bell.svg")).group(events).group(sounds).group(desktop)
}

/// A row for each kind of event with a switch for each way of telling about it, or nothing where there is no such way.
fn events_table(cx: &App) -> impl IntoElement {
    const COLUMN: f32 = 68.;
    type Set = fn(&mut Ways, bool);
    let head = h_flex().gap_2().text_sm().text_color(cx.theme().muted_foreground).child(div().flex_1());
    let head = head.children(["Chat", "Sound", "Desktop"].map(|name| div().w(px(COLUMN)).flex_none().text_center().child(name)));
    let rows = NoticeKind::ALL.map(|kind| {
        let (on, offered) = (notices(cx).ways(kind), kind.offered());
        let ways: [(&str, bool, bool, Set); 3] = [
            ("chat", offered.chat, on.chat, |ways, on| ways.chat = on),
            ("sound", offered.sound, on.sound, |ways, on| ways.sound = on),
            ("desktop", offered.desktop, on.desktop, |ways, on| ways.desktop = on),
        ];
        let switches = ways.map(|(name, offered, on, set)| {
            let switch = offered.then(|| {
                let id = format!("notice-{kind:?}-{name}");
                Switch::new(SharedString::from(id)).checked(on).accessibility_label(format!("{}, {name}", kind.label())).on_click(move |on, _, cx| {
                    change_notices(cx, |notices| {
                        let mut ways = notices.ways(kind);
                        set(&mut ways, *on);
                        notices.set_ways(kind, ways);
                    });
                })
            });
            h_flex().w(px(COLUMN)).flex_none().justify_center().children(switch)
        });
        h_flex().gap_2().child(div().flex_1().min_w_0().text_sm().child(kind.label())).children(switches)
    });
    v_flex().w_full().gap_3().child(head).children(rows)
}

/// WP-R02 part 2 (R-D4): the Network page, as upstream's Network settings, with a "Connection" group
/// holding Force TCP mode (upstream's "Force TCP mode", `bTCPCompat`). Also the later home of QoS
/// (`MISSING_FEATURES.md`). A change is saved and applied at once to the running connection (R-D5):
/// voice moves to the TCP tunnel and UDP pings stop, or the UDP probe restarts.
fn network_page(this: &SettingsWindow) -> SettingPage {
    let net_bridge = this.net_bridge.clone();
    let net_bridge_for_reconnect = this.net_bridge.clone();
    let reconnect = SettingItem::new(
        "Reconnect automatically",
        SettingField::switch(|cx: &App| cx.global::<SettingsStore>().settings().auto_reconnect, move |enabled: bool, cx: &mut App| {
            cx.global_mut::<SettingsStore>().set_auto_reconnect(enabled);
            net_bridge_for_reconnect.set_auto_reconnect(enabled);
        }),
    )
    .description("When the connection to a server is lost, tries again until it is back.");
    let connection_group = SettingGroup::new().title("Connection").item(reconnect).item(
        SettingItem::new(
            "Force TCP mode",
            SettingField::switch(|cx: &App| cx.global::<SettingsStore>().settings().force_tcp, move |enabled: bool, cx: &mut App| {
                cx.global_mut::<SettingsStore>().set_force_tcp(enabled);
                net_bridge.set_force_tcp(enabled);
            }),
        )
        .description(FORCE_TCP_DESCRIPTION),
    );
    let ping = SettingItem::new(
        "Show users and latency",
        SettingField::switch(|cx: &App| cx.global::<SettingsStore>().settings().ping_saved_servers, |enabled: bool, cx: &mut App| {
            cx.global_mut::<SettingsStore>().set_ping_saved_servers(enabled);
        }),
    )
    .description(PING_DESCRIPTION);
    let server_list_group = SettingGroup::new().title("Server list").item(ping);
    SettingPage::new("Network").icon(Icon::empty().path("icons/rumble/cable.svg")).group(connection_group).group(server_list_group)
}

/// STEP 9 follow-up: snapshot of every theme name considered "bundled" (`ThemeRegistry`'s own 2
/// defaults plus `ui::assets::BUILTIN_THEME_JSONS`), for the theme picker's "Bundled themes"/"User
/// themes" sections — a plain `Global` rather than something recomputed on demand, since re-parsing
/// `BUILTIN_THEME_JSONS` on every Appearance page render would need a new `serde_json` dependency this
/// crate doesn't otherwise have, for no real benefit over just snapshotting the registry's own name set
/// once. Never touched again after `snapshot_bundled_theme_names` — a theme not in this set at
/// render time is a user theme, full stop, whether it was loaded before or after the snapshot was taken.
#[derive(Default)]
struct BundledThemeNames(BTreeSet<SharedString>);
impl Global for BundledThemeNames {}

/// Must be called once, right after loading the bundled themes and **before** [`load_user_themes`] —
/// loading order here is load-bearing, not just incidental: anything not in this snapshot when the
/// Appearance page later renders is treated as a user theme.
pub(crate) fn snapshot_bundled_theme_names(cx: &mut App) {
    let names = ThemeRegistry::global(cx).themes().keys().cloned().collect();
    cx.set_global(BundledThemeNames(names));
}

/// STEP 9 follow-up: the user's own custom-theme drop folder, a sibling of `settings.toml` (same
/// `directories::ProjectDirs` config dir every other per-user rumble file already uses).
pub(crate) fn user_themes_dir() -> Option<std::path::PathBuf> {
    let (qualifier, organization, application) = crate::app_identity::PROJECT_DIRS_IDENTIFIER;
    let project_dirs = directories::ProjectDirs::from(qualifier, organization, application)?;
    Some(project_dirs.config_dir().join("themes"))
}

/// Scans [`user_themes_dir`] for `*.json` files and loads each into `ThemeRegistry`. Called once at
/// startup and again every time the Settings window opens (`SettingsWindow::new`) — a theme dropped in
/// while `rumble` isn't running, or while it's running with Settings closed, shows up the next time the
/// Appearance page is visited, no restart needed (no filesystem watcher, unlike STEP 5.9's now-removed
/// `watch_dir` — a fresh scan on every Settings-open is simple, cheap, and doesn't depend on a runtime
/// path resolved the wrong way, the exact bug that `include_str!`-based bundled-theme loading just
/// fixed). Creates the directory itself (best-effort) if it doesn't exist yet, so [`user_themes_dir`]
/// always has somewhere real to point "Open themes folder" at. A file that fails to read or parse is
/// logged and skipped, not fatal to the rest — same "one bad entry doesn't take down the others"
/// precedent as `identity::IdentityStore::list`.
pub(crate) fn load_user_themes(cx: &mut App) {
    let Some(dir) = user_themes_dir() else { return };
    if let Err(e) = std::fs::create_dir_all(&dir) {
        tracing::warn!("failed to create the user themes directory: {e}");
        return;
    }
    load_themes_from_dir(&dir, cx);
}

/// The actual directory scan, split out from [`load_user_themes`] so it's testable against a temp
/// directory instead of the real per-user config path (same "swap in a fixture path" rationale as
/// `state::SettingsStore::at`/`identity::IdentityStore::at`).
fn load_themes_from_dir(dir: &std::path::Path, cx: &mut App) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("json") {
            continue;
        }
        match std::fs::read_to_string(&path) {
            Ok(content) => {
                if let Err(e) = ThemeRegistry::global_mut(cx).load_themes_from_str(&content) {
                    tracing::warn!("ignored invalid user theme file {}: {e}", path.display());
                }
            }
            Err(e) => tracing::warn!("failed to read user theme file {}: {e}", path.display()),
        }
    }
}

/// The theme shown in `mode`: the one chosen for it, or the default one.
fn theme_for(mode: ThemeMode, cx: &App) -> Rc<ThemeConfig> {
    let settings = cx.global::<SettingsStore>().settings();
    let registry = ThemeRegistry::global(cx);
    let (chosen, default) = match mode {
        ThemeMode::Light => (&settings.light_theme, registry.default_light_theme()),
        ThemeMode::Dark => (&settings.dark_theme, registry.default_dark_theme()),
    };
    let chosen = chosen.as_deref().and_then(|name| registry.themes().get(name));
    chosen.filter(|theme| theme.mode == mode).unwrap_or(default).clone()
}

/// Shows the chosen theme: at the start, once all themes are loaded, and when a choice changes.
///
/// `gpui-component` has a theme for light and one for dark, and takes the other one when the desktop changes. It has the
/// same one twice while the choice is light or dark, so that such a change makes no difference.
pub(crate) fn apply_theme(window: Option<&mut Window>, cx: &mut App) {
    let (light, dark) = match cx.global::<SettingsStore>().settings().theme_mode {
        ThemeModeChoice::System => (theme_for(ThemeMode::Light, cx), theme_for(ThemeMode::Dark, cx)),
        ThemeModeChoice::Light => (theme_for(ThemeMode::Light, cx), theme_for(ThemeMode::Light, cx)),
        ThemeModeChoice::Dark => (theme_for(ThemeMode::Dark, cx), theme_for(ThemeMode::Dark, cx)),
    };
    let theme = Theme::global_mut(cx);
    theme.light_theme = light;
    theme.dark_theme = dark;
    Theme::sync_system_appearance(window, cx);
}

/// Keeps the theme of somebody who chose it when there was only one choice, which did not follow the desktop. A theme that is
/// not there, because its file is missing, may come back at a later start.
pub(crate) fn adopt_earlier_theme(cx: &mut App) {
    let Some(name) = cx.global::<SettingsStore>().settings().theme_name.clone() else { return };
    let Some(mode) = ThemeRegistry::global(cx).themes().get(name.as_str()).map(|theme| theme.mode) else { return };
    let store = cx.global_mut::<SettingsStore>();
    match mode {
        ThemeMode::Light => {
            store.set_light_theme(Some(name));
            store.set_theme_mode(ThemeModeChoice::Light);
        }
        ThemeMode::Dark => {
            store.set_dark_theme(Some(name));
            store.set_theme_mode(ThemeModeChoice::Dark);
        }
    }
}

const THEME_MODE_OPTIONS: [(ThemeModeChoice, &str, &str); 3] = [
    (ThemeModeChoice::System, "system", "Follow system"),
    (ThemeModeChoice::Light, "light", "Light"),
    (ThemeModeChoice::Dark, "dark", "Dark"),
];

fn theme_mode_field() -> SettingItem {
    SettingItem::new(
        "Mode",
        SettingField::dropdown(
            THEME_MODE_OPTIONS.iter().map(|(_, key, label)| (SharedString::from(*key), SharedString::from(*label))).collect(),
            |cx: &App| {
                let present = cx.global::<SettingsStore>().settings().theme_mode;
                THEME_MODE_OPTIONS.iter().find(|(choice, ..)| *choice == present).map(|(_, key, _)| SharedString::from(*key)).unwrap_or_default()
            },
            |key: SharedString, cx: &mut App| {
                if let Some((choice, ..)) = THEME_MODE_OPTIONS.iter().find(|(_, option, _)| *option == key.as_ref()) {
                    cx.global_mut::<SettingsStore>().set_theme_mode(*choice);
                    apply_theme(None, cx);
                }
            },
        ),
    )
}

/// The choice of the theme for `mode`. Not a `SettingField::dropdown`, which has no sections: this is the same button and
/// menu, with the bundled themes apart from the user's own.
fn theme_field(mode: ThemeMode, themes: &Themes, cx: &App) -> SettingItem {
    let (title, id) = match mode {
        ThemeMode::Light => ("Light theme", "light-theme-picker"),
        ThemeMode::Dark => ("Dark theme", "dark-theme-picker"),
    };
    let present = theme_for(mode, cx).name.clone();
    let [bundled, user] = [&themes.bundled, &themes.user]
        .map(|themes| themes.iter().filter(|(_, theme_mode)| *theme_mode == mode).map(|(name, _)| name.clone()).collect::<Vec<_>>());

    SettingItem::new(
        title,
        SettingField::render(move |options, _window, _cx| {
            let (present, bundled, user) = (present.clone(), bundled.clone(), user.clone());
            Button::new(id)
                .when(options.layout().is_vertical(), |this| this.w_full())
                .label(present.clone())
                .dropdown_caret(true)
                .outline()
                .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
                    let mut menu = menu.label("Bundled themes");
                    for name in &bundled {
                        menu = menu.item(theme_menu_item(mode, name.clone(), &present));
                    }
                    if !user.is_empty() {
                        menu = menu.separator().label("User themes");
                        for name in &user {
                            menu = menu.item(theme_menu_item(mode, name.clone(), &present));
                        }
                    }
                    // Without this, what does not fit on the screen cannot be reached.
                    menu.scrollable(true)
                })
        }),
    )
}

/// One theme in the menu of [`theme_field`].
fn theme_menu_item(mode: ThemeMode, name: SharedString, present: &SharedString) -> PopupMenuItem {
    PopupMenuItem::new(name.clone()).checked(name == *present).on_click(move |_, window, cx| {
        let store = cx.global_mut::<SettingsStore>();
        match mode {
            ThemeMode::Light => store.set_light_theme(Some(name.to_string())),
            ThemeMode::Dark => store.set_dark_theme(Some(name.to_string())),
        }
        apply_theme(Some(window), cx);
    })
}

/// The names of the themes to choose from, each with whether it is light or dark.
#[derive(Default)]
struct Themes {
    bundled: Vec<(SharedString, ThemeMode)>,
    user: Vec<(SharedString, ThemeMode)>,
}

impl Themes {
    fn of(cx: &App) -> Self {
        let bundled = &cx.global::<BundledThemeNames>().0;
        let themes = ThemeRegistry::global(cx).sorted_themes().into_iter().map(|theme| (theme.name.clone(), theme.mode));
        let (bundled, user) = themes.partition(|(name, _)| bundled.contains(name));
        Self { bundled, user }
    }
}

/// STEP 9 follow-up: opens [`user_themes_dir`] in the OS's default file manager
/// (`gpui::App::reveal_path` — the XDG desktop portal's `OpenDirectoryRequest` on Linux, Finder on
/// macOS, Explorer on Windows) so dropping in a custom theme JSON doesn't require knowing/typing the
/// path by hand.
fn open_themes_folder_item() -> SettingItem {
    SettingItem::render(|_options, _window, _cx| {
        Button::new("open-themes-folder").small().label("Open themes folder").icon(IconName::FolderOpen).on_click(|_, _window, cx| {
            if let Some(dir) = user_themes_dir() {
                cx.reveal_path(&dir);
            }
        })
    })
    .description("Drop your own theme JSON files here. They are rescanned every time Settings opens.")
}

/// STEP 9: theme picker + window-behavior toggles — the "preferenze UI" third of this STEP's scope (the
/// other two are the Shortcuts page above and `SettingsStore`'s own corrupt-config handling, which has
/// no UI). "Always on top" was planned here too but turned out infeasible with the current `gpui`
/// version (no live-togglable primitive, and Wayland's `xdg-shell` has no such concept for a normal
/// top-level window at all) — logged in `MISSING_FEATURES.md` instead of shipping a toggle that would
/// silently do nothing.
fn appearance_page(this: &SettingsWindow, _entity: Entity<SettingsWindow>, cx: &App) -> SettingPage {
    // Only what makes a difference now.
    let modes: &[ThemeMode] = match cx.global::<SettingsStore>().settings().theme_mode {
        ThemeModeChoice::System => &[ThemeMode::Light, ThemeMode::Dark],
        ThemeModeChoice::Light => &[ThemeMode::Light],
        ThemeModeChoice::Dark => &[ThemeMode::Dark],
    };
    let theme_group = SettingGroup::new()
        .title("Theme")
        .item(theme_mode_field())
        .items(modes.iter().map(|mode| theme_field(*mode, &this.themes, cx)))
        .item(open_themes_folder_item());
    let messages = SettingItem::new(
        "Messages",
        SettingField::dropdown(
            CHAT_LAYOUT_OPTIONS.iter().map(|(_, key, label)| (SharedString::from(*key), SharedString::from(*label))).collect(),
            |cx: &App| {
                let present = cx.global::<SettingsStore>().settings().chat_layout;
                CHAT_LAYOUT_OPTIONS.iter().find(|(choice, ..)| *choice == present).map(|(_, key, _)| SharedString::from(*key)).unwrap_or_default()
            },
            |key: SharedString, cx: &mut App| {
                if let Some((choice, ..)) = CHAT_LAYOUT_OPTIONS.iter().find(|(_, option, _)| *option == key.as_ref()) {
                    cx.global_mut::<SettingsStore>().set_chat_layout(*choice);
                }
            },
        ),
    )
    .description("\"Text\" shows one message below the other over the full width, without bubbles.");
    let chat_group = SettingGroup::new().title("Chat").item(messages);

    let tray_icon = SettingItem::new(
        "Show an icon in the system tray",
        SettingField::switch(
            |cx: &App| cx.global::<SettingsStore>().settings().show_tray_icon,
            |enabled: bool, cx: &mut App| cx.global_mut::<SettingsStore>().set_show_tray_icon(enabled),
        ),
    )
    .description(if tray::is_displayed(cx) {
        "Shows whether you are muted, deafened or talking, and has the most used commands in its menu."
    } else {
        "This desktop shows no such icons at the moment. On GNOME they need the extension \"AppIndicator and KStatusNotifierItem Support\"."
    });
    let closing = SettingItem::new(
        "Closing the window while connected",
        SettingField::dropdown(
            CLOSING_OPTIONS.iter().map(|(_, key, label)| (SharedString::from(*key), SharedString::from(*label))).collect(),
            |cx: &App| {
                let present = cx.global::<SettingsStore>().settings().closing_while_connected;
                CLOSING_OPTIONS.iter().find(|(choice, ..)| *choice == present).map(|(_, key, _)| SharedString::from(*key)).unwrap_or_default()
            },
            |key: SharedString, cx: &mut App| {
                if let Some((choice, ..)) = CLOSING_OPTIONS.iter().find(|(_, option, _)| *option == key.as_ref()) {
                    cx.global_mut::<SettingsStore>().set_closing_while_connected(*choice);
                }
            },
        ),
    )
    .description("\"Keep running\" leaves rumble in the background, without a window. Start it again to get the window back.");
    let behavior_group = SettingGroup::new().title("Window behavior").item(closing).item(tray_icon);

    SettingPage::new("Appearance").icon(IconName::Palette).group(theme_group).group(chat_group).group(behavior_group)
}

const CHAT_LAYOUT_OPTIONS: [(ChatLayout, &str, &str); 2] = [(ChatLayout::Bubbles, "bubbles", "Bubbles"), (ChatLayout::Text, "text", "Text")];

const CLOSING_OPTIONS: [(ClosingWhileConnected, &str, &str); 3] = [
    (ClosingWhileConnected::Ask, "ask", "Ask"),
    (ClosingWhileConnected::KeepRunning, "keep-running", "Keep running"),
    (ClosingWhileConnected::Quit, "quit", "Disconnect and quit"),
];

/// Applies `f` to a copy of the current persisted `VoiceOptions`, then both persists it
/// (`SettingsStore`) and hot-applies it (`NetworkBridge::set_voice_options`) — shared by every DSP
/// field on the "Voice" page (and, `pub(crate)`, by `ui::audio_wizard`'s own voice-option fields — same
/// reuse precedent as the device-dropdown helpers below) so each one only needs to say which single
/// field it changes.
pub(crate) fn update_voice_options(net_bridge: &Rc<NetworkBridge>, cx: &mut App, f: impl FnOnce(&mut VoiceOptions)) {
    let mut options = cx.global::<SettingsStore>().settings().voice_options;
    f(&mut options);
    cx.global_mut::<SettingsStore>().set_voice_options(options);
    net_bridge.set_voice_options(options);
}

/// A row's [`NumberField`]. `key` names it: the field keeps its focus and an unfinished number when the page is drawn again.
fn number_field(
    key: &'static str,
    min: f64,
    max: f64,
    step: f64,
    value: impl Fn(&App) -> f64 + Clone + 'static,
    set_value: impl Fn(f64, &mut App) + Clone + 'static,
) -> SettingField<SharedString> {
    SettingField::render(move |options, window, cx| {
        let field = window.use_keyed_state(SharedString::from(key), cx, |window, cx| {
            NumberField::new(min..=max, step, value.clone(), set_value.clone(), window, cx)
        });
        field.update(cx, |field, _| field.set_disabled(options.is_disabled()));

        // The row gives this column no width of its own (`gpui_component::setting::SettingItem::render_item`), and a wide window
        // would shrink it to almost nothing: a flex item does not go below its `min_w`.
        div().debug_selector(|| format!("number-field-{key}")).min_w(px(140.)).child(field)
    })
}

/// The three transmit-mode dropdown options — shared by this page's own `transmit_mode_field` and
/// `ui::audio_wizard`'s equivalent dropdown (`pub(crate)`, same reuse precedent as `device_setting_value`/
/// `device_setting_from_value`/`dropdown_options_with_default_label` below, instead of forking a second
/// copy the way this constant and the three functions after it used to be forked).
pub(crate) const TRANSMIT_MODE_OPTIONS: &[(&str, &str)] = &[("ptt", "Push-to-talk"), ("voice", "Voice activation (VAD)"), ("continuous", "Continuous")];

/// [`TRANSMIT_MODE_OPTIONS`] as the `(value, label)` pairs `SettingField::dropdown`/`ui::audio_wizard`'s
/// hand-built dropdown both need.
pub(crate) fn transmit_mode_options() -> Vec<(SharedString, SharedString)> {
    TRANSMIT_MODE_OPTIONS.iter().map(|(value, label)| (SharedString::from(*value), SharedString::from(*label))).collect()
}

/// Maps a `TransmitMode` to its dropdown key.
pub(crate) fn transmit_mode_key(mode: TransmitMode) -> &'static str {
    match mode {
        TransmitMode::Ptt => "ptt",
        TransmitMode::Voice => "voice",
        TransmitMode::Continuous => "continuous",
    }
}

/// Maps a dropdown key back to a `TransmitMode`.
pub(crate) fn transmit_mode_from_key(key: &str) -> TransmitMode {
    match key {
        "voice" => TransmitMode::Voice,
        "continuous" => TransmitMode::Continuous,
        _ => TransmitMode::Ptt,
    }
}

fn transmit_mode_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    SettingItem::new(
        "Mode",
        SettingField::dropdown(
            transmit_mode_options(),
            |cx: &App| SharedString::from(transmit_mode_key(cx.global::<SettingsStore>().settings().voice_options.transmit_mode)),
            // STEP 7.6 (Bug 1 fix): `vad_threshold` is now an independent `VoiceOptions` field (see
            // `net::voice::TransmitMode`'s doc) — this setter no longer needs to preserve/thread a
            // threshold through mode switches, it just sets the mode.
            move |value: SharedString, cx: &mut App| {
                update_voice_options(&net_bridge, cx, |o| o.transmit_mode = transmit_mode_from_key(value.as_ref()));
            },
        ),
    )
    .description("How rumble decides whether to send captured audio. Applied immediately, even during an active call.")
}

/// STEP 7.2: mirrors the original client's `Settings::iJitterBufferSize` slider (1-5, 10ms units —
/// `AudioOutput.ui:232-259`) as a 10-50ms number field over rumble's own margin concept — see
/// `VoiceOptions::jitter_buffer_margin_ms`'s doc for why this is a *starting* delay, not a hard floor
/// like the original's Speex margin. Goes through the same `update_voice_options` persist+hot-apply
/// helper as every other field on this page, but see this module's own doc for why the "hot-apply" half
/// is a no-op on an already-active connection for this one field specifically.
fn jitter_buffer_margin_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    SettingItem::new(
        "Jitter buffer margin (ms)",
        number_field(
            "jitter-buffer-margin",
            10.0,
            50.0,
            10.0,
            |cx: &App| cx.global::<SettingsStore>().settings().voice_options.jitter_buffer_margin_ms as f64,
            {
                let net_bridge = net_bridge.clone();
                move |value: f64, cx: &mut App| {
                    update_voice_options(&net_bridge, cx, |o| o.jitter_buffer_margin_ms = value as u32);
                }
            },
        ),
    )
    .description("Starting playback delay before adapting to real jitter. Takes effect on the next connection, not the current call.")
}

const VAD_THRESHOLDS: std::ops::RangeInclusive<f64> = 0.0..=1.0;
const VAD_THRESHOLD_STEP: f64 = 0.05;

fn saved_vad_threshold(cx: &App) -> f64 {
    as_written(cx.global::<SettingsStore>().settings().voice_options.vad_threshold)
}

fn set_vad_threshold(net_bridge: &Rc<NetworkBridge>, value: f64, cx: &mut App) {
    update_voice_options(net_bridge, cx, |o| o.vad_threshold = value as f32);
}

/// The field of the voice activation threshold for `ui::audio_wizard`, without the row of the Settings window.
pub(crate) fn vad_threshold_input(net_bridge: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<NumberField>) -> NumberField {
    NumberField::new(VAD_THRESHOLDS, VAD_THRESHOLD_STEP, saved_vad_threshold, move |value, cx| set_vad_threshold(&net_bridge, value, cx), window, cx)
}

/// Editable in every transmit mode, although it only matters in "Voice activation" mode.
fn vad_threshold_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    SettingItem::new(
        "Voice activation threshold",
        number_field(
            "vad-threshold",
            *VAD_THRESHOLDS.start(),
            *VAD_THRESHOLDS.end(),
            VAD_THRESHOLD_STEP,
            saved_vad_threshold,
            move |value: f64, cx: &mut App| set_vad_threshold(&net_bridge, value, cx),
        ),
    )
    .description("Minimum probability (0-1) for speech to be transmitted. Only in \"Voice activation\" mode.")
}

const QUALITY_PRESET_OPTIONS: &[(&str, &str)] = &[("low", "Low"), ("balanced", "Balanced"), ("ultra", "Ultra"), ("custom", "Custom")];

/// STEP 7.3: mirrors the original client's three `AudioWizard` quality/latency presets plus `Custom`
/// (READ-ONLY reference, `AudioWizard.cpp:742-764`) — see `net::voice::QualityPreset`'s own doc. Goes
/// through `update_voice_options` like every other field on this page, but see this module's doc for
/// why the "hot-apply" half is a no-op on an already-active connection for this field and the three
/// below it specifically (`net::voice::VoicePath::update_options`'s doc has the full reason).
fn quality_preset_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    let options = QUALITY_PRESET_OPTIONS.iter().map(|(v, l)| (SharedString::from(*v), SharedString::from(*l))).collect();
    SettingItem::new(
        "Preset",
        SettingField::dropdown(
            options,
            |cx: &App| {
                let key = match cx.global::<SettingsStore>().settings().voice_options.quality_preset {
                    QualityPreset::Low => "low",
                    QualityPreset::Balanced => "balanced",
                    QualityPreset::Ultra => "ultra",
                    QualityPreset::Custom => "custom",
                };
                SharedString::from(key)
            },
            move |value: SharedString, cx: &mut App| {
                update_voice_options(&net_bridge, cx, |o| {
                    o.quality_preset = match value.as_ref() {
                        "low" => QualityPreset::Low,
                        "ultra" => QualityPreset::Ultra,
                        "custom" => QualityPreset::Custom,
                        _ => QualityPreset::Balanced,
                    };
                });
            },
        ),
    )
    .description("Low: 16kbps, 60ms/packet. Balanced: 40kbps, 20ms/packet. Ultra: 72kbps, 10ms/packet. Custom: set below.")
}

/// Whether a fixed preset decides the bitrate and the frame duration. Their fields then show its values and are locked. The
/// user's own values stay in the settings for `QualityPreset::Custom`.
fn quality_is_fixed(cx: &App) -> bool {
    cx.global::<SettingsStore>().settings().voice_options.quality_preset.fixed_values().is_some()
}

fn custom_bitrate_field(net_bridge: Rc<NetworkBridge>, cx: &App) -> SettingItem {
    SettingItem::new(
        "Custom bitrate (bps)",
        number_field(
            "custom-bitrate",
            8_000.0,
            192_000.0,
            1_000.0,
            |cx: &App| {
                let options = cx.global::<SettingsStore>().settings().voice_options;
                options.quality_preset.fixed_values().map_or(options.custom_bitrate_bps, |(bitrate_bps, _)| bitrate_bps) as f64
            },
            move |value: f64, cx: &mut App| update_voice_options(&net_bridge, cx, |o| o.custom_bitrate_bps = value as i32),
        ),
    )
    .disabled(quality_is_fixed(cx))
    .description("Can only be changed when Preset is \"Custom\".")
}

/// Only 10/20/40/60ms are real single-frame Opus sizes at this app's 10ms base unit — a value in
/// between (e.g. 30 or 50, reachable with this field's own step) is silently normalized to the nearest
/// one at connect time (`net::voice::VoiceOptions::effective_bitrate_and_frame_ms`), not rejected here.
fn custom_frame_duration_field(net_bridge: Rc<NetworkBridge>, cx: &App) -> SettingItem {
    SettingItem::new(
        "Custom frame duration (ms)",
        number_field(
            "custom-frame-duration",
            10.0,
            60.0,
            10.0,
            |cx: &App| {
                let options = cx.global::<SettingsStore>().settings().voice_options;
                options.quality_preset.fixed_values().map_or(options.custom_frame_duration_ms, |(_, frame_ms)| frame_ms) as f64
            },
            move |value: f64, cx: &mut App| update_voice_options(&net_bridge, cx, |o| o.custom_frame_duration_ms = value as u64),
        ),
    )
    .disabled(quality_is_fixed(cx))
    .description("Can only be changed when Preset is \"Custom\". Snapped to the nearest of 10/20/40/60ms.")
}

fn low_delay_mode_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    SettingItem::new(
        "Allow low delay mode",
        SettingField::switch(
            |cx: &App| cx.global::<SettingsStore>().settings().voice_options.low_delay_mode,
            {
                let net_bridge = net_bridge.clone();
                move |enabled: bool, cx: &mut App| {
                    update_voice_options(&net_bridge, cx, |o| o.low_delay_mode = enabled);
                }
            },
        ),
    )
    .description("Trades some quality for lower algorithmic delay. Only changes anything at 64kbps or above.")
}

fn sound_path_item(options: VoiceOptions, stage: Stage, entity: Entity<SettingsWindow>) -> SettingItem {
    SettingItem::render(move |_, _, cx| {
        let entity = entity.clone();
        let select = move |stage, _: &mut Window, cx: &mut App| {
            entity.update(cx, |this, cx| {
                this.sound_stage = stage;
                cx.notify();
            });
        };
        sound_path(&options, stage, select, cx)
    })
    .keywords(["delay", "latency", "filter", "noise suppression", "echo cancellation"])
}

const NS_FILTER_OPTIONS: &[(&str, &str)] = &[("off", "Off"), ("standard", "Standard"), ("rnnoise", "RNNoise")];

fn ns_filter_field(net_bridge: Rc<NetworkBridge>) -> SettingItem {
    let options = NS_FILTER_OPTIONS.iter().map(|(v, l)| (SharedString::from(*v), SharedString::from(*l))).collect();
    SettingItem::new(
        "Noise suppression",
        SettingField::dropdown(
            options,
            |cx: &App| {
                let key = match cx.global::<SettingsStore>().settings().voice_options.noise.filter {
                    NsFilter::Off => "off",
                    NsFilter::Standard => "standard",
                    NsFilter::RnNoise => "rnnoise",
                };
                SharedString::from(key)
            },
            move |value: SharedString, cx: &mut App| {
                update_voice_options(&net_bridge, cx, |o| {
                    o.noise.filter = match value.as_ref() {
                        "off" => NsFilter::Off,
                        "rnnoise" => NsFilter::RnNoise,
                        _ => NsFilter::Standard,
                    };
                });
            },
        ),
    )
    .description("RNNoise adds a neural network that also lowers mouse and keyboard clicks while you speak, with a little more delay.")
}

const NS_LEVEL_OPTIONS: &[(&str, &str)] =
    &[("low", "Low"), ("moderate", "Moderate"), ("high", "High"), ("very_high", "Very high")];

fn ns_level_field(net_bridge: Rc<NetworkBridge>, cx: &App) -> SettingItem {
    let options = NS_LEVEL_OPTIONS.iter().map(|(v, l)| (SharedString::from(*v), SharedString::from(*l))).collect();
    SettingItem::new(
        "Suppression strength",
        SettingField::dropdown(
            options,
            |cx: &App| {
                let key = match cx.global::<SettingsStore>().settings().voice_options.noise.level {
                    NsLevel::Low => "low",
                    NsLevel::Moderate => "moderate",
                    NsLevel::High => "high",
                    NsLevel::VeryHigh => "very_high",
                };
                SharedString::from(key)
            },
            move |value: SharedString, cx: &mut App| {
                update_voice_options(&net_bridge, cx, |o| {
                    o.noise.level = match value.as_ref() {
                        "low" => NsLevel::Low,
                        "moderate" => NsLevel::Moderate,
                        "very_high" => NsLevel::VeryHigh,
                        _ => NsLevel::High,
                    };
                });
            },
        ),
    )
    .disabled(cx.global::<SettingsStore>().settings().voice_options.noise.filter == NsFilter::Off)
    .description("A stronger suppression removes more noise, but also more of a quiet voice.")
}

#[cfg(test)]
mod tests {
    use super::{
        adopt_earlier_theme, apply_theme, theme_for,
        default_label_for_path, delete_identity_copy, file_name_for, identity_details,
        load_themes_from_dir, transmit_mode_from_key, transmit_mode_key, transmit_mode_options,
    };
    use super::{BundledThemeNames, Move, Moving, SettingsWindow};
    use crate::identity::{self, IdentityError, IdentityStore};
    use crate::keychain::{self, HeldCalls};
    use crate::net::{NetworkBridge, QualityPreset, TransmitMode, VoiceOptions};
    use crate::secret_store::MockSecretStore;
    use crate::servers::SavedSecret;
    use crate::state::{Settings, SettingsStore, ThemeModeChoice};
    use crate::ui::roster::RosterView;
    use gpui::AppContext as _;
    use gpui::SharedString;
    use gpui_component::{Theme, ThemeMode, ThemeRegistry};
    use std::path::Path;
    use std::rc::Rc;

    #[test]
    fn an_exported_identity_gets_a_safe_file_name() {
        assert_eq!(file_name_for("Zoë Rossi"), "Zoë Rossi");
        assert_eq!(file_name_for("../../etc/passwd"), "------etc-passwd");
        assert_eq!(file_name_for("  "), "identity");
        assert_eq!(file_name_for(&"x".repeat(500)).len(), 64);
    }

    #[test]
    fn the_delete_identity_confirmation_names_the_identity_and_the_consequence() {
        let (title, description) = delete_identity_copy("Work laptop");
        assert_eq!(title, "Delete identity \u{201c}Work laptop\u{201d}?");
        assert!(description.contains("no longer recognise you"), "{description}");
        assert!(description.contains("can't be undone"), "{description}");
    }

    /// UX-36: the details of an identity row list what is known, in a fixed order, each with its icon and no
    /// text separator, and nothing for an identity whose certificate could not be read and whose file is not
    /// named by rumble.
    #[test]
    fn the_identity_details_list_email_added_time_and_fingerprint() {
        use crate::identity::{CertificateSummary, StoredIdentity};
        let added = chrono::DateTime::from_timestamp(1_797_081_588, 0);
        let mut stored = StoredIdentity {
            path: "/x/identity-1797081588000000000.p12".into(),
            file_stem: "identity-1797081588000000000".to_string(),
            summary: CertificateSummary {
                common_name: Some("Alice".to_string()),
                email: Some("alice@example.com".to_string()),
                fingerprint_prefix: Some("BA:4B:1F:9C".to_string()),
            },
            added,
        };
        let date = stored.added_local().unwrap();
        assert_eq!(
            identity_details(&stored),
            vec![
                ("icons/rumble/mail.svg", "alice@example.com".to_string()),
                ("icons/rumble/calendar.svg", format!("Added {date}")),
                ("icons/rumble/fingerprint.svg", "SHA-256 BA:4B:1F:9C".to_string()),
            ]
        );
        assert_eq!(stored.display_name(), "Alice");
        assert_eq!(stored.distinct_name(), "Alice (BA:4B:1F:9C)");

        stored.summary.email = None;
        assert_eq!(
            identity_details(&stored),
            vec![
                ("icons/rumble/calendar.svg", format!("Added {date}")),
                ("icons/rumble/fingerprint.svg", "SHA-256 BA:4B:1F:9C".to_string()),
            ]
        );

        stored.summary = CertificateSummary::default();
        stored.added = None;
        assert!(identity_details(&stored).is_empty());
        assert_eq!(stored.display_name(), "identity-1797081588000000000");
    }

    #[test]
    fn default_label_for_path_uses_the_file_stem() {
        assert_eq!(default_label_for_path(Path::new("/home/user/Documents/my-cert.p12")), "imported-my-cert");
    }

    /// A unique temp directory, removed on drop — same rationale as `state::settings`'s own `TestDir`.
    struct TestThemesDir(std::path::PathBuf);

    impl TestThemesDir {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("rumble-user-themes-test-{nanos}"));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }
    }

    impl Drop for TestThemesDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// STEP 9 follow-up: a valid `.json` file loads into the registry; an invalid one and a non-`.json`
    /// file are both skipped without stopping the scan — mirrors `gpui_component::ThemeRegistry`'s own
    /// `reload()` behavior ("ignored invalid theme file", logged and skipped), just against a directory
    /// this test controls instead of the real per-user config path (`load_user_themes` resolves that
    /// separately, not exercised here). Reuses one of the actually-vendored theme files verbatim (not
    /// hand-authored JSON) so this test doesn't need to know `ThemeConfig`'s full color schema.
    #[gpui::test]
    async fn load_themes_from_dir_loads_valid_json_and_skips_invalid_or_non_json(cx: &mut gpui::TestAppContext) {
        let dir = TestThemesDir::new();
        std::fs::write(dir.0.join("matrix.json"), include_str!("../../assets/themes/matrix.json")).unwrap();
        std::fs::write(dir.0.join("broken.json"), "not valid json {{{").unwrap();
        std::fs::write(dir.0.join("readme.txt"), "not a theme file at all").unwrap();

        cx.update(|cx| {
            gpui_component::init(cx);
            let themes_before = ThemeRegistry::global(cx).themes().len();
            load_themes_from_dir(&dir.0, cx);
            assert!(
                ThemeRegistry::global(cx).themes().len() > themes_before,
                "the valid theme file should have been loaded into the registry"
            );
        });
    }

    /// The bundled themes, and settings that say what `text` says.
    fn with_themes(text: &str, cx: &mut gpui::App) -> TestThemesDir {
        let dir = TestThemesDir::new();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, text).unwrap();
        gpui_component::init(cx);
        for themes in crate::ui::assets::BUILTIN_THEME_JSONS {
            ThemeRegistry::global_mut(cx).load_themes_from_str(themes).unwrap();
        }
        cx.set_global(SettingsStore::at(path));
        dir
    }

    /// The theme shown when the desktop is light, and when it is dark.
    fn shown(cx: &mut gpui::App) -> [String; 2] {
        [ThemeMode::Light, ThemeMode::Dark].map(|desktop| {
            Theme::change(desktop, None, cx);
            Theme::global(cx).theme_name().to_string()
        })
    }

    #[gpui::test]
    fn each_mode_has_its_theme(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let _dir = with_themes("", cx);
            let defaults = [ThemeMode::Light, ThemeMode::Dark].map(|mode| theme_for(mode, cx).name.to_string());
            apply_theme(None, cx);
            assert_eq!(shown(cx), defaults);

            let store = cx.global_mut::<SettingsStore>();
            store.set_light_theme(Some("Gruvbox Light".into()));
            store.set_dark_theme(Some("Kibble".into()));
            apply_theme(None, cx);
            assert_eq!(shown(cx), ["Gruvbox Light", "Kibble"]);

            for (mode, only) in [(ThemeModeChoice::Dark, "Kibble"), (ThemeModeChoice::Light, "Gruvbox Light")] {
                cx.global_mut::<SettingsStore>().set_theme_mode(mode);
                apply_theme(None, cx);
                assert_eq!(shown(cx), [only, only]);
            }
            // The other way round there is no such theme.
            cx.global_mut::<SettingsStore>().set_light_theme(Some("Kibble".into()));
            assert_eq!(theme_for(ThemeMode::Light, cx).name.as_ref(), defaults[0]);
        });
    }

    /// The desktop is asked, and not what was shown before.
    #[gpui::test]
    fn following_the_system_again_shows_its_mode(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let _dir = with_themes("theme_mode = \"dark\"", cx);
            apply_theme(None, cx);
            assert!(Theme::global(cx).is_dark());
            cx.global_mut::<SettingsStore>().set_theme_mode(ThemeModeChoice::System);
            apply_theme(None, cx);
            assert_eq!(Theme::global(cx).mode, ThemeMode::from(cx.window_appearance()));
            assert!(!Theme::global(cx).is_dark(), "the desktop of the tests is light");
        });
    }

    #[gpui::test]
    fn the_theme_of_earlier_settings_stays(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            for (name, mode) in [("Molokai Dark", ThemeModeChoice::Dark), ("Aurora Light", ThemeModeChoice::Light)] {
                let _dir = with_themes(&format!("theme_name = \"{name}\""), cx);
                adopt_earlier_theme(cx);
                apply_theme(None, cx);
                assert_eq!(shown(cx), [name, name]);
                let settings = cx.global::<SettingsStore>().settings();
                assert_eq!((settings.theme_mode, &settings.theme_name), (mode, &None));
            }
            // Its file may come back.
            let _dir = with_themes("theme_name = \"Gone\"", cx);
            adopt_earlier_theme(cx);
            assert_eq!(cx.global::<SettingsStore>().settings().theme_name.as_deref(), Some("Gone"));
        });
    }

    /// An empty (or nonexistent) directory is a no-op, not an error — `load_themes_from_dir` must not
    /// panic when there's simply nothing to scan yet (a genuinely fresh user themes folder).
    #[gpui::test]
    async fn load_themes_from_dir_is_a_noop_for_an_empty_directory(cx: &mut gpui::TestAppContext) {
        let dir = TestThemesDir::new();

        cx.update(|cx| {
            gpui_component::init(cx);
            let themes_before = ThemeRegistry::global(cx).themes().len();
            load_themes_from_dir(&dir.0, cx);
            assert_eq!(ThemeRegistry::global(cx).themes().len(), themes_before);
        });
    }

    // Moved here from `ui::audio_wizard::tests` — these functions are `ui::settings`'s own (that module
    // imports them, see its top `use`), not a parallel copy of its own.

    #[test]
    fn transmit_mode_key_maps_each_variant_to_its_dropdown_value() {
        assert_eq!(transmit_mode_key(TransmitMode::Ptt), "ptt");
        assert_eq!(transmit_mode_key(TransmitMode::Voice), "voice");
        assert_eq!(transmit_mode_key(TransmitMode::Continuous), "continuous");
    }

    #[test]
    fn transmit_mode_from_key_round_trips_every_option() {
        assert_eq!(transmit_mode_from_key("ptt"), TransmitMode::Ptt);
        assert_eq!(transmit_mode_from_key("voice"), TransmitMode::Voice);
        assert_eq!(transmit_mode_from_key("continuous"), TransmitMode::Continuous);
    }

    #[test]
    fn transmit_mode_from_key_falls_back_to_ptt_for_an_unknown_key() {
        assert_eq!(transmit_mode_from_key("bogus"), TransmitMode::Ptt);
    }

    #[test]
    fn transmit_mode_options_match_the_dropdown_keys_exactly() {
        let options = transmit_mode_options();
        assert_eq!(
            options,
            vec![
                (SharedString::from("ptt"), SharedString::from("Push-to-talk")),
                (SharedString::from("voice"), SharedString::from("Voice activation (VAD)")),
                (SharedString::from("continuous"), SharedString::from("Continuous")),
            ]
        );
    }

    #[test]
    fn default_label_for_path_falls_back_when_there_is_no_file_name_at_all() {
        assert_eq!(default_label_for_path(Path::new("/")), "imported-identity");
    }

    #[test]
    fn default_label_for_path_keeps_a_dotfile_name_as_is() {
        // `Path::file_stem` treats a leading-dot name with no other `.` as having no extension —
        // the whole name is the stem (e.g. ".p12" itself, not "" or "p12").
        assert_eq!(default_label_for_path(Path::new(".p12")), "imported-.p12");
    }

    /// The Settings window, not drawn, with settings, identities and a Keychain of its own, which answers when the test lets
    /// it.
    struct Setup {
        window: gpui::Entity<super::SettingsWindow>,
        secrets: MockSecretStore,
        calls: HeldCalls,
        dir: TestThemesDir,
    }

    impl Setup {
        fn new(cx: &mut gpui::TestAppContext) -> Self {
            Self::with_settings(|_, _| {}, cx)
        }

        /// `prepare` runs before the window opens.
        fn with_settings(prepare: impl FnOnce(&mut Settings, &IdentityStore), cx: &mut gpui::TestAppContext) -> Self {
            let dir = TestThemesDir::new();
            let secrets = MockSecretStore::new();
            let calls = cx.update(|cx| {
                gpui_component::init(cx);
                cx.set_global(BundledThemeNames(Default::default()));
                cx.set_global(SettingsStore::at(dir.0.join("settings.toml")));
                let calls = HeldCalls::install(&secrets, &dir.0, cx);
                let store = keychain::identity_store(cx).unwrap();
                cx.global_mut::<SettingsStore>().change_and_save(|settings| prepare(settings, &store)).unwrap();
                calls
            });
            let window = Self::open(cx);
            Self { window, secrets, calls, dir }
        }

        fn open(cx: &mut gpui::TestAppContext) -> gpui::Entity<super::SettingsWindow> {
            let window = cx.add_window(|_, _| gpui::Empty);
            let settings = window.update(cx, |_, window, cx| {
                let (net, _events) = NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None);
                let net = Rc::new(net);
                let identities = keychain::identity_store(cx).ok();
                let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
                cx.new(|cx| SettingsWindow::with_store(identities, net, None, roster, window, cx))
            });
            cx.run_until_parked();
            settings.unwrap()
        }

        fn update(&self, cx: &mut gpui::TestAppContext, update: impl FnOnce(&mut SettingsWindow, &mut gpui::Context<SettingsWindow>)) {
            cx.update(|cx| self.window.update(cx, update));
            cx.run_until_parked();
        }

        /// The settings as another start of the program would read them.
        fn on_disk(&self) -> Settings {
            SettingsStore::at(self.dir.0.join("settings.toml")).settings().clone()
        }

        fn load(&self, path: &Path, cx: &mut gpui::TestAppContext) -> Result<identity::Identity, IdentityError> {
            cx.update(|cx| keychain::identity_store(cx).unwrap().load(path))
        }
    }

    fn present(cx: &mut gpui::TestAppContext) -> Settings {
        cx.update(|cx| cx.global::<SettingsStore>().settings().clone())
    }

    fn server(name: &str, identity_path: Option<std::path::PathBuf>) -> crate::servers::Favorite {
        crate::servers::Favorite {
            id: name.into(),
            name: name.into(),
            host: "h.example".into(),
            port: 64738,
            username: "me".into(),
            password: crate::servers::SavedSecret::Plaintext(format!("password of {name}")),
            url: None,
            identity_path,
            tokens: crate::servers::SavedSecret::None,
        }
    }

    /// The server list can change while the Settings window is open.
    #[gpui::test]
    fn the_keychain_switch_moves_the_servers_saved_now(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(cx);
        let list = |names: &[&str]| names.iter().map(|name| server(name, None)).collect::<Vec<_>>();
        cx.update(|cx| cx.global_mut::<SettingsStore>().change_and_save(|settings| settings.favorites = list(&["a", "b"])).unwrap());
        setup.update(cx, |window, cx| window.move_servers(Move::To(true), cx));
        cx.update(|cx| assert_eq!(Moving::of(cx).servers, Some(true)));
        assert_eq!((setup.secrets.calls(), setup.calls.waiting()), (0, 1), "nothing asks on the interface thread");
        assert!(!present(cx).use_keychain_for_servers);

        // Another setting changes meanwhile.
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_dark_theme(Some("Matrix".into())));
        setup.calls.answer_all(cx);

        assert_eq!(present(cx), setup.on_disk());
        let settings = present(cx);
        assert!(settings.use_keychain_for_servers && settings.dark_theme.as_deref() == Some("Matrix"));
        assert_eq!(settings.favorites.iter().map(|f| f.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
        assert!(settings.favorites.iter().all(|f| f.password == SavedSecret::Keychain));
        assert_eq!(setup.secrets.len(), 2);
        cx.update(|cx| assert_eq!(Moving::of(cx).servers, None));
    }

    /// The old copies go only after the settings are on disk, whatever happens to the window.
    #[gpui::test]
    fn a_move_goes_on_without_its_window_in_the_right_order(cx: &mut gpui::TestAppContext) {
        let setup = Setup::with_settings(|settings, _| settings.favorites = vec![server("a", None)], cx);
        setup.update(cx, |window, cx| window.move_servers(Move::To(true), cx));
        setup.calls.answer_all(cx);
        setup.update(cx, |window, cx| window.move_servers(Move::To(false), cx));
        let Setup { window, secrets, calls, dir } = setup;
        drop(window);
        cx.run_until_parked();

        let on_disk = || SettingsStore::at(dir.0.join("settings.toml")).settings().favorites[0].password.clone();
        calls.answer_next(cx);
        assert_eq!((on_disk(), secrets.len()), (SavedSecret::Keychain, 1), "copied");
        calls.answer_next(cx);
        assert_eq!((on_disk(), secrets.len()), (server("a", None).password, 1), "saved");
        calls.answer_next(cx);
        assert_eq!((on_disk(), secrets.len()), (server("a", None).password, 0), "deleted");
        assert_eq!(calls.waiting(), 0);
    }

    #[gpui::test]
    fn a_move_whose_settings_cannot_be_saved_is_taken_back(cx: &mut gpui::TestAppContext) {
        let setup = Setup::with_settings(
            |settings, store| {
                let path = store.generate("mine", Default::default()).unwrap().path;
                settings.favorites = vec![server("a", Some(path.clone()))];
                settings.active_identity_path = Some(path);
            },
            cx,
        );
        let before = present(cx);
        setup.update(cx, |window, cx| {
            window.move_servers(Move::To(true), cx);
            window.move_identities(Move::To(true), cx);
        });
        let file = setup.dir.0.join("settings.toml");
        std::fs::remove_file(&file).unwrap();
        std::fs::create_dir_all(file.join("something")).unwrap();
        setup.calls.answer_all(cx);

        assert_eq!(present(cx), before);
        assert_eq!(setup.secrets.len(), 0);
        setup.update(cx, |window, _| assert!(window.last_error.is_some() && window.servers_error.is_some()));
        assert!(setup.load(&before.active_identity_path.unwrap(), cx).is_ok());
    }

    /// The system's question may be open when the user closes the program.
    #[gpui::test]
    fn closing_the_program_during_a_move_loses_nothing(cx: &mut gpui::TestAppContext) {
        // Before each of the three calls: to copy, to save, to delete.
        for answered in 0..3 {
            let mut identity = std::path::PathBuf::new();
            let setup = Setup::with_settings(
                |settings, store| {
                    identity = store.generate("mine", Default::default()).unwrap().path;
                    settings.active_identity_path = Some(identity.clone());
                },
                cx,
            );
            let original = setup.load(&identity, cx).unwrap();
            let store = cx.update(|cx| {
                SettingsStore::at(setup.dir.0.join("settings.toml")).install(cx);
                keychain::identity_store(cx).unwrap()
            });
            setup.update(cx, |window, cx| window.move_identities(Move::To(true), cx));
            for _ in 0..answered {
                setup.calls.answer_next(cx);
            }
            assert_eq!(setup.calls.waiting(), 1);
            cx.update(|cx| cx.global_mut::<SettingsStore>().save_when_closing());

            let saved = setup.on_disk().active_identity_path.unwrap();
            assert!(saved.is_file(), "{answered}");
            assert_eq!(store.load(&saved).unwrap().key_der, original.key_der, "{answered}");
        }
    }

    /// Servers with an identity of their own keep it when the identities move.
    #[gpui::test]
    fn the_keychain_switch_of_the_identities_updates_the_servers(cx: &mut gpui::TestAppContext) {
        let setup = Setup::with_settings(
            |settings, store| settings.favorites = vec![server("a", Some(store.generate("mine", Default::default()).unwrap().path))],
            cx,
        );
        setup.update(cx, |window, cx| {
            window.move_identities(Move::To(true), cx);
            assert!(window.identities_busy(cx));
        });
        setup.calls.answer_all(cx);

        let saved = setup.on_disk();
        let path = saved.favorites[0].identity_path.clone().unwrap();
        assert!(saved.use_keychain_for_identities && path.is_file());
        assert!(setup.load(&path, cx).is_ok());
        setup.update(cx, |window, cx| {
            assert_eq!(window.identities[0].path, path);
            assert!(!window.identities_busy(cx));
        });
    }

    /// The Settings window drawn with a level meter, opened on the "Voice" page.
    fn drawn_voice_page(cx: &mut gpui::TestAppContext) -> (gpui::Entity<super::SettingsWindow>, TestThemesDir, &mut gpui::VisualTestContext) {
        use super::{SettingsFrame, VuMeter};
        use gpui::{point, px, size, AppContext as _};
        let Setup { window: settings, dir, .. } = Setup::new(cx);
        cx.update(crate::ui::init);
        let meter = cx.update(|cx| cx.new(|cx| VuMeter::new(Default::default(), cx)));
        settings.update(cx, |settings, _| settings.vu_meter = Some(meter));
        let pages = settings.clone();
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let frame = cx.new(|_| SettingsFrame { pages });
            gpui_component::Root::new(frame, window, cx)
        });
        cx.simulate_resize(size(px(720.), px(560.)));
        // The names of the pages are listed below each other at the left.
        for y in (40..500).step_by(12) {
            cx.simulate_click(point(px(80.), px(y as f32)), Default::default());
            cx.run_until_parked();
            if cx.debug_bounds("vu-meter").is_some() {
                return (settings, dir, cx);
            }
        }
        panic!("the meter is on no page");
    }

    /// The meter is drawn 50 times a second. The pages, with all their settings, must not be.
    #[gpui::test]
    fn a_tick_of_the_level_meter_does_not_draw_the_pages(cx: &mut gpui::TestAppContext) {
        let (settings, _dir, cx) = drawn_voice_page(cx);
        assert_eq!(cx.debug_bounds("vu-meter"), cx.debug_bounds("vu-meter-place"), "the space fits the meter");

        settings.update(cx, |settings, _| settings.meter_place.clear());
        cx.executor().advance_clock(std::time::Duration::from_millis(100));
        cx.run_until_parked();
        assert!(cx.debug_bounds("vu-meter").is_none(), "a page that was drawn would have given the meter its place back");
        settings.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("vu-meter"), cx.debug_bounds("vu-meter-place"));
    }

    /// gpui drops what it does not draw again from the accessibility tree.
    #[gpui::test]
    fn a_screen_reader_keeps_the_settings_while_the_meter_ticks(cx: &mut gpui::TestAppContext) {
        let (_settings, _dir, cx) = drawn_voice_page(cx);
        cx.simulate_accessibility_activation();
        for _ in 0..3 {
            cx.executor().advance_clock(std::time::Duration::from_millis(20));
            cx.run_until_parked();
        }
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let tree = cx.update(|window, _| window.debug_a11y_tree_json()).expect("there is an accessibility tree");
        assert!(tree.contains("Mic level"), "{tree}");
        assert!(tree.contains("Lower the others while I talk"), "{tree}");
        assert!(cx.debug_bounds("vu-meter").is_some() && cx.debug_bounds("vu-meter-place").is_none(), "the meter is in its page");
    }

    /// The details below the sound path are those of the stage that the last change is about, or that was clicked.
    #[gpui::test]
    fn the_sound_path_shows_what_was_changed_or_clicked(cx: &mut gpui::TestAppContext) {
        use super::Stage;
        use gpui::{point, px, ScrollDelta, ScrollEvent};
        let (settings, _dir, cx) = drawn_voice_page(cx);
        assert_eq!(settings.read_with(cx, |settings, _| settings.sound_stage), Stage::Noise);
        cx.update(|_, cx| {
            let store = cx.global_mut::<SettingsStore>();
            let options = store.settings().voice_options;
            store.set_voice_options(VoiceOptions { agc_enabled: !options.agc_enabled, ..options });
        });
        cx.run_until_parked();
        assert_eq!(settings.read_with(cx, |settings, _| settings.sound_stage), Stage::Gain);

        let over_the_page = point(px(450.), px(300.));
        for _ in 0..40 {
            if let Some(echo) = cx.debug_bounds("sound-path-Echo").filter(|echo| echo.top() > px(60.) && echo.bottom() < px(540.)) {
                cx.simulate_click(echo.center(), Default::default());
                cx.run_until_parked();
                assert_eq!(settings.read_with(cx, |settings, _| settings.sound_stage), Stage::Echo);
                return;
            }
            cx.simulate_event(ScrollEvent { position: over_the_page, delta: ScrollDelta::Pixels(point(px(0.), px(-40.))), ..Default::default() });
            cx.run_until_parked();
        }
        panic!("the sound path is not on the page");
    }

    /// The user's own values wait in the settings while a fixed preset shows its values in the locked fields.
    #[gpui::test]
    fn a_fixed_preset_shows_its_values_in_the_locked_custom_fields(cx: &mut gpui::TestAppContext) {
        use gpui::{point, px, Modifiers, ScrollDelta, ScrollEvent};
        const FIELDS: [&str; 2] = ["number-field-custom-bitrate", "number-field-custom-frame-duration"];

        fn choose(preset: QualityPreset, cx: &mut gpui::VisualTestContext) {
            cx.update(|_, cx| {
                let store = cx.global_mut::<SettingsStore>();
                let options = store.settings().voice_options;
                store.set_voice_options(VoiceOptions { quality_preset: preset, ..options });
            });
            cx.run_until_parked();
        }
        fn own_values(cx: &mut gpui::VisualTestContext) -> (i32, u64) {
            cx.update(|_, cx| {
                let options = cx.global::<SettingsStore>().settings().voice_options;
                (options.custom_bitrate_bps, options.custom_frame_duration_ms)
            })
        }
        /// What a screen reader gets from the page.
        fn assert_shown(bitrate: i32, frame_ms: i32, cx: &mut gpui::VisualTestContext) {
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let tree = cx.update(|window, _| window.debug_a11y_tree_json()).expect("there is an accessibility tree");
            for value in [bitrate, frame_ms] {
                assert!(tree.contains(&format!("\"numeric_value\": {value}.0")), "{value} is not in {tree}");
            }
        }
        /// Presses the plus button of both fields.
        fn press_plus(cx: &mut gpui::VisualTestContext) {
            for field in FIELDS {
                let field = cx.debug_bounds(field).expect("on the page");
                cx.simulate_click(point(field.right() - px(8.), field.center().y), Modifiers::default());
                cx.run_until_parked();
            }
        }

        let (_settings, _dir, cx) = drawn_voice_page(cx);
        cx.update(|_, cx| {
            let store = cx.global_mut::<SettingsStore>();
            let options = store.settings().voice_options;
            store.set_voice_options(VoiceOptions { custom_bitrate_bps: 97_000, custom_frame_duration_ms: 40, ..options });
        });
        cx.simulate_accessibility_activation();
        // The page opens with a fixed preset, the default one.
        let visible = |cx: &mut gpui::VisualTestContext| {
            FIELDS.iter().all(|field| cx.debug_bounds(field).is_some_and(|field| field.top() > px(60.) && field.bottom() < px(540.)))
        };
        for _ in 0..40 {
            if visible(cx) {
                break;
            }
            let delta = ScrollDelta::Pixels(point(px(0.), px(-40.)));
            cx.simulate_event(ScrollEvent { position: point(px(450.), px(300.)), delta, ..Default::default() });
            cx.run_until_parked();
        }
        assert!(visible(cx), "the fields are not on the page");

        for (preset, bitrate, frame_ms) in
            [(QualityPreset::Balanced, 40_000, 20), (QualityPreset::Low, 16_000, 60), (QualityPreset::Ultra, 72_000, 10)]
        {
            choose(preset, cx);
            assert_shown(bitrate, frame_ms, cx);
            press_plus(cx);
            assert_shown(bitrate, frame_ms, cx);
            assert_eq!(own_values(cx), (97_000, 40), "{preset:?}");
        }

        choose(QualityPreset::Custom, cx);
        assert_shown(97_000, 40, cx);
        press_plus(cx);
        assert_shown(98_000, 50, cx);
        assert_eq!(own_values(cx), (98_000, 50));
    }

    #[gpui::test]
    fn the_level_meter_follows_its_page(cx: &mut gpui::TestAppContext) {
        use gpui::{point, px, ScrollDelta, ScrollEvent};
        let (_settings, _dir, cx) = drawn_voice_page(cx);
        let before = cx.debug_bounds("vu-meter").expect("on the page");
        cx.simulate_event(ScrollEvent { position: before.center(), delta: ScrollDelta::Pixels(point(px(0.), px(-30.))), ..Default::default() });
        cx.run_until_parked();
        let after = cx.debug_bounds("vu-meter").expect("still on the page");
        assert!(after.origin.y < before.origin.y, "{before:?} {after:?}");
        assert_eq!(Some(after), cx.debug_bounds("vu-meter-place"));

        // Another page of the list.
        cx.simulate_click(point(px(80.), px(200.)), Default::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("vu-meter-place").is_none(), "the page did not change");
        assert!(cx.debug_bounds("vu-meter").is_none(), "another page has no meter");
    }

    /// A device plugged in while the page is open is offered, although the devices are not asked for at each drawing.
    #[gpui::test]
    fn devices_are_listed_each_time_their_menu_opens(cx: &mut gpui::TestAppContext) {
        use super::*;
        thread_local! {
            static LISTED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
        }
        /// "Device 1" the first time, and one more each time.
        fn list(_: &cpal::Host) -> Vec<String> {
            LISTED.set(LISTED.get() + 1);
            (1..=LISTED.get()).map(|number| format!("Device {number}")).collect()
        }
        struct Page(Rc<RefCell<Vec<Option<String>>>>);
        impl Render for Page {
            fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
                let chosen = self.0.clone();
                let field = device_field("Input", list, |_| None, move |name, _| chosen.borrow_mut().push(name));
                SettingsView::new("test").page(SettingPage::new("Devices").group(SettingGroup::new().item(SettingItem::new("Input", field))))
            }
        }
        let dir = TestThemesDir::new();
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(SettingsStore::at(dir.0.join("settings.toml")));
        });
        let chosen = Rc::new(RefCell::new(Vec::new()));
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let page = cx.new(|_| Page(chosen.clone()));
            Root::new(page, window, cx)
        });
        cx.run_until_parked();
        assert_eq!(LISTED.get(), 0, "drawing the page lists nothing");
        // The last entry is the newest device.
        for newest in ["Device 1", "Device 2"] {
            let button = cx.debug_bounds("device-field-Input").expect("on the page");
            cx.simulate_click(button.center(), Default::default());
            cx.run_until_parked();
            cx.simulate_keystrokes("up enter");
            cx.run_until_parked();
            assert_eq!(chosen.borrow().last(), Some(&Some(newest.to_string())));
        }
        assert_eq!(LISTED.get(), 2);
    }

    #[gpui::test]
    fn an_interrupted_move_is_finished_when_the_window_opens(cx: &mut gpui::TestAppContext) {
        let setup = Setup::with_settings(
            |settings, store| {
                store.generate("mine", Default::default()).unwrap();
                settings.use_keychain_for_identities = true;
                settings.use_keychain_for_servers = true;
                settings.favorites = vec![server("a", None)];
            },
            cx,
        );
        assert_eq!((setup.secrets.calls(), setup.calls.waiting()), (0, 1), "the window is open and the Keychain not asked yet");
        // One opened meanwhile does not start it again.
        let _second = Setup::open(cx);
        setup.calls.answer_all(cx);
        assert_eq!(setup.secrets.len(), 2);
        assert_eq!(setup.on_disk().favorites[0].password, SavedSecret::Keychain);

        let calls = setup.secrets.calls();
        let _third = Setup::open(cx);
        assert_eq!((setup.secrets.calls(), setup.calls.waiting()), (calls, 0), "there is nothing left to do");
    }

    #[gpui::test]
    fn without_the_keychain_identities_change_at_once(cx: &mut gpui::TestAppContext) {
        let setup = Setup::new(cx);
        cx.update(|cx| {
            setup.window.update(cx, |window, cx| {
                window.create_identity(Default::default(), cx);
                let path = window.identities[0].path.clone();
                assert_eq!(cx.global::<SettingsStore>().settings().active_identity_path.as_ref(), Some(&path));
                window.export_identity(path.clone(), setup.dir.0.join("copy"), cx);
                assert!(setup.dir.0.join("copy").is_file());
                window.import_identity(setup.dir.0.join("copy"), Default::default(), "copy".into(), |error, _| error.map(|e| e.to_string()), cx);
                assert_eq!((window.identities.len(), &window.last_error), (2, &None));
                window.delete_identity(&path, cx);
                assert_eq!(window.identities.len(), 1);
                assert_eq!(cx.global::<SettingsStore>().settings().active_identity_path, None);
            });
        });
        assert_eq!((setup.secrets.calls(), setup.calls.waiting()), (0, 0));
    }

    #[gpui::test]
    fn identities_in_the_keychain_change_away_from_the_interface(cx: &mut gpui::TestAppContext) {
        let setup = Setup::with_settings(|settings, _| settings.use_keychain_for_identities = true, cx);
        setup.update(cx, |window, cx| {
            window.create_identity(Default::default(), cx);
            assert!(window.identities_busy(cx) && window.identities.is_empty());
        });
        assert_eq!(setup.secrets.calls(), 0);
        setup.calls.answer_all(cx);
        let created = present(cx).active_identity_path.unwrap();
        assert!(setup.load(&created, cx).is_ok());

        // The user chooses another one while the next is made, and closes the window.
        let chosen = Path::new("/chosen").to_path_buf();
        setup.update(cx, |window, cx| window.create_identity(Default::default(), cx));
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_active_identity_path(Some(chosen.clone())));
        setup.calls.answer_all(cx);
        assert_eq!(present(cx).active_identity_path, Some(chosen));
        assert_eq!(setup.secrets.len(), 2);

        // Deleted by a path from before a move that was asked first.
        setup.update(cx, |window, cx| {
            window.move_identities(Move::To(false), cx);
            window.delete_identity(&created, cx);
        });
        setup.calls.answer_all(cx);
        setup.update(cx, |window, cx| {
            assert_eq!((window.identities.len(), &window.last_error), (1, &None));
            assert!(!window.identities_busy(cx));
        });
        assert_eq!(setup.secrets.len(), 0);
    }
}
