// Without this Windows opens a console beside the window. The tests keep theirs.
#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]

use std::cell::RefCell;
use std::process::ExitCode;
use std::rc::Rc;

use gpui::{App, Entity, QuitMode, prelude::*};
use gpui_component::ThemeRegistry;

#[cfg(test)]
mod alloc_count;
mod app_identity;
mod audio;
mod chat;
mod config_file;
mod desktop;
mod event_loop;
mod game_link;
mod global_shortcuts;
mod identity;
mod keychain;
mod migration;
mod net;
mod notify;
mod recording;
mod secret_store;
mod secure_fs;
mod servers;
mod sound;
mod state;
mod tray;
mod ui;
mod version;

use audio::AudioController;
use event_loop::{EventLoop, say};
use net::NetworkBridge;
use sound::SoundEngine;
use ui::{ChatView, RosterView, assets::Assets};

/// STEP 7.1: mirrors the original client's own silent `CertWizard::generateNewCert()` fallback
/// (`main.cpp`) — if `IdentityStore::list()` is completely empty (first launch, or every identity was
/// deleted), generate one now, quietly, and mark it active, instead of leaving `rumble` connecting
/// anonymously until a user happens to find the new Identity settings page (`ui::settings`). Never
/// blocks startup: any failure (no home directory, a write error) is logged and otherwise ignored, same
/// "never let setup fail the whole app" precedent as `SoundEngine::new`/`audio::AudioController::open`.
fn ensure_default_identity(cx: &mut App) {
    let Ok(store) = keychain::identity_store(cx) else { return };
    let Ok(existing) = store.list() else { return };
    if !existing.is_empty() {
        return;
    }
    // The Keychain could ask the user something before there is a window. When the Settings window opens, the key moves there
    // if the user wants it there.
    store.set_use_keychain(false);
    match store.generate("rumble", identity::CertificateSubject::default()) {
        Ok(stored) => {
            let settings = cx.global_mut::<state::SettingsStore>();
            settings.set_active_identity_path(Some(stored.path));
            // Now that the identity exists, no later start would make it the active one.
            if let Err(e) = settings.save_now() {
                tracing::warn!("failed to save which identity is active: {e}");
            }
        }
        Err(e) => tracing::warn!("failed to auto-generate a default identity: {e}"),
    }
}

/// Loads the built-in themes and the user's own, and applies the one chosen.
fn load_themes(cx: &mut App) {
    // Makes gpui-component's 22 non-default built-in themes (vendored from its `themes/` folder,
    // not shipped in the crates.io package — see STEP 5.1 notes) available in `ThemeRegistry` for
    // STEP 9's theme picker (`ui::settings`'s new "Appearance" page). STEP 9 fix: loaded from
    // compile-time-embedded strings (`ui::assets::BUILTIN_THEME_JSONS`), not `ThemeRegistry::
    // watch_dir` (a runtime filesystem path resolved from `env!("CARGO_MANIFEST_DIR")`, wrong the
    // moment the binary runs somewhere other than where it was built — see that const's own doc for
    // the real, live-caught bug this replaces: only the 2 built-in defaults ever showed up).
    for theme_json in ui::assets::BUILTIN_THEME_JSONS {
        if let Err(e) = ThemeRegistry::global_mut(cx).load_themes_from_str(theme_json) {
            tracing::warn!("failed to parse a built-in theme: {e}");
        }
    }
    // STEP 9 follow-up: snapshots which names count as "bundled" (for the Appearance page's
    // "Bundled themes"/"User themes" sections) before loading anything from the user's own themes
    // folder — order matters here, see `snapshot_bundled_theme_names`'s own doc.
    ui::settings::snapshot_bundled_theme_names(cx);
    ui::settings::load_user_themes(cx);
    // STEP 9: applies whatever the user last picked (or keeps following the OS light/dark
    // appearance, unchanged from STEP 5.1, if nothing was ever picked) now that every built-in and
    // user theme is loaded to pick from.
    let theme_name = cx.global::<state::SettingsStore>().settings().theme_name.clone();
    ui::settings::apply_theme_preference(theme_name.as_deref(), None, cx);
}

/// Opens the backend and the devices chosen in the settings, or the default ones. `None` if there are none: rumble starts
/// without voice then. The settings window changes the devices of the controller, and the event loop keeps it alive. It stays
/// on the interface thread.
fn open_audio(settings: &state::Settings) -> Option<Rc<RefCell<AudioController>>> {
    match AudioController::open(
        settings.audio_backend.clone(),
        settings.input_device.clone(),
        settings.output_device.clone(),
        settings.capture_channels,
    ) {
        Ok(controller) => Some(Rc::new(RefCell::new(controller))),
        Err(e) => {
            tracing::warn!("no voice I/O device available: {e}");
            None
        }
    }
}

/// Polls the audio controller for lost streams (USB unplug, default device change, a stream the backend invalidated), which
/// reopens them itself, and shows what happened in the chat. See `audio::recovery` for why this polls instead of listening
/// for events.
fn recover_audio_devices(controller: Rc<RefCell<AudioController>>, chat: Entity<ChatView>, cx: &mut App) {
    cx.spawn(async move |cx| loop {
        cx.background_executor().timer(audio::recovery::RECOVERY_POLL_INTERVAL).await;
        let events = controller.borrow_mut().poll_recovery(std::time::Instant::now());
        for event in events {
            cx.update(|cx| say(&chat, event.to_string(), cx));
        }
    })
    .detach();
}

/// A click on a notification of the desktop shows the window, and the user it is from in the tree.
fn show_sender_on_click(roster: Entity<RosterView>, cx: &mut App) {
    notify::init(
        move |from, cx| {
            let roster = roster.clone();
            ui::background::show_then(
                move |window, cx| {
                    roster.update(cx, |view, cx| {
                        if let Some(session) = from.filter(|session| view.roster().users.contains_key(session)) {
                            view.reveal(state::RowKind::User(session), window, cx);
                        }
                    });
                },
                cx,
            );
        },
        cx,
    );
}

/// What opens over the main window at start: the server list, the first time after the audio wizard. Not both at once: the
/// server list is the larger one and would hide the wizard, and upstream shows them one after the other too.
fn open_first_windows(net_bridge: Rc<NetworkBridge>, audio_controller: Option<Rc<RefCell<AudioController>>>, cx: &mut App) {
    // STEP 7.2: forced first-run audio setup wizard, mirroring the original client's own
    // unconditional `if (!Global::get().s.audioWizardShown) { wizard->exec(); ... }` in `main.cpp`
    // (see `ui::audio_wizard`'s own doc for the exact source quote). Gated on a genuine first run
    // (`SettingsStore::had_existing_config`, not just `audio_wizard_shown` itself — see that
    // method's doc for why a pre-STEP-7.2 settings file that merely predates the field must not
    // retrigger this) — opened right after the main window, same ordering as the original's own
    // `mw->showRaiseWindow()` before `wizard->exec()`.
    let settings_store = cx.global::<state::SettingsStore>();
    if !settings_store.had_existing_config() && !settings_store.settings().audio_wizard_shown {
        ui::audio_wizard::open(net_bridge.clone(), audio_controller, move |cx| ui::server_list::open(net_bridge.clone(), cx), cx);
        return;
    }

    // STEP 8 fix: opens the Server List automatically right after the main window (and after the
    // first-run audio wizard, same ordering), mirroring the original client's own unconditional
    // `mw->on_qaServerConnect_triggered(true)` call in `main.cpp` right after `mw->showRaiseWindow()`
    // — connecting to a saved server never costs an extra "Server > Connect..." click. Unlike the
    // original, this always opens (no "start hidden in tray"/"autoconnect on startup" concept exists
    // in `rumble` yet to gate it on).
    ui::server_list::open(net_bridge, cx);
}

const USAGE: &str = "\
Usage: rumble [OPTION]

  -m, --multiple  start another rumble beside the one that runs already
  -h, --help      show this text
      --version   show the version";

/// What the command line asks for.
#[derive(Debug, PartialEq, Eq)]
enum Invocation {
    Run(desktop::Instances),
    Help,
    Version,
    Unknown(String),
}

impl Invocation {
    fn read(arguments: impl Iterator<Item = String>) -> Self {
        let mut instances = desktop::Instances::One;
        for argument in arguments {
            match argument.as_str() {
                "-m" | "--multiple" => instances = desktop::Instances::Several,
                "-h" | "--help" => return Self::Help,
                "--version" => return Self::Version,
                _ => return Self::Unknown(argument),
            }
        }
        Self::Run(instances)
    }
}

fn main() -> ExitCode {
    #[cfg(target_os = "windows")]
    desktop::use_console();
    let instances = match Invocation::read(std::env::args().skip(1)) {
        Invocation::Run(instances) => instances,
        Invocation::Help => {
            println!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Invocation::Version => {
            println!("rumble {}", version::VERSION);
            return ExitCode::SUCCESS;
        }
        Invocation::Unknown(argument) => {
            eprintln!("rumble does not know \"{argument}\".\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    // STEP 5.4: was completely silent before this — no subscriber meant `tracing` calls anywhere in
    // the app or its dependencies (gpui-component logs a few things internally, e.g. theme reload)
    // went nowhere, and the network bridge had no diagnostics of its own to enable in the first place.
    // `RUST_LOG` follows the usual `tracing_subscriber::EnvFilter` syntax, e.g. `RUST_LOG=rumble=debug`
    // for just this crate's own logging, or `RUST_LOG=debug` for everything including dependencies.
    // Default: warnings from everything plus rumble's own info lines (device recovery, the startup
    // version line below), so a log attached to a bug report says which build produced it.
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn,rumble=info".into()))
        .init();
    // Upstream PR #7252: the client version at startup.
    tracing::info!("rumble {} starting on {} ({})", version::VERSION, std::env::consts::OS, std::env::consts::ARCH);

    let session = match desktop::claim(instances) {
        desktop::Claim::Run(session) => session,
        desktop::Claim::AlreadyRunning => {
            tracing::info!("rumble is running already and shows its window");
            return ExitCode::SUCCESS;
        }
    };

    // Without a window rumble may go on in the background, so it ends only when told to.
    let app = gpui_platform::application().with_assets(Assets).with_quit_mode(QuitMode::Explicit);
    // macOS: a click on the icon in the Dock.
    app.on_reopen(ui::background::show);
    app.run(|cx: &mut App| {
        cx.set_app_identity(&app_identity::identifier(), "rumble");
        gpui_component::init(cx);
        ui::init(cx);
        ui::image_viewer::init(cx);
        cx.set_global(state::LinkWarningPreference::default());
        // STEP 7: first persisted setting `rumble` has — loaded once here, before anything that reads
        // it (the menu build below, and the Talking UI's initial visibility).
        state::SettingsStore::open().install(cx);
        ensure_default_identity(cx);
        load_themes(cx);

        let settings_snapshot = cx.global::<state::SettingsStore>().settings().clone();
        let audio_controller = open_audio(&settings_snapshot);
        let voice_endpoints = audio_controller.as_ref().map(|c| c.borrow().endpoints());
        // STEP 7.2 (VU-meter): the same `AudioController` clone pattern as `voice_endpoints` above --
        // `None` only when no audio device was available at startup (see `audio::meter`'s doc for why
        // that's a harmless degrade, not an `Option` that needs threading everywhere downstream).
        let level_stats = audio_controller.as_ref().map(|c| c.borrow().level_stats());

        let (net_bridge, net_events) = NetworkBridge::spawn(voice_endpoints, settings_snapshot.voice_options, level_stats);
        net_bridge.seed_self_audio(net::SelfAudioState { mute: settings_snapshot.self_mute, deaf: settings_snapshot.self_deaf });
        net_bridge.seed_force_tcp(settings_snapshot.force_tcp);
        net_bridge.seed_auto_reconnect(settings_snapshot.auto_reconnect);
        net_bridge.output_volume().set(settings_snapshot.output_volume);
        let net_bridge = Rc::new(net_bridge);
        ui::positional_audio::init(&net_bridge, cx);
        // Best-effort: a missing/unavailable audio output device must not prevent the app from
        // starting, only silence notification sounds. `Rc`-wrapped so both the event loop and
        // `RosterView`'s mute/deafen toolbar (which plays its `SelfMute`/`SelfDeaf`-family sounds
        // optimistically from the click itself, not from the server echo — see that module's doc) share
        // the one output stream.
        let sound_engine = Rc::new(SoundEngine::new(net_bridge.output_volume().clone()).ok());

        let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), sound_engine.clone(), settings_snapshot.self_mute, settings_snapshot.self_deaf, cx));

        let app_menu_bar = ui::app_menu::init(roster.clone(), net_bridge.clone(), audio_controller.clone(), cx);

        let main_window = ui::background::open_first(roster.clone(), net_bridge.clone(), sound_engine, app_menu_bar, cx);
        // `gpui` opens the window from a task, so everything that needs it waits here.
        cx.spawn(async move |cx| {
            let root = match main_window.await {
                Ok(opened) => opened,
                Err(e) => {
                    tracing::error!("failed to open the main window: {e}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            cx.update(|cx| {
                let chat = root.read(cx).chat.clone();
                if let Some(problem) = cx.global::<state::SettingsStore>().load_problem().map(ToString::to_string) {
                    say(&chat, problem, cx);
                }
                if let Some(controller) = audio_controller.clone() {
                    recover_audio_devices(controller, chat, cx);
                }
                show_sender_on_click(roster.clone(), cx);
                tray::init(roster.clone(), cx);
                desktop::start(session, cx);
                global_shortcuts::init(root.clone(), cx);

                // Not in `ui::app_menu::init`: the Talking UI needs a focused window to belong to.
                ui::app_menu::show_talking_ui_if_wanted(cx);
                open_first_windows(net_bridge.clone(), audio_controller.clone(), cx);
                cx.activate(true);
            });

            let events = cx.update(|cx| EventLoop::new(root, audio_controller, net_events, cx));
            events.run(cx).await;
        })
        .detach();
    });
    ExitCode::SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_command_line_is_understood_or_refused() {
        let read = |arguments: &[&str]| Invocation::read(arguments.iter().map(ToString::to_string));
        assert_eq!(read(&[]), Invocation::Run(desktop::Instances::One));
        assert_eq!(read(&["-m"]), Invocation::Run(desktop::Instances::Several));
        assert_eq!(read(&["--multiple", "--version"]), Invocation::Version);
        assert_eq!(read(&["--help"]), Invocation::Help);
        assert_eq!(read(&["--multipel"]), Invocation::Unknown("--multipel".into()));
    }

    /// Regression test for a real bug caught live (not by any automated check): the 22 built-in themes
    /// used to load from a runtime filesystem path (`env!("CARGO_MANIFEST_DIR")`, correct only inside
    /// the devcontainer that built the binary) — a binary built there and run on the real host silently
    /// fell back to the 2 built-in defaults, no error surfaced anywhere. Now embedded at compile time
    /// (`ui::assets::BUILTIN_THEME_JSONS`) and loaded via `ThemeRegistry::load_themes_from_str`, which
    /// this test exercises exactly like `main()` does — every string must actually parse.
    #[gpui::test]
    async fn every_builtin_theme_json_loads_successfully(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            for theme_json in ui::assets::BUILTIN_THEME_JSONS {
                if let Err(e) = ThemeRegistry::global_mut(cx).load_themes_from_str(theme_json) {
                    panic!("a built-in theme failed to parse: {e}");
                }
            }
            // 2 built-in defaults plus at least one theme per embedded file (several ship a light+dark
            // pair) — not an exact count (some files may share a name and dedupe), just proof the loop
            // above actually added real themes, not just re-validated the 2 defaults already there.
            assert!(
                ThemeRegistry::global(cx).sorted_themes().len() > 22,
                "expected more than the 2 built-in defaults after loading every BUILTIN_THEME_JSONS entry"
            );
        });
    }

    #[gpui::test]
    fn the_first_start_shows_the_server_list_after_the_audio_wizard(cx: &mut gpui::TestAppContext) {
        let settings_dir = ui::main_window::test_support::TestSettingsDir::new();
        let path = settings_dir.path.join("settings.toml");
        let net_bridge = Rc::new(NetworkBridge::spawn(None, net::VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        cx.update(|cx| {
            gpui_component::init(cx);
            cx.set_global(state::SettingsStore::at(path));
            open_first_windows(net_bridge, None, cx);
        });
        cx.run_until_parked();

        let [wizard] = cx.windows()[..] else { panic!("only the wizard is open, not {} windows", cx.windows().len()) };
        assert!(cx.update(ui::server_list::window).is_none());

        wizard.update(cx, |_, window, _| window.remove_window()).expect("the wizard is open");
        cx.run_until_parked();
        assert!(cx.update(ui::server_list::window).is_some());
    }
}
