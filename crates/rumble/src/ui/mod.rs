//! `gpui`/`gpui-component` widgets. Isolated behind this module so the
//! widget library can be swapped without touching application logic.

mod about;
mod access_groups;
mod access_rules;
mod access_tokens;
pub mod app_menu;
pub mod assets;
pub mod audio_wizard;
pub(crate) mod background;
pub mod cert_trust;
mod avatar_dialog;
mod ban_dialog;
mod ban_editor;
mod ban_length;
mod ban_list;
mod channel_dialog;
mod chat;
pub mod colors;
mod comment_dialog;
pub mod connecting;
pub mod connection_status;
mod decoded_images;
mod details;
mod facts;
mod image_actions;
pub mod image_viewer;
pub mod keystroke_capture;
pub mod main_window;
mod message_box;
mod message_dialog;
mod number_field;
mod pick_image;
pub(crate) mod positional_audio;
pub(crate) mod recording;
mod records_table;
mod registered_users;
mod rich_text_editor;
mod roster;
mod roster_actions;
mod roster_menu;
mod server_information;
pub mod server_list;
pub mod settings;
mod single_window;
mod sound_path;
pub mod talking_ui;
mod target_key_dialog;
pub mod vu_meter;

pub use access_tokens::open_access_tokens;
pub use ban_list::open_ban_list;
pub use registered_users::open_registered_users;
pub use chat::ChatView;
pub use details::DetailsPanel;
pub(crate) use about::open_about;
pub(crate) use roster_actions::act_on_myself;
pub(crate) use roster::{AccessRulesArrived, BansArrived, ChannelNews, RegisteredNamesArrived, RegisteredUsersArrived, StatsArrived};
pub use roster::RosterView;
pub(crate) use roster::transport_chat_line;
pub use server_information::open_server_information;

/// Registers the main window's key bindings: the chat's (STEP 5.3/5.5) and the roster's (F06, STEP 9.5).
pub fn init(cx: &mut gpui::App) {
    chat::init(cx);
    message_box::init(cx);
    roster::init(cx);
    rich_text_editor::init(cx);
}

use std::rc::Rc;

use crate::audio::levels::HeardAs;

use gpui::{px, App, InteractiveElement, IntoElement, ParentElement, SharedString, StatefulInteractiveElement, Styled, Window};
use gpui_component::button::ButtonVariant;
use gpui_component::dialog::DialogButtonProps;
use gpui_component::{h_flex, ActiveTheme, Icon, WindowExt};

pub(crate) use facts::bandwidth_text;

use crate::state::{LocalUserPrefs, User, TooLong};

/// A thin vertical separator for a toolbar row, e.g. `ui::roster`'s mute/deafen icons vs. its STEP 8
/// disconnect button — `gpui-component`'s own `Divider` widget doesn't exist in the git revision this
/// project pins (checked directly against the vendored source), so a themed-border-colored 1px `div`
/// stands in for it, with its own horizontal padding so it doesn't sit flush against either icon group.
pub(crate) fn toolbar_divider(cx: &App) -> impl IntoElement {
    gpui::div().px_1().child(gpui::div().w(px(1.0)).h_5().bg(cx.theme().sidebar_border))
}

/// Which of the server's limits a text exceeds, for the user.
pub(crate) fn too_long_text(too_long: TooLong) -> SharedString {
    match too_long {
        TooLong::Text { length, limit } => format!("Too long for this server: {length} of {limit} characters, formatting included.").into(),
        TooLong::WithImages { length, limit } => {
            format!("Too large for this server: {} of {} KB, images included.", length.div_ceil(1024), limit / 1024).into()
        }
    }
}

/// Asks whether what was written may be lost.
pub(crate) fn confirm_discard(window: &mut Window, cx: &mut App, title: &'static str, discard: impl Fn(&mut Window, &mut App) + 'static) {
    let discard = Rc::new(discard);
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let discard = discard.clone();
        alert
            .title(title)
            .button_props(DialogButtonProps::default().ok_text("Discard").ok_variant(ButtonVariant::Danger).show_cancel(true))
            .on_ok(move |_, window, cx| {
                discard(window, cx);
                true
            })
    });
}

/// Deafened takes priority over muted in the icon shown, matching the original's own label priority
/// (`user_status_label`'s STEP 4/5.1 predecessor) — deafened implies you can't hear *or* be heard, so it's
/// the more encompassing state. Shared by `ui::roster` and `ui::talking_ui` (STEP 7) — both show the
/// same per-user mute/deafen icon next to a name.
pub(crate) fn user_status_icon_path(user: &User) -> Option<&'static str> {
    if user.deaf || user.self_deaf {
        Some("icons/rumble/volume-x.svg")
    } else if user.mute || user.self_mute {
        Some("icons/rumble/mic-off.svg")
    } else {
        None
    }
}

/// A volume, where 1 changes nothing, as a percentage.
pub(crate) fn percent_text(volume: f32) -> String {
    format!("{:.0}%", volume * 100.0)
}

/// The volume the local user gave another one, when it isn't the normal one. Shared by `ui::roster` and `ui::talking_ui`.
pub(crate) fn local_volume_tag(prefs: &LocalUserPrefs, cx: &App) -> Option<impl IntoElement + use<>> {
    prefs.changes_volume().then(|| volume_tag(prefs.local_volume, "Volume for me", cx))
}

/// A volume that isn't the normal one, beside a name.
pub(crate) fn volume_tag(volume: f32, tooltip: &'static str, cx: &App) -> impl IntoElement + use<> {
    let icon = if volume < 1.0 { "icons/rumble/volume-1.svg" } else { "icons/rumble/volume-2.svg" };
    h_flex()
        .id("volume-tag")
        .flex_none()
        .gap_0p5()
        .items_center()
        .text_xs()
        .text_color(cx.theme().muted_foreground)
        .child(Icon::empty().path(icon))
        .child(percent_text(volume))
        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx))
}

/// An icon for something the local user set on another user, which only they see: `ear-off` and not the mute
/// icons, so it doesn't read as a state everyone sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalPrefIcon {
    pub path: &'static str,
    /// The tooltip; in lower case, what a screen reader hears.
    pub label: &'static str,
}

/// The icon of somebody whom the local user hears without sharing a channel with them. `None` for ordinary speech.
pub(crate) fn voice_icon(talking: Option<HeardAs>, is_self: bool) -> Option<LocalPrefIcon> {
    let (path, label) = match (talking?, is_self) {
        (HeardAs::Whisper, true) => (WHISPER_ICON, "Whispering"),
        (HeardAs::Whisper, false) => (WHISPER_ICON, "Whispering to you"),
        (HeardAs::Shout, _) => (SHOUT_ICON, "Shouting"),
        (HeardAs::Speech | HeardAs::Listened, _) => return None,
    };
    Some(LocalPrefIcon { path, label })
}

/// The mark beside the name of whoever records.
pub(crate) fn recording_mark(id: gpui::ElementId, cx: &App) -> impl IntoElement + use<> {
    gpui::div()
        .id(id)
        .flex_none()
        .aria_label("Recording")
        .child(Icon::empty().path(RECORDING_ICON).text_color(colors::recording(cx)))
        .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Recording").build(window, cx))
}

pub(crate) const RECORDING_ICON: &str = "icons/rumble/circle-dot.svg";
const WHISPER_ICON: &str = "icons/rumble/speech.svg";
const SHOUT_ICON: &str = "icons/rumble/megaphone.svg";

/// The icons for `prefs`, in the order they are shown. Shared by `ui::roster` and `ui::talking_ui`.
pub(crate) fn local_pref_icons(prefs: &LocalUserPrefs) -> impl Iterator<Item = LocalPrefIcon> {
    [
        prefs.is_friend().then_some(LocalPrefIcon { path: "icons/rumble/star.svg", label: "Friend" }),
        prefs.local_mute.then_some(LocalPrefIcon { path: "icons/rumble/ear-off.svg", label: "Muted for me" }),
        prefs.local_ignore.then_some(LocalPrefIcon { path: "icons/rumble/message-square-off.svg", label: "Messages ignored" }),
    ]
    .into_iter()
    .flatten()
}
