use std::cell::RefCell;
use std::rc::Rc;

use gpui::{App, Bounds, Entity, WindowBounds, WindowDecorations, WindowOptions, prelude::*, px, size};
use gpui_component::{Root, ThemeRegistry, TitleBar};

#[cfg(test)]
mod alloc_count;
mod app_identity;
mod audio;
mod chat;
mod config_file;
mod event_loop;
mod identity;
mod keychain;
mod migration;
mod net;
mod notify;
mod secret_store;
mod secure_fs;
mod servers;
mod sound;
mod state;
mod ui;

use event_loop::EventLoop;
use net::NetworkBridge;
use sound::SoundEngine;
use ui::main_window::{RumbleWindow, close_requested};
use ui::{RosterView, assets::Assets};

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

fn main() {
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
    tracing::info!("rumble {} starting on {} ({})", env!("CARGO_PKG_VERSION"), std::env::consts::OS, std::env::consts::ARCH);

    gpui_platform::application().with_assets(Assets).run(|cx: &mut App| {
        cx.set_app_identity(&app_identity::identifier(), "rumble");
        gpui_component::init(cx);
        ui::init(cx);
        ui::image_viewer::init(cx);
        cx.set_global(state::LinkWarningPreference::default());
        // STEP 7: first persisted setting `rumble` has — loaded once here, before anything that reads
        // it (the menu build below, and the Talking UI's initial visibility).
        state::SettingsStore::open().install(cx);
        // STEP 7.1: silently provisions a default identity on a genuinely first run — see the
        // function's own doc for why this mirrors the original client's behavior instead of leaving
        // `rumble` anonymous forever.
        ensure_default_identity(cx);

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

        // STEP 7.1: `AudioController` (superseding STEP 6b's plain `open_voice_io`/`VoiceIo` tuple) opens
        // whichever backend/devices `ui::settings`'s "Audio Devices" page last persisted (`None` = the
        // default/only host and system-default devices, same as before STEP 7.1/7.4 ever existed) — same
        // "best-effort, never blocks app start" precedent as `SoundEngine` below. `Rc<RefCell<_>>`-shared
        // (not `Arc`: this stays on the gpui main thread only, see `audio::AudioController`'s own doc for
        // the one `Arc` this path does need) between the event loop below (keeps the streams alive) and
        // the settings window (device/backend hot-swap).
        let settings_snapshot = cx.global::<state::SettingsStore>().settings().clone();
        let audio_controller = match audio::AudioController::open(
            settings_snapshot.audio_backend.clone(),
            settings_snapshot.input_device.clone(),
            settings_snapshot.output_device.clone(),
            settings_snapshot.capture_channels,
        ) {
            Ok(controller) => Some(Rc::new(RefCell::new(controller))),
            Err(e) => {
                tracing::warn!("no voice I/O device available: {e}");
                None
            }
        };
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
        // Best-effort: a missing/unavailable audio output device must not prevent the app from
        // starting, only silence notification sounds. `Rc`-wrapped so both this event loop and
        // `RosterView`'s mute/deafen toolbar (which plays its `SelfMute`/`SelfDeaf`-family sounds
        // optimistically from the click itself, not from the server echo — see that module's doc) share
        // the one output stream.
        let sound_engine = Rc::new(SoundEngine::new(net_bridge.output_volume().clone()).ok());

        let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), sound_engine.clone(), settings_snapshot.self_mute, settings_snapshot.self_deaf, cx));

        // STEP 7: builds the "Settings" menu (Settings.../Talking UI toggle — see
        // `ui::app_menu`'s doc) and, as a side effect of its own init, opens the Talking UI window
        // right away if the persisted setting says it should already be visible.
        let app_menu_bar = ui::app_menu::init(roster.clone(), net_bridge.clone(), audio_controller.clone(), cx);

        // STEP 9: restores the size/position captured at the last close (`on_window_should_close`
        // below), falling back to the original centered-on-screen default before the first close ever
        // happens.
        let bounds = cx
            .global::<state::SettingsStore>()
            .settings()
            .window_geometry
            .map(state::WindowGeometry::to_bounds)
            .unwrap_or_else(|| Bounds::centered(None, size(px(1024.0), px(768.0)), cx));
        // `gpui-component` widgets (STEP 5's `Input`, at least) reach for the window's root view as a
        // `gpui_component::Root` internally (its own notification/dialog/sheet overlay machinery lives
        // there) and panic if it isn't one — so `RumbleWindow` itself can't be the window's root entity,
        // it has to be `Root`'s wrapped `view`. `rumble_window_holder` recovers the actual
        // `Entity<RumbleWindow>` out of the `open_window` callback (which has run by the time its
        // task completes, so the `.expect` below never actually sees `None`) for the event loop below to update.
        let rumble_window_holder: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::new(RefCell::new(None));
        // STEP 5.9: captured (was discarded via a bare `.unwrap()`) — `Entity::update` on a strong
        // handle is now unconditionally infallible at `git` HEAD, so the event loop below can no
        // longer detect "the window was closed" through `root.update(...)` failing. `WindowHandle::
        // update` is the one API that stays fallible specifically for that case (`Result`, "fails if
        // the window has been closed"), so it's threaded into the loop purely for that check.
        let main_window = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                titlebar: Some(TitleBar::title_bar_options()),
                // Client-side decorations: without this, `Root`'s `window_border()` wrapper (which always
                // renders — see `gpui_component::root::Root::render`) skips its resize-edge hitboxes and
                // shadow/border, and the platform draws no window chrome at all on setups without
                // server-side decoration support (observed on this project's dev environment) — no
                // titlebar, no resize. `TitleBar` (added to `RumbleWindow::render` above) supplies the
                // minimize/maximize/close buttons and drag-to-move that used to come from the OS.
                window_decorations: Some(WindowDecorations::Client),
                ..Default::default()
            },
            {
                let roster = roster.clone();
                let net_bridge = net_bridge.clone();
                let sound_engine = sound_engine.clone();
                let app_menu_bar = app_menu_bar.clone();
                let holder = rumble_window_holder.clone();
                move |window, cx| {
                    let rumble_window = cx.new(|cx| {
                        RumbleWindow::new(window, cx, roster.clone(), net_bridge.clone(), sound_engine.clone(), app_menu_bar.clone())
                    });
                    *holder.borrow_mut() = Some(rumble_window.clone());
                    cx.new(|cx| Root::new(rumble_window, window, cx))
                }
            },
        );

        // `gpui` opens the window from a task, so everything that needs it waits here.
        cx.spawn(async move |cx| {
            let window_handle = match main_window.await {
                Ok(handle) => handle,
                Err(e) => {
                    tracing::error!("failed to open the main window: {e}");
                    cx.update(|cx| cx.quit());
                    return;
                }
            };
            let root = rumble_window_holder.borrow_mut().take().expect("the window's builder has run");
            let chat = cx.update(|cx| {
                let chat = root.read(cx).chat.clone();
                if let Some(problem) = cx.global::<state::SettingsStore>().load_problem().map(ToString::to_string) {
                    chat.update(cx, |view, cx| {
                        view.push_system_message(problem);
                        cx.notify();
                    });
                }

                // Upstream Mumble PR #7134 port: a lost audio device (USB unplug, default device change, a
                // stream the backend invalidated) used to leave voice dead until a restart. Polls the audio
                // controller for lost streams, which reopens them itself, and shows what happened in the chat
                // log. See `audio::recovery`'s module doc for why this polls instead of listening for events.
                if let Some(controller) = audio_controller.clone() {
                    let chat = chat.clone();
                    cx.spawn(async move |cx| loop {
                        cx.background_executor().timer(audio::recovery::RECOVERY_POLL_INTERVAL).await;
                        let events = controller.borrow_mut().poll_recovery(std::time::Instant::now());
                        for event in events {
                            chat.update(cx, |view, cx| {
                                view.push_system_message(event.to_string());
                                cx.notify();
                            });
                        }
                    })
                    .detach();
                }

                notify::init(
                    {
                        let roster = roster.clone();
                        move |from, cx| {
                            // The window may be gone by now.
                            let _ = window_handle.update(cx, |_, window, cx| {
                                window.activate_window();
                                roster.update(cx, |view, cx| {
                                    if let Some(session) = from.filter(|session| view.roster().users.contains_key(session)) {
                                        view.reveal(state::RowKind::User(session), window, cx);
                                    }
                                });
                            });
                        }
                    },
                    cx,
                );

                // STEP 9: captures the window's current size/position on every close attempt (regardless of
                // how it's answered below — a canceled close still means the user was looking at *this* size a
                // moment ago) and, while connected, asks for confirmation before actually disconnecting and
                // quitting — simplified from the original's 5-way "Quit behavior" (see `Settings::
                // confirm_quit_while_connected`'s own doc for why). `gpui`'s `on_should_close` is
                // synchronous (`Fn(&mut Window, &mut App) -> bool`, no room for an async dialog round-trip
                // inside it) — the actual pattern is cancel-then-reopen-via-dialog: return `false` here to stop
                // this close attempt, open a confirmation `AlertDialog` as a side effect, and let its own
                // `on_ok` call `Window::remove_window()` directly (a real, unconditional close, not another
                // `on_should_close` round-trip) once the user confirms.
                {
                    let root = root.clone();
                    let net_bridge = net_bridge.clone();
                    let _ = window_handle.update(cx, |_, window, cx| {
                        window.on_window_should_close(cx, move |window, cx| close_requested(&root, &net_bridge, window, cx));
                    });
                }

                // STEP 7 fix: without this, closing the main window never actually quit the app as long as any
                // *other* window (Talking UI, `ui::image_viewer`) was still open — `gpui`'s default `QuitMode`
                // (`LastWindowClosed` on Linux/Windows) only quits once *every* window is gone, and
                // `ui::image_viewer`'s window is never parented to this one either (`WindowKind::Normal`, no
                // `WM_TRANSIENT_FOR`/`xdg_toplevel::set_parent`). Reported live by the user for the Talking UI
                // specifically, but `ui::image_viewer` had the exact same latent gap — just less likely to be
                // noticed, since an image viewer is usually closed long before the main window is. Fixed once,
                // for every current and future secondary window, instead of teaching each one to close itself in
                // lockstep with the main window.
                let main_window_id: gpui::WindowId = gpui::AnyWindowHandle::from(window_handle).window_id();
                cx.on_window_closed(move |cx, closed_window_id| {
                    if closed_window_id == main_window_id {
                        cx.quit();
                    }
                })
                .detach();

                // STEP 7: applies the persisted Talking UI visibility now, not from `ui::app_menu::init` above
                // (which ran before this window existed) — see `ui::app_menu::restore_startup_visibility`'s own
                // doc for why the ordering is load-bearing (`WindowKind::Floating` needs a focused window to
                // parent to).
                ui::app_menu::restore_startup_visibility(roster.clone(), app_menu_bar.clone(), cx);

                // STEP 7.2: forced first-run audio setup wizard, mirroring the original client's own
                // unconditional `if (!Global::get().s.audioWizardShown) { wizard->exec(); ... }` in `main.cpp`
                // (see `ui::audio_wizard`'s own doc for the exact source quote). Gated on a genuine first run
                // (`SettingsStore::had_existing_config`, not just `audio_wizard_shown` itself — see that
                // method's doc for why a pre-STEP-7.2 settings file that merely predates the field must not
                // retrigger this) — opened right after the main window, same ordering as the original's own
                // `mw->showRaiseWindow()` before `wizard->exec()`.
                let settings_store = cx.global::<state::SettingsStore>();
                if !settings_store.had_existing_config() && !settings_store.settings().audio_wizard_shown {
                    ui::audio_wizard::open(net_bridge.clone(), audio_controller.clone(), cx);
                }

                // STEP 8 fix: opens the Server List automatically right after the main window (and after the
                // first-run audio wizard, same ordering), mirroring the original client's own unconditional
                // `mw->on_qaServerConnect_triggered(true)` call in `main.cpp` right after `mw->showRaiseWindow()`
                // — connecting to a saved server never costs an extra "Server > Connect..." click. Unlike the
                // original, this always opens (no "start hidden in tray"/"autoconnect on startup" concept exists
                // in `rumble` yet to gate it on).
                ui::server_list::open(net_bridge.clone(), cx);

                cx.activate(true);
                chat
            });

            let events = EventLoop { audio_controller, net_bridge, chat, root, window: window_handle, roster, sound_engine, net_events };
            events.run(cx).await;
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
