//! Shared "Save image"/"Copy image" logic for chat images (STEP 5.8) — one place used by both
//! `ui::chat`'s inline thumbnail and `ui::image_viewer`'s fullscreen view, via
//! [`context_menu_items`], so right-clicking an image behaves identically in either spot.

use gpui::App;
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::{Icon, IconName};

use crate::chat::Image as ChatImage;

/// Appends "Save image" and "Copy image" to a context menu being built for `image`.
pub(crate) fn context_menu_items(menu: PopupMenu, image: &ChatImage) -> PopupMenu {
    let image_for_save = image.clone();
    let image_for_copy = image.clone();
    menu.item(
        PopupMenuItem::new("Save image")
            .icon(Icon::empty().path("icons/rumble/download.svg"))
            .on_click(move |_, _window, cx| save_image(image_for_save.clone(), cx)),
    )
    .item(PopupMenuItem::new("Copy image").icon(IconName::Copy).on_click(move |_, _window, cx| {
        copy_image_to_clipboard(&image_for_copy, cx);
    }))
}

/// Writes `image`'s already-decoded/size-checked bytes (see `chat::sanitize`'s module doc — never
/// re-encoded, saved exactly as received) to a user-chosen path, defaulting to `image.<ext>` in the
/// Pictures directory (`data:` images arrive with no filename of their own).
pub(crate) fn save_image(image: ChatImage, cx: &mut App) {
    let start_dir = directories::UserDirs::new()
        .and_then(|dirs| dirs.picture_dir().map(|p| p.to_path_buf()))
        .or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf()))
        .unwrap_or_default();
    let suggested_name = format!("image.{}", image.mime.extension());

    let rx = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
    cx.spawn(async move |_cx| {
        let Ok(Ok(Some(path))) = rx.await else { return };
        if let Err(e) = std::fs::write(&path, image.bytes.as_ref()) {
            tracing::warn!(path = ?path, "failed to save image: {e}");
        }
    })
    .detach();
}

/// Copies `image` to the system clipboard as a real image (not just cached inside `rumble`) via
/// `arboard` — `gpui`'s own clipboard never offers an image mime type on Linux, see STEP 5.8/5.9 in
/// `PLAN.md`. Decodes the already-validated bytes to RGBA8 since `arboard::ImageData` takes raw
/// pixels, not an encoded blob.
pub(crate) fn copy_image_to_clipboard(image: &ChatImage, _cx: &mut App) {
    let decoded = match image::load_from_memory(&image.bytes) {
        Ok(decoded) => decoded.to_rgba8(),
        Err(e) => {
            tracing::warn!("failed to decode image for clipboard copy: {e}");
            return;
        }
    };
    let (width, height) = (decoded.width() as usize, decoded.height() as usize);
    let clipboard_image = arboard::ImageData { width, height, bytes: decoded.into_raw().into() };

    match arboard::Clipboard::new().and_then(|mut clipboard| clipboard.set_image(clipboard_image)) {
        Ok(()) => {}
        Err(e) => tracing::warn!("failed to copy image to clipboard: {e}"),
    }
}
