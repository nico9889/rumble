//! Recording as the user sees it (PLAN.md STEP 13): the window that starts one, and the mark in the title bar while it runs.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gpui::{
    div, prelude::*, px, size, App, Bounds, Context, Entity, Global, IntoElement, PathPromptOptions, Render, SharedString, Subscription, Task, Window, WindowBounds,
    WindowDecorations, WindowOptions,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::radio::RadioGroup;
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, Icon, IconName, Root, Sizable, TitleBar};

use super::connection_status::{self, Phase};
use super::single_window::SingleWindow;
use super::{colors, RosterView, RECORDING_ICON};
use crate::net::NetworkBridge;
use crate::recording::{Format, Layout, News, Outcome, Plan};
use crate::sound::SoundEvent;
use crate::state::{DesktopText, Notice, NoticeKind, SettingsStore};

/// The recording that runs, if there is one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct RecordingStatus {
    since: Option<Instant>,
}

impl Global for RecordingStatus {}

pub(crate) fn is_running(cx: &App) -> bool {
    cx.try_global::<RecordingStatus>().is_some_and(|status| status.since.is_some())
}

/// What to tell the user about `news`, and what it is about on the disk.
pub(crate) struct Told {
    pub(crate) line: String,
    pub(crate) place: Option<PathBuf>,
    pub(crate) notice: Notice,
}

/// Takes over what became of a recording.
pub(crate) fn apply(news: &News, cx: &mut App) -> Told {
    let since = match news {
        News::Started { since, .. } => Some(*since),
        News::Ended(_) => None,
    };
    cx.set_global(RecordingStatus { since });
    let notice = Notice::new(NoticeKind::Recording, SoundEvent::Recording);
    match news {
        News::Started { .. } => Told { line: "Recording started.".into(), place: None, notice },
        News::Ended(outcome) => {
            let desktop = outcome.problem.clone().map(|body| DesktopText { title: "Recording stopped".into(), body });
            Told { line: ended_text(outcome), place: outcome.place.clone(), notice: Notice { desktop, ..notice } }
        }
    }
}

/// What to tell the user if there is no recording because of `reason`.
pub(crate) fn refused(reason: &str) -> Told {
    let desktop = Some(DesktopText { title: "Not recording".into(), body: reason.to_string() });
    let notice = Notice { sound: None, desktop, ..Notice::new(NoticeKind::Recording, SoundEvent::Recording) };
    Told { line: format!("Not recording. {reason}"), place: None, notice }
}

fn ended_text(outcome: &Outcome) -> String {
    let mut text = "Recording stopped.".to_string();
    if let Some(problem) = &outcome.problem {
        text.push_str(&format!(" {problem}"));
    } else if outcome.place.is_none() {
        text.push_str(" Nobody spoke, so there are no files.");
    }
    if !outcome.left_out.is_zero() {
        let seconds = outcome.left_out.as_secs_f64();
        text.push_str(&format!(" The disk was too slow: {seconds:.1} s of voices are missing."));
    }
    text
}

/// Why no recording can start now, for a menu entry that cannot be used; `Ok` if one can.
pub(crate) fn can_start(roster: &RosterView, cx: &App) -> Result<(), &'static str> {
    if roster.roster().limits.recording == Some(false) {
        Err("Recording is not allowed on this server")
    } else if is_running(cx) || connection_status::current(cx).phase != Phase::Connected {
        Err("Record…")
    } else {
        Ok(())
    }
}

type RecordWindowState = SingleWindow<RecordWindow, Root>;

/// Opens the window that starts a recording, or brings it to the front.
pub(crate) fn open(roster: Entity<RosterView>, net_bridge: Rc<NetworkBridge>, cx: &mut App) {
    if RecordWindowState::is_opening(cx) || RecordWindowState::update_open(cx, |_, window, _| window.activate_window()) {
        return;
    }
    let bounds = Bounds::centered(None, size(px(460.), px(430.)), cx);
    RecordWindowState::open(
        cx,
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitleBar::title_bar_options()),
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            window.set_window_title("Record");
            let content = cx.new(|cx| RecordWindow::new(roster, net_bridge, cx));
            cx.new(|cx| Root::new(content, window, cx))
        },
    );
}

struct RecordWindow {
    roster: Entity<RosterView>,
    net_bridge: Rc<NetworkBridge>,
    /// Why no other folder could be chosen.
    problem: Option<SharedString>,
    _subscriptions: [Subscription; 4],
}

impl RecordWindow {
    fn new(roster: Entity<RosterView>, net_bridge: Rc<NetworkBridge>, cx: &mut Context<Self>) -> Self {
        let subscriptions = [
            connection_status::observe(cx),
            cx.observe(&roster, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            cx.observe_global::<RecordingStatus>(|_, cx| cx.notify()),
        ];
        Self { roster, net_bridge, problem: None, _subscriptions: subscriptions }
    }

    /// Why the button does nothing now.
    fn obstacle(&self, cx: &App) -> Option<&'static str> {
        if self.roster.read(cx).roster().limits.recording == Some(false) {
            Some("This server does not allow recording.")
        } else if is_running(cx) {
            Some("A recording is running.")
        } else if connection_status::current(cx).phase != Phase::Connected {
            Some("You are not connected to a server.")
        } else {
            None
        }
    }

    fn start(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let choices = &cx.global::<SettingsStore>().settings().recording;
        let title = connection_status::current(cx).target.map_or_else(String::new, |target| target.server.name.clone());
        let plan = Plan { layout: choices.layout, format: choices.format, folder: folder(cx), title };
        self.net_bridge.start_recording(plan);
        window.remove_window();
    }

    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Choose".into()) });
        cx.spawn(async move |this, cx| {
            let problem = match chosen.await {
                Ok(Ok(paths)) => {
                    if let Some(path) = paths.and_then(|mut paths| paths.pop()) {
                        cx.update(|cx| cx.global_mut::<SettingsStore>().change_recording(|choices| choices.folder = Some(path)));
                    }
                    None
                }
                Ok(Err(e)) => Some(format!("Unable to open the folder chooser: {e}.").into()),
                // The window that asked is gone.
                Err(_) => None,
            };
            let _ = this.update(cx, |this, cx| {
                this.problem = problem;
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for RecordWindow {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        const LAYOUTS: [Layout; 2] = [Layout::Mixed, Layout::Separate];
        const FORMATS: [Format; 2] = [Format::Opus, Format::Wav];
        let choices = cx.global::<SettingsStore>().settings().recording.clone();
        let folder = folder(cx);
        let obstacle = self.obstacle(cx);
        let title = |text: &'static str| div().text_sm().font_weight(gpui::FontWeight::SEMIBOLD).child(text);
        let layouts = RadioGroup::vertical("record-layout")
            .children(["One file with everybody", "A file for each person"])
            .selected_index(LAYOUTS.iter().position(|layout| *layout == choices.layout))
            .on_change(|index, _, cx| cx.global_mut::<SettingsStore>().change_recording(|choices| choices.layout = LAYOUTS[*index]));
        let formats = RadioGroup::vertical("record-format")
            .children(["Opus, for small files", "WAV, uncompressed and large"])
            .selected_index(FORMATS.iter().position(|format| *format == choices.format))
            .on_change(|index, _, cx| cx.global_mut::<SettingsStore>().change_recording(|choices| choices.format = FORMATS[*index]));
        let whole_path = SharedString::from(folder.display().to_string());
        let note = |icon: Icon, text: SharedString| {
            h_flex().gap_2().items_start().text_sm().child(icon.flex_none().mt(px(4.)).text_color(cx.theme().muted_foreground)).child(div().flex_1().min_w_0().child(text))
        };
        v_flex()
            .size_full()
            .child(TitleBar::new().child(div().text_sm().child("Record")))
            .child(
                v_flex()
                    .id("record-content")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_4()
                    .gap_4()
                    .child(v_flex().gap_2().child(title("Files")).child(layouts))
                    .child(v_flex().gap_2().child(title("Format")).child(formats))
                    .child(
                        v_flex().gap_2().child(title("Folder")).child(
                            h_flex()
                                .gap_2()
                                .items_center()
                                .child(
                                    div()
                                        .id("record-folder")
                                        .flex_1()
                                        .min_w_0()
                                        .truncate()
                                        .text_sm()
                                        .child(shown_path(&folder))
                                        .tooltip(move |window, cx| Tooltip::new(whole_path.clone()).build(window, cx)),
                                )
                                .child(Button::new("record-choose-folder").small().icon(IconName::FolderOpen).label("Choose…").on_click(cx.listener(|this, _, _, cx| this.choose_folder(cx)))),
                        ),
                    )
                    .children(self.problem.clone().map(|problem| note(Icon::new(IconName::TriangleAlert), problem)))
                    .child(note(Icon::empty().path("icons/rumble/users.svg"), "Everybody on the server is told that you are recording.".into())),
            )
            .child(
                h_flex()
                    .p_4()
                    .gap_3()
                    .items_center()
                    .justify_end()
                    .border_t_1()
                    .border_color(cx.theme().border)
                    .children(obstacle.map(|obstacle| div().flex_1().min_w_0().text_sm().text_color(cx.theme().muted_foreground).child(obstacle)))
                    .child(
                        Button::new("record-start")
                            .primary()
                            .icon(Icon::empty().path(RECORDING_ICON))
                            .label("Start recording")
                            .disabled(obstacle.is_some())
                            .on_click(cx.listener(|this, _, window, cx| this.start(window, cx))),
                    ),
            )
    }
}

/// Where recordings go: where the user chose, or in "Rumble" in their documents.
fn folder(cx: &App) -> PathBuf {
    if let Some(chosen) = &cx.global::<SettingsStore>().settings().recording.folder {
        return chosen.clone();
    }
    let dirs = directories::UserDirs::new();
    let documents = dirs.as_ref().map(|dirs| dirs.document_dir().unwrap_or(dirs.home_dir()));
    let folder = documents.unwrap_or(Path::new("")).join("Rumble");
    if cfg!(target_os = "linux") && Path::new("/.flatpak-info").exists() && !folder.is_dir() {
        // The sandbox makes this folder if it may use it. Without it, its home is gone when rumble ends, but for the data.
        let (qualifier, organization, application) = crate::app_identity::PROJECT_DIRS_IDENTIFIER;
        if let Some(dirs) = directories::ProjectDirs::from(qualifier, organization, application) {
            return dirs.data_dir().join("recordings");
        }
    }
    folder
}

/// A path as one recognizes it: from the documents or the home folder on, or only its name where the desktop's file chooser
/// gives a sandbox a path of its own.
fn shown_path(path: &Path) -> SharedString {
    let name = path.file_name().unwrap_or(path.as_os_str());
    if cfg!(target_os = "linux") && path.starts_with("/run/") {
        return name.to_string_lossy().into_owned().into();
    }
    let dirs = directories::UserDirs::new();
    let in_home = dirs.as_ref().and_then(|dirs| path.strip_prefix(dirs.home_dir()).ok());
    in_home.unwrap_or(path).display().to_string().into()
}

/// The red mark with the time and the button that ends the recording, for the title bar. Shows nothing without a recording.
/// Its own view, so that the passing time does not draw the whole window again.
pub(crate) struct RecordingMark {
    net_bridge: Rc<NetworkBridge>,
    /// Draws it again each second.
    clock: Option<Task<()>>,
    _subscription: Subscription,
}

impl RecordingMark {
    pub(crate) fn new(net_bridge: Rc<NetworkBridge>, cx: &mut Context<Self>) -> Self {
        let subscription = cx.observe_global::<RecordingStatus>(|this, cx| this.follow(cx));
        let mut mark = Self { net_bridge, clock: None, _subscription: subscription };
        mark.follow(cx);
        mark
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        self.clock = is_running(cx).then(|| {
            cx.spawn(async move |this, cx| {
                while this.update(cx, |_, cx| cx.notify()).is_ok() {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                }
            })
        });
        cx.notify();
    }
}

impl Render for RecordingMark {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let since = cx.try_global::<RecordingStatus>().and_then(|status| status.since);
        div().flex_none().children(since.map(|since| {
            h_flex()
                .id("recording-mark")
                .debug_selector(|| "recording-mark".to_string())
                .gap_1p5()
                .items_center()
                .text_sm()
                .child(
                    h_flex()
                        .id("recording-time")
                        .gap_1p5()
                        .items_center()
                        .role(gpui::Role::Status)
                        .aria_label("Recording")
                        .child(Icon::empty().path(RECORDING_ICON).text_color(colors::recording(cx)))
                        .child(time_text(since.elapsed()))
                        .tooltip(|window, cx| Tooltip::new("Recording").build(window, cx)),
                )
                .child(
                    Button::new("stop-recording")
                        .debug_selector(|| "stop-recording".to_string())
                        .outline()
                        .xsmall()
                        .icon(Icon::empty().path("icons/rumble/circle-stop.svg"))
                        .label("Stop")
                        .accessibility_label("Stop recording")
                        .on_click(cx.listener(|this, _, _, _| this.net_bridge.stop_recording())),
                )
        }))
    }
}

fn time_text(time: Duration) -> String {
    let seconds = time.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 { format!("{hours}:{minutes:02}:{seconds:02}") } else { format!("{minutes}:{seconds:02}") }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_time_has_hours_only_after_the_first() {
        for (seconds, text) in [(0, "0:00"), (65, "1:05"), (3599, "59:59"), (3600, "1:00:00"), (36_061, "10:01:01")] {
            assert_eq!(time_text(Duration::from_secs(seconds)), text);
        }
    }

    #[test]
    fn the_end_of_a_recording_says_what_is_missing() {
        let whole = Outcome { place: Some("x".into()), problem: None, left_out: Duration::ZERO };
        assert_eq!(ended_text(&whole), "Recording stopped.");
        let full = Outcome { problem: Some("The disk is full.".into()), left_out: Duration::from_millis(1240), ..whole.clone() };
        assert_eq!(ended_text(&full), "Recording stopped. The disk is full. The disk was too slow: 1.2 s of voices are missing.");
        assert_eq!(ended_text(&Outcome { place: None, ..whole }), "Recording stopped. Nobody spoke, so there are no files.");
    }

    #[test]
    fn a_folder_is_shown_as_one_knows_it() {
        let home = directories::UserDirs::new().expect("tests have a home folder").home_dir().to_path_buf();
        assert_eq!(shown_path(&home.join("Documents").join("Rumble")), Path::new("Documents").join("Rumble").display().to_string());
        if cfg!(target_os = "linux") {
            assert_eq!(shown_path(Path::new("/run/user/1000/doc/1a2b/Talks")), "Talks");
            assert_eq!(shown_path(Path::new("/media/disk/Talks")), "/media/disk/Talks");
        }
    }
}
