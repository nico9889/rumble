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

use net::{NetEvent, NetworkBridge};
use sound::{SoundEngine, SoundEvent};
use state::{DesktopText, Notice, NoticeKind, Parties};
use ui::main_window::{RumbleWindow, close_requested};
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

fn voice_limited_text(limit: u32, bitrate: u32) -> String {
    format!(
        "This server allows {} for each user. Your voice is sent at a lower quality, {}.",
        ui::bandwidth_text(limit),
        ui::bandwidth_text(bitrate)
    )
}

/// Tells the user about `notice` in the ways they chose.
fn tell(notice: Notice, roster: &Entity<RosterView>, chat: &Entity<ChatView>, sound_engine: &Option<SoundEngine>, cx: &mut App) {
    let notices = &cx.global::<state::SettingsStore>().settings().notices;
    let ways = notices.ways_for(&notice, roster.read(cx).roster().users.len());
    let volume = notices.volume;
    if let Some(line) = notice.line.filter(|_| ways.chat) {
        chat.update(cx, |view, cx| {
            view.push_system_message(line);
            cx.notify();
        });
    }
    if let (Some(sound), Some(engine), true) = (notice.sound, sound_engine, ways.sound) {
        engine.play(sound, volume);
    }
    let ignored = || notice.from.is_some_and(|from| roster.read(cx).ignores_messages_from(cx, from));
    if let Some(text) = notice.desktop.filter(|_| ways.desktop && !ignored()) {
        let kind = if notice.friend { NoticeKind::FriendConnected } else { notice.kind };
        notify::tell(notify::Note { kind, text, from: notice.from }, cx);
    }
}

/// How a notification of the desktop tells about a message `from` somebody, in the channel `place` unless it is private.
/// `text` is `None` if it is not to be shown.
fn message_notification(from: &str, place: Option<&str>, text: Option<String>) -> DesktopText {
    let title = match place {
        Some(place) => format!("{from} in {place}"),
        None => from.to_string(),
    };
    let body = text.filter(|text| !text.trim().is_empty());
    let nothing_shown = if place.is_some() { "Wrote in the channel" } else { "Wrote to you" };
    DesktopText { title, body: body.unwrap_or_else(|| nothing_shown.to_string()) }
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

            // Reads the network bridge's event channel for the app's lifetime, folding each event into the
            // window's connection state and the roster, and playing whatever notification sound(s) each
            // event produces. `net_bridge` is moved in here mainly to keep its thread alive as long as this
            // task runs — every UI-triggered outgoing command still goes through the `Rc` clone `roster`
            // holds; the one exception is re-sending the persisted mute/deafen state on `ServerConnected`
            // (bugfix — see that arm below), which has no UI click to hang off, so it's sent from here.
            //
            // `initial_sync_done` tracks the boundary `NetEvent::InitialSyncComplete` marks (see that
            // variant's doc): before it, `ChannelState`/`UserState` fold silently (the initial handshake
            // burst); after it, `UserState`/`UserRemove` fold through the sound-aware `Roster` methods.
            // `ChannelState`/`ChannelRemove` never produce a sound either way (see `state::roster`'s module
            // doc), so they always use the plain fold.
            // Bugfix: no longer just kept alive for the thread's lifetime — also used directly to
            // re-send the persisted mute/deafen state on every `NetEvent::ServerConnected` (see that
            // arm below). Every other outgoing command still goes through the `Rc` clone `roster`
            // holds, per this function's own doc above.
            let net_bridge = net_bridge;
            // Keeps the output/input `cpal::Stream`s alive for as long as this task runs (the app's
            // whole lifetime) — dropping them would stop playback/capture outright. Never read from
            // directly here: the network thread is the one pushing/popping through the `Arc<Mutex<_>>`
            // rings already moved into `NetworkBridge::spawn` above, and `ui::settings`'s own clone is
            // what calls `set_input_device`/`set_output_device` on a settings change (STEP 7.1).
            let _audio_controller = audio_controller;
            let mut initial_sync_done = false;
            let mut my_session: Option<u32> = None;
            let mut whispers = state::Whispers::default();

            while let Ok(event) = net_events.recv().await {
                let mut notices: Vec<Notice> = Vec::new();
                // The status before this event: whether it is about a connection being made again.
                let reconnecting = cx.update(|cx| ui::connection_status::current(cx).is_reconnecting());

                match &event {
                    NetEvent::ServerConnected { session } => {
                        let mut connected = Notice::new(NoticeKind::Connection, SoundEvent::ServerConnected);
                        // The first time the user asked for it.
                        connected.desktop = reconnecting.then(|| DesktopText { title: "Connected again".into(), ..Default::default() });
                        notices.push(connected);
                        whispers.clear();
                        cx.update(notify::forget_senders);
                        initial_sync_done = false;
                        let session = *session;
                        my_session = Some(session);
                        let (self_mute, self_deaf) = roster.update(cx, |view, cx| {
                            if reconnecting {
                                view.reset_for_reconnection();
                            } else {
                                view.reset();
                            }
                            view.roster_mut().my_session = Some(session);
                            cx.notify();
                            (view.self_mute(), view.self_deaf())
                        });
                        // Bugfix: the server has no memory of a previous session's mute/deafen state —
                        // re-send whatever the toolbar (itself seeded from `state::Settings` at
                        // startup) currently shows, mirroring the original client's own behavior of
                        // re-applying its saved mute/deafen state to every new connection.
                        if self_mute {
                            net_bridge.set_self_mute(true);
                        }
                        if self_deaf {
                            net_bridge.set_self_deaf(true);
                        }
                        // STEP 8: mirrors the original client's own `ConnectDialog::accept()`, which
                        // closes the dialog the moment a connection succeeds. Not when a lost connection comes
                        // back: the user may be looking for another server in it.
                        if !reconnecting {
                            cx.update(ui::server_list::close_if_open);
                        }
                        cx.update(ui::connecting::remember_accepted);
                    }
                    NetEvent::ServerDisconnected { cause, retry_in } => {
                        initial_sync_done = false;
                        my_session = None;
                        // Without this, a failed connection attempt (wrong password, rejected username,
                        // TLS/handshake failure, …) was completely invisible: `reason` used to be
                        // discarded here (`{ .. }`), so the only feedback was a disconnect sound —
                        // indistinguishable from any other reason to end the connection.
                        // A failed attempt that will be repeated says nothing new; the roster already told a kick or ban.
                        let already_told = (reconnecting && retry_in.is_some()) || matches!(cause, net::DisconnectCause::Removed { .. });
                        let reason = cause.text().filter(|_| !already_told);
                        let title = if matches!(cause, net::DisconnectCause::Lost(_)) { "Connection lost" } else { "Not connected" };
                        notices.push(Notice {
                            // Once for a lost connection, not again for each attempt to get it back.
                            sound: (!reconnecting).then_some(SoundEvent::ServerDisconnected),
                            desktop: reason.clone().map(|body| DesktopText { title: title.into(), body }),
                            line: reason,
                            ..Notice::new(NoticeKind::Connection, SoundEvent::ServerDisconnected)
                        });
                        roster.update(cx, |view, cx| {
                            if retry_in.is_some() {
                                view.reset_for_reconnection();
                            } else {
                                view.reset();
                            }
                            cx.notify();
                        });
                    }
                    NetEvent::ChannelState(channel_state) => {
                        let channel_state = channel_state.clone();
                        roster.update(cx, |view, cx| view.apply_channel_state(channel_state, cx));
                    }
                    NetEvent::ChannelRemove(channel_remove) => {
                        let channel_id = channel_remove.channel_id;
                        let removed = roster.update(cx, |view, cx| {
                            let removed = view.roster_mut().apply_channel_remove(channel_id);
                            if let Some(subtree) = &removed {
                                view.forget_channels(subtree);
                            }
                            cx.notify();
                            removed.is_some()
                        });
                        if !removed {
                            // Mirrors the original's `MainWindow::msgChannelRemove`: a well-behaved server
                            // never sends `ChannelRemove` for a channel with a user still somewhere in its
                            // subtree — the original logs a critical error and disconnects rather than
                            // guessing at a recovery, so this does the same instead of leaving the roster
                            // silently inconsistent.
                            tracing::error!(channel_id, "server sent ChannelRemove for an occupied channel (protocol violation)");
                            chat.update(cx, |view, cx| {
                                view.push_system_message("Protocol violation: server sent remove for an occupied channel. Disconnecting.");
                                cx.notify();
                            });
                            net_bridge.disconnect();
                        }
                    }
                    NetEvent::UserState(user_state) => {
                        let user_state = user_state.clone();
                        let synced = initial_sync_done;
                        if user_state.session == my_session {
                            if let Some(name) = user_state.name.clone() {
                                chat.update(cx, |view, _cx| view.set_my_name(name));
                            }
                        }
                        // STEP 5.9: `Entity::update` on a strong handle is unconditionally infallible at
                        // `git` HEAD (was `C::Result<R>`, an associated type letting `AsyncApp` make it
                        // fallible) — the `if let Ok(...)` wrapping below is gone throughout this loop.
                        let was_registered = roster.read_with(cx, |view, _| view.roster().i_am_registered());
                        let (events, friend) = roster.update(cx, |view, cx| {
                            let events = if synced {
                                view.roster_mut().apply_user_state_with_events(&user_state)
                            } else {
                                view.roster_mut().apply_user_state(&user_state);
                                Vec::new()
                            };
                            cx.notify();
                            let friend = user_state.session.is_some_and(|session| view.local_prefs(cx, session).is_friend());
                            (events, friend)
                        });
                        if let Some(user) = user_state.session {
                            let parties = Parties { me: my_session, actor: user_state.actor, user, friend };
                            notices.extend(events.into_iter().map(|event| state::roster_notice(event, parties)));
                        }
                        if synced && user_state.session == my_session {
                            // The answer to "Register…": nothing else on screen would show it.
                            if !was_registered && roster.read_with(cx, |view, _| view.roster().i_am_registered()) {
                                chat.update(cx, |view, cx| {
                                    view.push_system_message("You are now registered on this server.");
                                    cx.notify();
                                });
                                // The server keeps only what a registered user sends: an avatar and a comment set before
                                // would be gone at the next connection.
                                let (avatar, comment) = roster.read_with(cx, |view, _| {
                                    let me = view.roster();
                                    (me.my_avatar().map(|avatar| avatar.image().clone()), me.my_comment().cloned())
                                });
                                if let Some(image) = avatar {
                                    net_bridge.set_my_avatar(image.bytes().to_vec());
                                }
                                if let Some(comment) = comment {
                                    net_bridge.set_my_comment(comment.to_string());
                                }
                            }
                            // Perhaps a move: the new channel has permissions of its own.
                            roster.update(cx, |view, _cx| view.request_own_channel_permissions());
                        }
                        // STEP 8.1: a `UserState` carrying a certificate `hash` is the earliest (and
                        // only) point this session learns which persisted Local Mute/Volume prefs
                        // apply to it — `drive_connection`'s own per-session state resets on every
                        // reconnect (see `RosterView::reapply_local_prefs`'s doc), so this re-sends
                        // whatever was saved for that certificate every time its `hash` arrives.
                        if user_state.hash.is_some() {
                            let session = user_state.session;
                            roster.update(cx, |view, cx| {
                                if let Some(session) = session {
                                    view.reapply_local_prefs(cx, session);
                                }
                            });
                        }
                    }
                    NetEvent::UserRemove(user_remove) => {
                        let user_remove = user_remove.clone();
                        let synced = initial_sync_done;
                        // Afterwards nothing is known of the user.
                        let ignored = roster.read_with(cx, |view, cx| view.ignores_messages_from(cx, user_remove.session));
                        let events = roster.update(cx, |view, cx| {
                            let events = if synced {
                                view.roster_mut().apply_user_remove_with_events(&user_remove)
                            } else {
                                view.roster_mut().apply_user_remove(user_remove.session);
                                Vec::new()
                            };
                            view.forget_session(user_remove.session);
                            cx.notify();
                            events
                        });
                        let parties = Parties { me: my_session, actor: user_remove.actor, user: user_remove.session, friend: false };
                        notices.extend(events.into_iter().map(|event| {
                            let notice = state::roster_notice(event, parties);
                            Notice { desktop: notice.desktop.filter(|_| !ignored), ..notice }
                        }));
                    }
                    NetEvent::InitialSyncComplete => {
                        initial_sync_done = true;
                        roster.update(cx, |view, _cx| view.request_own_channel_permissions());
                    }
                    NetEvent::ServerConfig(config) => {
                        let config = config.clone();
                        roster.update(cx, |view, _cx| view.roster_mut().limits.apply(&config));
                    }
                    NetEvent::VoiceUnavailable { reason } => {
                        let reason = reason.clone();
                        chat.update(cx, |view, cx| {
                            view.push_system_message(format!("Voice unavailable: {reason}"));
                            cx.notify();
                        });
                    }
                    // WP-R02 part 2: how voice is sent. The per-server memory follows the automatic
                    // transitions (marked on a fallback where UDP never worked, cleared on a return), the
                    // own roster row shows the state, and an automatic fallback or return gets a chat line
                    // with upstream's wording (R-D6).
                    NetEvent::VoiceTransportChanged { server, state, transition } => {
                        let (state, transition) = (*state, *transition);
                        if let Some(update) = transition.and_then(net::TransportTransition::memory_update) {
                            let server = server.clone();
                            cx.update(|cx| cx.global_mut::<state::SettingsStore>().apply_udp_memory(&server, Some(update)));
                        }
                        roster.update(cx, |view, cx| {
                            view.roster_mut().voice_transport = Some(state);
                            cx.notify();
                        });
                        if let Some(line) = ui::transport_chat_line(state, transition) {
                            chat.update(cx, |view, cx| {
                                view.push_system_message(line.to_string());
                                cx.notify();
                            });
                        }
                    }
                    NetEvent::WelcomeText(welcome_text) => {
                        let welcome_text = welcome_text.clone();
                        chat.update(cx, |view, cx| {
                            view.push_sanitized_system_message(&welcome_text);
                            cx.notify();
                        });
                    }
                    NetEvent::VoiceLimited { limit, bitrate } => {
                        let text = voice_limited_text(*limit, *bitrate);
                        chat.update(cx, |view, cx| {
                            view.push_system_message(text);
                            cx.notify();
                        });
                    }
                    NetEvent::TalkingChanged { session, talking } => {
                        let (session, talking) = (*session, *talking);
                        if Some(session) != my_session && whispers.begins(session, talking, std::time::Instant::now()) {
                            let whisper = roster.read_with(cx, |view, cx| {
                                let name = view.roster().user_display_name(session)?;
                                let prefs = view.local_prefs(cx, session);
                                let only_friends = cx.global::<state::SettingsStore>().settings().voice_options.whispers_only_from_friends;
                                let heard = !prefs.local_mute && (prefs.is_friend() || !only_friends);
                                heard.then(|| format!("{name} whispers to you"))
                            });
                            notices.extend(whisper.map(|title| Notice {
                                line: Some(format!("{title}.")),
                                desktop: Some(DesktopText { title, body: String::new() }),
                                from: Some(session),
                                ..Notice::new(NoticeKind::Whisper, SoundEvent::PrivateTextMessage)
                            }));
                        }
                        roster.update(cx, |view, cx| {
                            view.roster_mut().apply_talking(session, talking);
                            cx.notify();
                        });
                    }
                    NetEvent::PermissionsGranted { channel_id, permissions } => {
                        let (channel_id, permissions) = (*channel_id, *permissions);
                        roster.update(cx, |view, cx| view.apply_permissions(channel_id, permissions, cx));
                    }
                    NetEvent::UserStats { session, stats } => {
                        let (session, stats) = (*session, (**stats).clone());
                        roster.update(cx, |_, cx| cx.emit(ui::StatsArrived { session, stats: stats.clone() }));
                        let details = root.read_with(cx, |window, _| window.details.clone());
                        details.update(cx, |panel, cx| panel.apply_stats(session, stats, cx));
                    }
                    NetEvent::BanList(bans) => roster.update(cx, |_, cx| cx.emit(ui::BansArrived(bans.clone()))),
                    NetEvent::AccessRules(answer) => roster.update(cx, |_, cx| cx.emit(ui::AccessRulesArrived(answer.clone()))),
                    NetEvent::RegisteredNames(names) => roster.update(cx, |_, cx| cx.emit(ui::RegisteredNamesArrived(names.clone()))),
                    NetEvent::RegisteredUsers(users) => roster.update(cx, |_, cx| cx.emit(ui::RegisteredUsersArrived(users.clone()))),
                    // Only the connection status shows it (below).
                    NetEvent::Reconnecting => {}
                    NetEvent::PermissionsDropped => {
                        roster.update(cx, |view, cx| view.drop_permissions(cx));
                    }
                    NetEvent::PermissionDenied(permission_denied) => {
                        let notice = roster.update(cx, |view, cx| {
                            let notice = state::format_permission_denied(permission_denied, view.roster());
                            cx.emit(ui::ChannelNews::Refused(notice.clone().into()));
                            notice
                        });
                        notices.push(Notice { line: Some(notice), ..Notice::new(NoticeKind::Refused, SoundEvent::PermissionDenied) });
                    }
                    NetEvent::CertificateUntrusted { presented_cert_der, presented_pin, previous_pin, reason, presented_is_valid, retry } => {
                        let prompt = ui::cert_trust::CertificatePrompt {
                            presented_cert_der: presented_cert_der.clone(),
                            presented_pin: presented_pin.clone(),
                            previous_pin: previous_pin.clone(),
                            reason: reason.clone(),
                            presented_is_valid: *presented_is_valid,
                            retry: retry.clone(),
                        };
                        let net_bridge = net_bridge.clone();
                        cx.update(|cx| ui::cert_trust::open(net_bridge, prompt, cx));
                    }
                    NetEvent::TextMessage(text_message) => {
                        let text_message = text_message.clone();
                        // STEP 5.6 round 2: diagnosing "images/emoji from the original client never
                        // show up" — there was previously no visibility at all into whether a
                        // TextMessage arrives in the first place, or what its raw HTML actually looks
                        // like (only ever confirmed that a *given* string decodes correctly in
                        // isolation, never what a real client's own outgoing image message contains).
                        // Truncated, not the full body — an image can legitimately be large
                        // (base64 inflates ~33%) and this is a debug trace, not the message itself.
                        // The truncation happens inline as a field expression (not a `let` above this
                        // macro call) so it only runs when the `rumble=debug` target is actually
                        // enabled, instead of allocating on every incoming message unconditionally.
                        tracing::debug!(
                            actor = ?text_message.actor,
                            channel_id = ?text_message.channel_id,
                            tree_id = ?text_message.tree_id,
                            session = ?text_message.session,
                            len = text_message.message.len(),
                            preview = %text_message.message.chars().take(500).collect::<String>(),
                            "incoming text message"
                        );
                        let (sender_name, ignored) = match text_message.actor {
                            Some(actor) => roster.update(cx, |view, cx| {
                                (view.roster().user_display_name(actor).map(String::from), view.ignores_messages_from(cx, actor))
                            }),
                            None => (None, false),
                        };
                        // "Ignore messages": dropped without a trace or a sound, as upstream (`msgTextMessage`).
                        if !ignored {
                            let (sound, text) = chat.update(cx, |view, cx| {
                                let sound = view.push_incoming(&text_message, sender_name.clone());
                                cx.notify();
                                (sound, view.log().messages.back().map(|message| message.document.to_plain_text()))
                            });
                            let kind = if sound == SoundEvent::PrivateTextMessage { NoticeKind::PrivateMessage } else { NoticeKind::ChannelMessage };
                            let place = text_message.channel_id.first().or(text_message.tree_id.first());
                            let desktop = roster.read_with(cx, |view, cx| {
                                let text = text.filter(|_| cx.global::<state::SettingsStore>().settings().notices.show_message_text);
                                let place = place.and_then(|id| view.roster().channel_display_name(*id));
                                message_notification(sender_name.as_deref().unwrap_or("The server"), place, text)
                            });
                            notices.push(Notice { desktop: Some(desktop), from: text_message.actor, ..Notice::new(kind, sound) });
                        }
                    }
                }

                cx.update(|cx| {
                    for notice in notices {
                        tell(notice, &roster, &chat, &sound_engine, cx);
                    }
                });

                if window_handle.update(cx, |_, _, _| ()).is_err() {
                    break; // the window was closed
                }
                root.update(cx, |window_state, cx| {
                    window_state.connection.apply(&event);
                    cx.notify();
                });
                cx.update(|cx| ui::connection_status::apply_event(&event, cx));
                if let NetEvent::ServerDisconnected { cause: net::DisconnectCause::Refused { kind, retry, .. }, retry_in: None } = &event {
                    cx.update(|cx| ui::connecting::ask_again(*kind, retry, net_bridge.clone(), window_handle.into(), cx));
                }
            }
        })
        .detach();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_notification_says_who_wrote_and_what_only_if_wanted() {
        let shown = |place, text: Option<&str>| message_notification("Anna", place, text.map(str::to_string));
        assert_eq!(shown(None, Some("Hi")), DesktopText { title: "Anna".into(), body: "Hi".into() });
        assert_eq!(shown(Some("Lobby"), Some("Hi")), DesktopText { title: "Anna in Lobby".into(), body: "Hi".into() });
        assert_eq!(shown(None, None).body, "Wrote to you");
        assert_eq!(shown(Some("Lobby"), Some(" ")).body, "Wrote in the channel");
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
}
