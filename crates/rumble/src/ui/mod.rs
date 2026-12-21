//! `gpui`/`gpui-component` widgets. Isolated behind this module so the
//! widget library can be swapped without touching application logic.

pub mod app_menu;
pub mod assets;
pub mod audio_wizard;
pub mod cert_trust;
mod chat;
pub mod colors;
pub mod connection_status;
mod image_actions;
pub mod image_viewer;
pub mod keystroke_capture;
mod roster;
mod roster_actions;
mod roster_menu;
pub mod server_list;
pub mod settings;
mod single_window;
pub mod talking_ui;
pub mod vu_meter;

pub use chat::ChatView;
pub use roster::RosterView;
pub(crate) use roster::transport_chat_line;

use std::sync::Arc;

/// Registers the main window's key bindings: the chat's (STEP 5.3/5.5) and the roster's (F06, STEP 9.5).
pub fn init(cx: &mut gpui::App) {
    chat::init(cx);
    roster::init(cx);
}

use gpui::{px, App, IntoElement, ParentElement, Styled};
use gpui_component::ActiveTheme;

use crate::chat::ImageMime;
use crate::state::{LocalUserPrefs, User};

/// A thin vertical separator for a toolbar row, e.g. `ui::roster`'s mute/deafen icons vs. its STEP 8
/// disconnect button — `gpui-component`'s own `Divider` widget doesn't exist in the git revision this
/// project pins (checked directly against the vendored source), so a themed-border-colored 1px `div`
/// stands in for it, with its own horizontal padding so it doesn't sit flush against either icon group.
pub(crate) fn toolbar_divider(cx: &App) -> impl IntoElement {
    gpui::div().px_1().child(gpui::div().w(px(1.0)).h_5().bg(cx.theme().sidebar_border))
}

/// Maps `chat::model::ImageMime` (`sanitize`'s decoded chat images, avatar bytes sniffed the same way
/// in `ui::roster`) to `gpui`'s own format enum — the one place this conversion lives, instead of every
/// `img`-rendering call site (`ui::chat`, `ui::image_viewer`, `ui::roster`) repeating the same match.
pub(crate) fn gpui_image_format(mime: ImageMime) -> gpui::ImageFormat {
    match mime {
        ImageMime::Png => gpui::ImageFormat::Png,
        ImageMime::Jpeg => gpui::ImageFormat::Jpeg,
        ImageMime::Gif => gpui::ImageFormat::Gif,
        ImageMime::Webp => gpui::ImageFormat::Webp,
        ImageMime::Bmp => gpui::ImageFormat::Bmp,
    }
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

/// An icon for something the local user set on another user, which only they see: `ear-off` and not the mute
/// icons, so it doesn't read as a state everyone sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LocalPrefIcon {
    pub path: &'static str,
    /// The tooltip; in lower case, what a screen reader hears.
    pub label: &'static str,
}

/// The icons for `prefs`, in the order they are shown. Shared by `ui::roster` and `ui::talking_ui`.
pub(crate) fn local_pref_icons(prefs: &LocalUserPrefs) -> impl Iterator<Item = LocalPrefIcon> {
    [
        prefs.local_mute.then_some(LocalPrefIcon { path: "icons/rumble/ear-off.svg", label: "Muted for me" }),
        prefs.local_ignore.then_some(LocalPrefIcon { path: "icons/rumble/message-square-off.svg", label: "Messages ignored" }),
    ]
    .into_iter()
    .flatten()
}

/// Decodes an avatar's raw bytes (STEP 5.2, `UserState.texture`) into a `gpui::Image`, sniffing the
/// actual format from the bytes rather than trusting any claimed type — same approach as
/// `chat::sanitize`'s inline chat images, and for the same reason (untrusted network input). An
/// unrecognized/undecodable format falls back to `None` (the caller shows the generic person icon
/// instead), matching the sanitizer's silent-drop-on-failure behavior rather than showing a broken
/// image. Shared by `ui::roster` and `ui::talking_ui` (STEP 7).
pub(crate) fn decode_avatar(bytes: &[u8]) -> Option<Arc<gpui::Image>> {
    let mime = ImageMime::from_image_format(image::guess_format(bytes).ok()?)?;
    Some(Arc::new(gpui::Image::from_bytes(gpui_image_format(mime), bytes.to_vec())))
}
