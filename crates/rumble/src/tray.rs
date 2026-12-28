//! The icon in the system tray: whether one is heard, at a glance, and the most used commands without the window.
//!
//! No type of the crate `tray-icon` leaves this module. The crate shows the icon from a thread of its own on Linux and
//! reports clicks through one handler for the whole program, which passes them on to the interface thread.

use std::sync::Arc;

use gpui::{App, Entity, Global, SvgRenderer};
use tray_icon::menu::{CheckMenuItem, Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent};

use crate::state::{SettingsStore, User};
use crate::ui::connection_status::{self, ConnectionStatus, Phase};
use crate::ui::recording::{self, RecordingStatus};
use crate::ui::{RosterView, app_menu, background, talking_ui};
use crate::desktop;

/// What the icon is a picture of.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Picture {
    Offline,
    Quiet,
    Talking,
    Muted,
    Deafened,
}

impl Picture {
    fn svg(self) -> &'static [u8] {
        match self {
            Self::Offline => include_bytes!("../assets/icons/tray/offline.svg"),
            Self::Quiet => include_bytes!("../assets/icons/tray/quiet.svg"),
            Self::Talking => include_bytes!("../assets/icons/tray/talking.svg"),
            Self::Muted => include_bytes!("../assets/icons/tray/muted.svg"),
            Self::Deafened => include_bytes!("../assets/icons/tray/deafened.svg"),
        }
    }

    fn drawing(self, recording: bool) -> Vec<u8> {
        const MARK: &[u8] = br##"<circle cx="100" cy="28" r="23" fill="#e5293b" stroke="#fff" stroke-width="7"/></svg>"##;
        let mut svg = self.svg().trim_ascii_end().to_vec();
        if recording && svg.ends_with(b"</svg>") {
            svg.truncate(svg.len() - b"</svg>".len());
            svg.extend_from_slice(MARK);
        }
        svg
    }

    /// Large enough for the panels of high resolution screens; the desktop makes it smaller.
    /// With `recording`, a red mark is on it.
    fn icon(self, recording: bool, renderer: &SvgRenderer) -> Option<Icon> {
        /// Of the pictures' 128 pixels.
        const SCALE: f32 = 0.25;
        let image = renderer.render_single_frame(&self.drawing(recording), SCALE).ok()?;
        let size = image.size(0);
        let mut pixels = image.as_bytes(0)?.to_vec();
        // gpui has blue first.
        for [blue, _, red, _] in pixels.as_chunks_mut().0 {
            std::mem::swap(blue, red);
        }
        Icon::from_rgba(pixels, size.width.0.try_into().ok()?, size.height.0.try_into().ok()?).ok()
    }
}

/// One's own state, as far as the icon tells it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Own {
    connected: bool,
    self_mute: bool,
    self_deaf: bool,
    /// By the server or its rules.
    muted_there: bool,
    deafened_there: bool,
    talking: bool,
}

impl Own {
    /// `user` is oneself on the server.
    fn new(connected: bool, self_mute: bool, self_deaf: bool, user: Option<&User>) -> Self {
        Self {
            connected,
            self_mute,
            self_deaf,
            muted_there: user.is_some_and(|user| user.mute || user.suppress),
            deafened_there: user.is_some_and(|user| user.deaf),
            talking: user.is_some_and(|user| user.talking.is_some()),
        }
    }

    fn picture(self) -> Picture {
        match self {
            Self { connected: false, .. } => Picture::Offline,
            Self { self_deaf: true, .. } | Self { deafened_there: true, .. } => Picture::Deafened,
            Self { self_mute: true, .. } | Self { muted_there: true, .. } => Picture::Muted,
            Self { talking: true, .. } => Picture::Talking,
            _ => Picture::Quiet,
        }
    }

    /// Without the talking, which changes too often for a text.
    fn words(self) -> Option<&'static str> {
        match self {
            Self { connected: false, .. } => None,
            Self { self_deaf: true, .. } => Some("Deafened"),
            Self { deafened_there: true, .. } => Some("Deafened by the server"),
            Self { self_mute: true, .. } => Some("Muted"),
            Self { muted_there: true, .. } => Some("Muted by the server"),
            _ => None,
        }
    }
}

/// All that the icon and its menu show.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Shown {
    own: Own,
    recording: bool,
    /// Also while a lost connection is made again.
    can_disconnect: bool,
    /// The connection, and what keeps one from being heard.
    text: String,
    talking_ui: bool,
    window_open: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    /// A click on the icon itself.
    Click,
    ShowOrHide,
    Mute,
    Deafen,
    TalkingUi,
    StopRecording,
    Disconnect,
    Quit,
}

impl Command {
    /// Those in the menu.
    const ENTRIES: [Self; 7] = [Self::ShowOrHide, Self::Mute, Self::Deafen, Self::TalkingUi, Self::StopRecording, Self::Disconnect, Self::Quit];

    fn id(self) -> &'static str {
        match self {
            Self::Click => "click",
            Self::ShowOrHide => "show-or-hide",
            Self::Mute => "mute",
            Self::Deafen => "deafen",
            Self::TalkingUi => "talking-ui",
            Self::StopRecording => "stop-recording",
            Self::Disconnect => "disconnect",
            Self::Quit => "quit",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ENTRIES.into_iter().find(|command| command.id() == id)
    }
}

struct Entries {
    show_or_hide: MenuItem,
    mute: CheckMenuItem,
    deafen: CheckMenuItem,
    talking_ui: CheckMenuItem,
    stop_recording: MenuItem,
    disconnect: MenuItem,
}

impl Entries {
    fn new() -> tray_icon::menu::Result<(Self, Menu)> {
        let entries = Self {
            show_or_hide: MenuItem::with_id(Command::ShowOrHide.id(), "Show rumble", true, None),
            mute: CheckMenuItem::with_id(Command::Mute.id(), "Mute", true, false, None),
            deafen: CheckMenuItem::with_id(Command::Deafen.id(), "Deafen", true, false, None),
            talking_ui: CheckMenuItem::with_id(Command::TalkingUi.id(), "Talking UI", true, false, None),
            stop_recording: MenuItem::with_id(Command::StopRecording.id(), "Stop recording", false, None),
            disconnect: MenuItem::with_id(Command::Disconnect.id(), "Disconnect", true, None),
        };
        let quit = MenuItem::with_id(Command::Quit.id(), "Quit", true, None);
        let line = PredefinedMenuItem::separator;
        let menu = Menu::with_items(&[
            &entries.show_or_hide,
            &line(),
            &entries.mute,
            &entries.deafen,
            &entries.talking_ui,
            &line(),
            &entries.stop_recording,
            &entries.disconnect,
            &quit,
        ])?;
        Ok((entries, menu))
    }

    fn show(&self, shown: &Shown) {
        self.show_or_hide.set_text(if shown.window_open { "Hide rumble" } else { "Show rumble" });
        self.mute.set_checked(shown.own.self_mute);
        self.deafen.set_checked(shown.own.self_deaf);
        self.talking_ui.set_checked(shown.talking_ui);
        self.stop_recording.set_enabled(shown.recording);
        self.disconnect.set_enabled(shown.can_disconnect);
    }
}

struct Present {
    icon: TrayIcon,
    entries: Entries,
    /// `None` before the first time.
    shown: Option<Shown>,
}

struct Tray {
    roster: Entity<RosterView>,
    present: Option<Present>,
    /// The system refused the icon. Asked again only when the user turns it on again.
    refused: bool,
    /// Whether the desktop shows such icons.
    displayed: bool,
}

impl Global for Tray {}

/// Begins to show the icon, if the settings want it.
pub(crate) fn init(roster: Entity<RosterView>, cx: &mut App) {
    let (pressed, commands) = async_channel::unbounded();
    MenuEvent::set_event_handler(Some(Arc::new({
        let pressed = pressed.clone();
        move |event: MenuEvent| {
            if let Some(command) = Command::from_id(event.id().0.as_str()) {
                let _ = pressed.try_send(command);
            }
        }
    })));
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = event {
            let _ = pressed.try_send(Command::Click);
        }
    }));
    cx.spawn(async move |cx| {
        while let Ok(command) = commands.recv().await {
            cx.update(|cx| run(command, cx));
        }
    })
    .detach();

    cx.set_global(Tray { roster: roster.clone(), present: None, refused: false, displayed: false });
    cx.observe(&roster, |_, cx| refresh(cx)).detach();
    cx.observe_global::<ConnectionStatus>(refresh).detach();
    cx.observe_global::<SettingsStore>(refresh).detach();
    cx.observe_global::<RecordingStatus>(refresh).detach();
    refresh(cx);
}

/// Whether the user sees the icon now.
pub(crate) fn is_shown(cx: &App) -> bool {
    cx.try_global::<Tray>().is_some_and(|tray| tray.displayed && tray.present.is_some())
}

/// Whether the desktop has a place for such icons.
pub(crate) fn is_displayed(cx: &App) -> bool {
    cx.try_global::<Tray>().is_some_and(|tray| tray.displayed)
}

/// Takes note of whether the desktop shows such icons.
pub(crate) fn set_displayed(displayed: bool, cx: &mut App) {
    if cx.has_global::<Tray>() {
        cx.global_mut::<Tray>().displayed = displayed;
        // The settings page says it.
        cx.refresh_windows();
    }
}

/// Brings the icon, its menu and the status of the desktop's list of background programs up to date. Cheap if nothing changed.
pub(crate) fn refresh(cx: &mut App) {
    let Some(tray) = cx.try_global::<Tray>() else { return };
    let roster = tray.roster.clone();
    let shown = shown(&roster, cx);
    desktop::set_status(&shown.text, cx);

    let wanted = cx.global::<SettingsStore>().settings().show_tray_icon;
    let renderer = cx.svg_renderer();
    let tray = cx.global_mut::<Tray>();
    if !wanted {
        tray.present = None;
        tray.refused = false;
        return;
    }
    if tray.present.is_none() && !tray.refused {
        match present(&shown, &renderer) {
            Ok(present) => tray.present = Some(present),
            Err(e) => {
                tracing::warn!("no icon in the system tray: {e}");
                tray.refused = true;
            }
        }
    }
    let Some(present) = tray.present.as_mut().filter(|present| present.shown.as_ref() != Some(&shown)) else { return };
    let before = present.shown.as_ref();
    let picture = |shown: &Shown| (shown.own.picture(), shown.recording);
    if before.map(picture) != Some(picture(&shown)) {
        if let Err(e) = present.icon.set_icon(shown.own.picture().icon(shown.recording, &renderer)) {
            tracing::warn!("cannot change the icon in the system tray: {e}");
        }
    }
    if before.map(|before| &before.text) != Some(&shown.text) {
        let _ = present.icon.set_tooltip(Some(&shown.text));
    }
    present.entries.show(&shown);
    present.shown = Some(shown);
}

fn present(shown: &Shown, renderer: &SvgRenderer) -> Result<Present, Box<dyn std::error::Error>> {
    let (entries, menu) = Entries::new()?;
    let mut icon = TrayIconBuilder::new()
        .with_id("rumble")
        .with_menu(Box::new(menu))
        .with_menu_on_left_click(false)
        .with_tooltip(&shown.text);
    if let Some(picture) = shown.own.picture().icon(shown.recording, renderer) {
        icon = icon.with_icon(picture);
    }
    // On macOS the title would stand next to the icon.
    if cfg!(target_os = "linux") {
        icon = icon.with_title("Rumble");
    }
    Ok(Present { icon: icon.build()?, entries, shown: None })
}

fn shown(roster: &Entity<RosterView>, cx: &mut App) -> Shown {
    let status = connection_status::current(cx);
    let connected = status.phase == Phase::Connected;
    let view = roster.read(cx);
    let roster = view.roster();
    let user = roster.my_session.and_then(|session| roster.users.get(&session));
    let own = Own::new(connected, view.self_mute(), view.self_deaf(), user);
    let channel = roster.my_channel_id().and_then(|id| roster.channel_display_name(id));
    let connection = status.status_line(channel).unwrap_or_else(|| "Not connected".to_string());
    let recording = recording::is_running(cx);
    let text = match (own.words(), recording) {
        (Some(words), false) => format!("{words} in {connection}"),
        (Some(words), true) => format!("Recording, {} in {connection}", words.to_lowercase()),
        (None, false) => connection,
        (None, true) => format!("Recording, {connection}"),
    };
    Shown { own, recording, can_disconnect: status.connected_target().is_some(), text, talking_ui: talking_ui::is_open(cx), window_open: background::is_open(cx) }
}

fn run(command: Command, cx: &mut App) {
    let Some(tray) = cx.try_global::<Tray>() else { return };
    let roster = tray.roster.clone();
    match command {
        // While the menu is open the window does not have the keyboard, so only the click asks who has it.
        Command::Click if background::is_open(cx) && cx.active_window().is_some() => background::hide(cx),
        Command::ShowOrHide if background::is_open(cx) => background::hide(cx),
        Command::Click | Command::ShowOrHide => background::show(cx),
        Command::Mute => roster.update(cx, |view, cx| view.toggle_self_mute(cx)),
        Command::Deafen => roster.update(cx, |view, cx| view.toggle_self_deaf(cx)),
        Command::TalkingUi => app_menu::toggle_talking_ui(cx),
        Command::StopRecording => app_menu::stop_recording(cx),
        Command::Disconnect => app_menu::disconnect(cx),
        Command::Quit => background::quit_requested(cx),
    }
    refresh(cx);
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use mumble_client::mumble_proto::tcp::UserState;

    use super::*;

    const QUIET: Own = Own { connected: true, self_mute: false, self_deaf: false, muted_there: false, deafened_there: false, talking: false };

    #[test]
    fn the_picture_tells_first_what_keeps_one_from_the_others() {
        let picture = |own: Own| (own.picture(), own.words());
        assert_eq!(picture(QUIET), (Picture::Quiet, None));
        assert_eq!(picture(Own { talking: true, ..QUIET }), (Picture::Talking, None));
        assert_eq!(picture(Own { talking: true, muted_there: true, ..QUIET }), (Picture::Muted, Some("Muted by the server")));
        assert_eq!(picture(Own { self_mute: true, muted_there: true, ..QUIET }), (Picture::Muted, Some("Muted")));
        assert_eq!(picture(Own { self_mute: true, deafened_there: true, ..QUIET }), (Picture::Deafened, Some("Deafened by the server")));
        assert_eq!(picture(Own { self_mute: true, self_deaf: true, ..QUIET }), (Picture::Deafened, Some("Deafened")));
        assert_eq!(picture(Own { self_deaf: true, ..Own::default() }), (Picture::Offline, None), "there is nobody to hear");
    }

    #[test]
    fn a_suppressed_user_is_muted_there() {
        let mut roster = crate::state::Roster::default();
        roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), suppress: Some(true), ..Default::default() });
        assert_eq!(Own::new(true, false, false, roster.users.get(&1)), Own { muted_there: true, ..QUIET });
    }

    #[test]
    fn each_entry_of_the_menu_leads_to_its_command() {
        for command in Command::ENTRIES {
            assert_eq!(Command::from_id(command.id()), Some(command));
        }
        assert_eq!(Command::from_id("other"), None);
    }

    #[gpui::test]
    async fn the_menu_hides_a_window_that_nobody_looks_at_and_a_click_raises_it(cx: &mut gpui::TestAppContext) {
        let (root, _dir) = background::tests::opened(cx);
        let roster = root.read_with(cx, |root, _| root.roster.clone());
        cx.update(|cx| cx.set_global(Tray { roster, present: None, refused: true, displayed: true }));
        let [window] = cx.windows()[..] else { panic!("one window is open") };
        let mut window = gpui::VisualTestContext::from_window(window, cx);
        window.update(|window, _| window.activate_window());
        window.run_until_parked();
        window.deactivate_window();

        let press = |command| {
            cx.update(|cx| run(command, cx));
            cx.run_until_parked();
            cx.windows().len()
        };
        assert_eq!(press(Command::Click), 1);
        assert_eq!(press(Command::ShowOrHide), 0);
        assert_eq!(press(Command::ShowOrHide), 1);
    }

    #[gpui::test]
    fn every_picture_can_be_drawn(cx: &mut gpui::TestAppContext) {
        let renderer = cx.update(|cx| cx.svg_renderer());
        for picture in [Picture::Offline, Picture::Quiet, Picture::Talking, Picture::Muted, Picture::Deafened] {
            assert!(picture.icon(false, &renderer).is_some(), "{picture:?}");
            assert!(picture.icon(true, &renderer).is_some(), "{picture:?}");
            let red_pixels = |recording| {
                let image = renderer.render_single_frame(&picture.drawing(recording), 0.25).unwrap();
                image.as_bytes(0).unwrap().as_chunks::<4>().0.iter().filter(|[blue, green, red, _]| *red > 200 && *green < 80 && *blue < 100).count()
            };
            assert!(red_pixels(true) > red_pixels(false) + 200, "{picture:?}");
        }
        let image = renderer.render_single_frame(Picture::Quiet.svg(), 0.25).unwrap();
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (64, 64));
    }
}
