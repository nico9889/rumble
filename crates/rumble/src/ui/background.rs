//! The main window as a guest: it can be closed while rumble goes on in the background, connected, and opened again.
//!
//! What the window shows ([`RumbleWindow`] with the chat and the tree) lives as long as rumble and moves from one window to
//! the next. No toolkit function hides a window on Linux, and GNOME lists a program among its "Background Apps" only while it
//! has no window at all, so going to the background closes all of them.

use std::cell::RefCell;
use std::future::Future;
use std::rc::Rc;
use std::time::Duration;

use gpui::{App, Bounds, Entity, Global, Window, WindowBounds, WindowDecorations, WindowHandle, WindowOptions, prelude::*, px, size};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::{DialogFooter, DialogId};
use gpui_component::menu::AppMenuBar;
use gpui_component::{Root, TitleBar, WindowExt};

use crate::net::{NetworkBridge, TransmitMode};
use crate::sound::SoundEngine;
use crate::state::{ClosingWhileConnected, SettingsStore, WindowGeometry};
use crate::ui::main_window::RumbleWindow;
use crate::ui::{RosterView, app_menu, connection_status};
use crate::global_shortcuts::{self, TalkKey};
use crate::{desktop, recording, tray};

/// How long quitting may take while a recording is completed.
const LONGEST_WAIT: Duration = Duration::from_secs(10);

type WindowTask = Box<dyn FnOnce(&mut Window, &mut App)>;

/// The window of [`MainWindow`].
#[derive(Clone, Copy)]
enum Place {
    Open(WindowHandle<Root>),
    Opening,
    /// In the background.
    Closed,
}

struct MainWindow {
    root: Entity<RumbleWindow>,
    place: Place,
    /// What waits for the next window.
    waiting: Vec<WindowTask>,
    /// The last question before closing.
    question: Option<DialogId>,
}

impl Global for MainWindow {}

/// Opens the first window, where it was closed the last time. The future ends when it is there, with its view.
pub(crate) fn open_first(
    roster: Entity<RosterView>,
    net_bridge: Rc<NetworkBridge>,
    sound_engine: Rc<Option<SoundEngine>>,
    app_menu_bar: Entity<AppMenuBar>,
    cx: &mut App,
) -> impl Future<Output = gpui::Result<Entity<RumbleWindow>>> + use<> {
    // The widgets of `gpui-component` need a `Root` as the view of the window, for its dialogs and notifications, so the
    // window's builder leaves the `RumbleWindow` inside it here.
    let built: Rc<RefCell<Option<Entity<RumbleWindow>>>> = Rc::default();
    let opening = open_window(
        {
            let built = built.clone();
            move |window, cx| {
                let root = cx.new(|cx| RumbleWindow::new(window, cx, roster, net_bridge, sound_engine, app_menu_bar));
                *built.borrow_mut() = Some(root.clone());
                root
            }
        },
        cx,
    );
    cx.spawn(async move |cx| {
        let window = opening.await?;
        let root = built.borrow_mut().take().expect("the window's builder has run");
        cx.update(|cx| install(window, root.clone(), cx));
        Ok(root)
    })
}

/// Makes `window`, which shows `root`, the main window. rumble ends when it closes, except for [`hide`].
pub(crate) fn install(window: WindowHandle<Root>, root: Entity<RumbleWindow>, cx: &mut App) {
    cx.set_global(MainWindow { root, place: Place::Open(window), waiting: Vec::new(), question: None });
    cx.on_window_closed(|cx, closed| {
        if matches!(cx.global::<MainWindow>().place, Place::Open(window) if gpui::AnyWindowHandle::from(window).window_id() == closed) {
            quit(cx);
        }
    })
    .detach();
}

fn open_window(
    root: impl FnOnce(&mut Window, &mut App) -> Entity<RumbleWindow> + 'static,
    cx: &mut App,
) -> gpui::Task<gpui::Result<WindowHandle<Root>>> {
    let bounds = cx
        .global::<SettingsStore>()
        .settings()
        .window_geometry
        .map(WindowGeometry::to_bounds)
        .unwrap_or_else(|| Bounds::centered(None, size(px(1024.0), px(768.0)), cx));
    cx.open_window(
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            // Client-side decorations: without this, `Root`'s `window_border()` wrapper (which always
            // renders — see `gpui_component::root::Root::render`) skips its resize-edge hitboxes and
            // shadow/border, and the platform draws no window chrome at all on setups without
            // server-side decoration support (observed on this project's dev environment) — no
            // titlebar, no resize. `TitleBar` (in `RumbleWindow::render`) supplies the
            // minimize/maximize/close buttons and drag-to-move that used to come from the OS.
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            let root = root(window, cx);
            window.on_window_should_close(cx, close_requested);
            cx.new(|cx| Root::new(root, window, cx))
        },
    )
}

/// Whether the main window is there, perhaps minimized.
pub(crate) fn is_open(cx: &App) -> bool {
    cx.try_global::<MainWindow>().is_some_and(|main| !matches!(main.place, Place::Closed))
}

/// Brings the main window in front, and opens it if there is none.
pub(crate) fn show(cx: &mut App) {
    show_then(|_, _| {}, cx);
}

/// Like [`show`], and runs `task` in the window.
pub(crate) fn show_then(task: impl FnOnce(&mut Window, &mut App) + 'static, cx: &mut App) {
    when_open(
        |window, cx| {
            window.activate_window();
            task(window, cx);
        },
        cx,
    );
    if cx.try_global::<MainWindow>().is_some_and(|main| matches!(main.place, Place::Closed)) {
        reopen(cx);
    }
}

/// Runs `task` at once, with the main window if there is one. Not for a caller that is using the window.
pub(crate) fn with_window(task: impl FnOnce(Option<&mut Window>, &mut App), cx: &mut App) {
    let mut task = Some(task);
    if let Some(MainWindow { place: Place::Open(window), .. }) = cx.try_global::<MainWindow>() {
        let window = *window;
        let _ = window.update(cx, |_, window, cx| {
            if let Some(task) = task.take() {
                task(Some(window), cx);
            }
        });
    }
    // Also if the window has just closed.
    if let Some(task) = task {
        task(None, cx);
    }
}

/// Runs `task` in the main window: now, or when there is one again.
pub(crate) fn when_open(task: impl FnOnce(&mut Window, &mut App) + 'static, cx: &mut App) {
    let Some(main) = cx.try_global::<MainWindow>() else { return };
    let Place::Open(window) = main.place else {
        cx.global_mut::<MainWindow>().waiting.push(Box::new(task));
        return;
    };
    // Not at once: the window may be in use by the caller.
    cx.defer(move |cx| {
        let _ = window.update(cx, |_, window, cx| task(window, cx));
    });
}

fn reopen(cx: &mut App) {
    let main = cx.global_mut::<MainWindow>();
    main.place = Place::Opening;
    let root = main.root.clone();
    let opening = open_window(
        move |window, cx| {
            root.update(cx, |root, cx| root.rehost(window, cx));
            root
        },
        cx,
    );
    cx.spawn(async move |cx| {
        let opened = opening.await;
        cx.update(|cx| match opened {
            Ok(window) => {
                let main = cx.global_mut::<MainWindow>();
                main.place = Place::Open(window);
                let waiting = std::mem::take(&mut main.waiting);
                for task in waiting {
                    when_open(task, cx);
                }
                tray::refresh(cx);
                app_menu::show_talking_ui_if_wanted(cx);
            }
            Err(e) => {
                tracing::error!("failed to open the main window again: {e}");
                cx.global_mut::<MainWindow>().place = Place::Closed;
            }
        });
    })
    .detach();
}

/// Closes all windows while rumble goes on.
pub(crate) fn hide(cx: &mut App) {
    // Not at once: the caller may be using one of them.
    cx.defer(|cx| {
        let Some(MainWindow { root, place: Place::Open(main_window), .. }) = cx.try_global::<MainWindow>() else { return };
        let (root, main_window) = (root.clone(), *main_window);
        let _ = main_window.update(cx, |_, window, cx| remember_place(window, cx));
        root.update(cx, |root, cx| root.leave_window(cx));
        cx.global_mut::<MainWindow>().place = Place::Closed;
        for window in cx.windows() {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
        tray::refresh(cx);
        desktop::enter_background(cx);
    });
}

/// Ends rumble, and the connection with it.
pub(crate) fn quit(cx: &mut App) {
    if let Some(main) = cx.try_global::<MainWindow>() {
        main.root.read(cx).net_bridge.disconnect();
        // The end of the connection ends a recording, whose files must be complete before rumble is gone.
        recording::wait_until_written(LONGEST_WAIT);
    }
    cx.quit();
}

/// Ends rumble, after a question in the main window if the user wants to be asked.
pub(crate) fn quit_requested(cx: &mut App) {
    if is_connected(cx) && cx.global::<SettingsStore>().settings().closing_while_connected == ClosingWhileConnected::Ask {
        show_then(|window, cx| ask(Question::Quit, window, cx), cx);
    } else {
        quit(cx);
    }
}

/// Also while a lost connection is made again: closing the window would end that too.
fn is_connected(cx: &App) -> bool {
    connection_status::current(cx).connected_target().is_some()
}

fn remember_place(window: &Window, cx: &mut App) {
    let bounds = window.window_bounds().get_bounds();
    cx.global_mut::<SettingsStore>().set_window_geometry(WindowGeometry::from_bounds(bounds));
}

/// Handles a request to close the main window, from the system's close button (`on_window_should_close`) or from the title
/// bar's own (`TitleBar::on_close_window`). While connected it does what the settings say. Returns whether the window may
/// close now, which ends rumble.
pub(crate) fn close_requested(window: &mut Window, cx: &mut App) -> bool {
    remember_place(window, cx);
    if !is_connected(cx) {
        return true;
    }
    match cx.global::<SettingsStore>().settings().closing_while_connected {
        ClosingWhileConnected::Quit => return true,
        ClosingWhileConnected::KeepRunning => keep_running(window, cx),
        ClosingWhileConnected::Ask => ask(Question::Close, window, cx),
    }
    false
}

/// Whether the user could open the window again: through the icon in the tray, or by starting rumble once more.
fn can_come_back(cx: &App) -> bool {
    tray::is_shown(cx) || desktop::is_reachable(cx)
}

fn keep_running(window: &mut Window, cx: &mut App) {
    if can_come_back(cx) {
        hide(cx);
    } else {
        window.minimize_window();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Question {
    Close,
    /// From the menu of the tray, where nothing else than quitting was meant.
    Quit,
}

fn ask(question: Question, window: &mut Window, cx: &mut App) {
    // The user may ask to close again while a question is there.
    if let Some(earlier) = cx.global_mut::<MainWindow>().question.take() {
        window.close_dialog_by_id(earlier, cx);
    }
    let comes_back = can_come_back(cx);
    let push_to_talk = cx.global::<SettingsStore>().settings().voice_options.transmit_mode == TransmitMode::Ptt;
    let needs_window = push_to_talk && !matches!(global_shortcuts::talk_key(cx), TalkKey::Desktop(_));
    let could_be_everywhere = global_shortcuts::status(cx) != global_shortcuts::Status::Unavailable;
    let dialog = window.open_alert_dialog(cx, move |alert, _, _| {
        let (title, description) = match question {
            Question::Quit => ("Disconnect and quit?", "You are still connected to a server."),
            Question::Close if comes_back && needs_window && could_be_everywhere => (
                "Keep rumble running?",
                "You are still connected to a server. In the background you hear the others, but push-to-talk needs the window. The Shortcuts settings can give it a key that works everywhere.",
            ),
            Question::Close if comes_back && needs_window => (
                "Keep rumble running?",
                "You are still connected to a server. In the background you hear the others, but push-to-talk needs the window.",
            ),
            Question::Close if comes_back => ("Keep rumble running?", "You are still connected to a server. In the background you hear the others and can talk."),
            Question::Close => ("Disconnect and quit?", "You are still connected to a server. You can also minimize the window."),
        };
        let button = |id, label| Button::new(id).label(label);
        let keep = (question == Question::Close).then(|| {
            button("keep-running", if comes_back { "Keep running" } else { "Minimize" }).primary().on_click(|_, window, cx| {
                window.close_dialog(cx);
                keep_running(window, cx);
            })
        });
        alert
            .title(title)
            .description(description)
            .footer(
                DialogFooter::new()
                    .child(button("cancel", "Cancel").on_click(|_, window, cx| window.close_dialog(cx)))
                    .child(button("quit", "Disconnect and quit").danger().on_click(|_, _, cx| quit(cx)))
                    .children(keep),
            )
    });
    cx.global_mut::<MainWindow>().question = Some(dialog);
}

// Coming back without the icon in the tray needs `desktop::linux`.
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod tests {
    use std::cell::Cell;

    use gpui::{TestAppContext, VisualTestContext};

    use super::*;
    use crate::net::{NetEvent, VoiceOptions};
    use crate::ui::connection_status::ConnectTarget;
    use crate::ui::main_window::test_support::TestSettingsDir;

    /// rumble with its main window open.
    pub(crate) fn opened(cx: &mut TestAppContext) -> (Entity<RumbleWindow>, TestSettingsDir) {
        let settings_dir = TestSettingsDir::new();
        let opening = cx.update(|cx| {
            gpui_component::init(cx);
            crate::ui::init(cx);
            cx.set_global(SettingsStore::at(settings_dir.path.join("settings.toml")));
            let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
            let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
            let app_menu_bar = app_menu::init(roster.clone(), net_bridge.clone(), None, cx);
            open_first(roster, net_bridge, Rc::new(None), app_menu_bar, cx)
        });
        let root = cx.foreground_executor().block_test(opening).expect("the window opens");
        cx.run_until_parked();
        (root, settings_dir)
    }

    fn connect(cx: &mut TestAppContext) {
        cx.update(|cx| {
            connection_status::begin_connecting(ConnectTarget::test("Home"), cx);
            connection_status::apply_event(&NetEvent::ServerConnected { session: 1 }, cx);
        });
    }

    fn choose(choice: ClosingWhileConnected, cx: &mut TestAppContext) {
        cx.update(|cx| cx.global_mut::<SettingsStore>().set_closing_while_connected(choice));
    }

    fn the_window(cx: &mut TestAppContext) -> VisualTestContext {
        let [window] = cx.windows()[..] else { panic!("one window is open, not {}", cx.windows().len()) };
        VisualTestContext::from_window(window, cx)
    }

    /// Whether the window may close, and whether there is a question then.
    fn close(cx: &mut TestAppContext) -> (bool, bool) {
        let mut window = the_window(cx);
        let result = window.update(|window, cx| (close_requested(window, cx), window.has_active_dialog(cx)));
        cx.run_until_parked();
        result
    }

    #[gpui::test]
    async fn closing_does_what_the_settings_say(cx: &mut TestAppContext) {
        let (_root, _dir) = opened(cx);
        cx.update(desktop::make_reachable);
        assert_eq!(close(cx), (true, false), "not connected");

        connect(cx);
        assert_eq!(close(cx), (false, true), "asked at first");
        assert_eq!(close(cx), (false, true));
        the_window(cx).update(|window, cx| {
            window.close_dialog(cx);
            assert!(!window.has_active_dialog(cx), "asking twice leaves one question");
        });

        choose(ClosingWhileConnected::Quit, cx);
        assert_eq!(close(cx), (true, false));
        choose(ClosingWhileConnected::KeepRunning, cx);
        assert_eq!(close(cx), (false, false));
        assert!(cx.windows().is_empty());
        assert!(!cx.update(|cx| is_open(cx)));
    }

    #[gpui::test]
    async fn only_a_way_back_lets_the_window_go(cx: &mut TestAppContext) {
        let (_root, _dir) = opened(cx);
        assert!(!cx.update(|cx| can_come_back(cx)), "the window is minimized then");
        cx.update(desktop::make_reachable);
        assert!(cx.update(|cx| can_come_back(cx)));
    }

    #[gpui::test]
    async fn everything_is_there_again_in_the_next_window(cx: &mut TestAppContext) {
        let (root, _dir) = opened(cx);
        connect(cx);
        let chat = root.read_with(cx, |root, _| root.chat.clone());
        let mut first = the_window(cx);
        let input = first.debug_bounds("chat-input").expect("the message box is drawn").center();
        first.simulate_click(input, gpui::Modifiers::default());
        first.simulate_input("half a mess");
        cx.update(app_menu::toggle_talking_ui);
        cx.run_until_parked();
        assert_eq!(cx.windows().len(), 2);

        cx.update(hide);
        cx.run_until_parked();
        assert!(cx.windows().is_empty(), "the Talking UI goes too");
        chat.update(cx, |chat, _| chat.push_system_message("while it was away"));
        let ran = Rc::new(Cell::new(0));
        cx.update(|cx| {
            let ran = ran.clone();
            when_open(move |_, _| ran.set(ran.get() + 1), cx);
        });
        cx.run_until_parked();
        assert_eq!((cx.windows().len(), ran.get()), (0, 0), "waiting opens nothing");

        cx.update(|cx| {
            show(cx);
            // Not a second window while the first one opens.
            show(cx);
        });
        cx.run_until_parked();
        assert_eq!(ran.get(), 1);
        assert_eq!(cx.windows().len(), 2, "the Talking UI is back");

        let main = cx.windows().into_iter().find(|window| window.downcast::<Root>().is_some()).expect("the main window is open");
        let mut second = VisualTestContext::from_window(main, cx);
        let input = second.debug_bounds("chat-input").expect("the message box is drawn").center();
        second.simulate_click(input, gpui::Modifiers::default());
        second.simulate_input("age");
        assert_eq!(chat.read_with(cx, |chat, cx| chat.written(cx)), "half a message");
        assert!(chat.read_with(cx, |chat, _| chat.log().messages.iter().any(|message| message.document.to_plain_text() == "while it was away")));
    }
}
