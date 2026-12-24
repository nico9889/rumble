//! Shared "Save image"/"Copy image" logic for chat images (STEP 5.8) — one place used by both
//! `ui::chat`'s inline thumbnail and `ui::image_viewer`'s fullscreen view, via
//! [`context_menu_items`], so right-clicking an image behaves identically in either spot.

use std::path::{Path, PathBuf};

use gpui::{AnyWindowHandle, App};
use gpui_component::menu::{PopupMenu, PopupMenuItem};
use gpui_component::{Icon, IconName};

use crate::chat::Image as ChatImage;
use crate::ui::pick_image::report;

/// Appends "Save image" and "Copy image" to a context menu being built for `image`. A problem is shown in
/// `report_in`, as for [`save_image`].
pub(crate) fn context_menu_items(menu: PopupMenu, image: &ChatImage, report_in: AnyWindowHandle) -> PopupMenu {
    let image_for_save = image.clone();
    let image_for_copy = image.clone();
    menu.item(
        PopupMenuItem::new("Save image")
            .icon(Icon::empty().path("icons/rumble/download.svg"))
            .on_click(move |_, _window, cx| save_image(image_for_save.clone(), report_in, cx)),
    )
    .item(PopupMenuItem::new("Copy image").icon(IconName::Copy).on_click(move |_, _window, cx| {
        copy_image_to_clipboard(&image_for_copy, cx);
    }))
}

/// Writes `image`'s already-decoded/size-checked bytes (see `chat::sanitize`'s module doc — never
/// re-encoded, saved exactly as received) to a user-chosen path, defaulting to `image.<ext>` in the
/// Pictures directory (`data:` images arrive with no filename of their own). A problem is shown in a dialog of
/// `report_in`, which must be a window that has dialogs: the image viewer has none.
pub(crate) fn save_image(image: ChatImage, report_in: AnyWindowHandle, cx: &mut App) {
    let pictures = directories::UserDirs::new().and_then(|dirs| dirs.picture_dir().map(Path::to_path_buf));
    save_file(image.bytes().to_vec(), format!("image.{}", image.mime.extension()), pictures, "Unable to save the image", report_in, cx);
}

/// Lets the user choose where to write `contents`, starting in `folder` or in their home folder. A problem is shown under
/// `problem_title` in a dialog of `report_in`, which must be a window that has dialogs.
pub(crate) fn save_file(
    contents: Vec<u8>,
    suggested_name: String,
    folder: Option<PathBuf>,
    problem_title: &'static str,
    report_in: AnyWindowHandle,
    cx: &mut App,
) {
    let start_dir = folder.or_else(|| directories::UserDirs::new().map(|dirs| dirs.home_dir().to_path_buf())).unwrap_or_default();
    let rx = cx.prompt_for_new_path(&start_dir, Some(&suggested_name));
    cx.spawn(async move |cx| {
        let problem = match rx.await {
            Ok(Ok(Some(path))) => {
                let written = cx.background_executor().spawn(async move { std::fs::write(&path, contents) }).await;
                written.err().map(|e| format!("Unable to write the file: {e}."))
            }
            Ok(Err(e)) => Some(format!("Unable to open the file chooser: {e}.")),
            // Cancelled.
            Ok(Ok(None)) | Err(_) => None,
        };
        let Some(problem) = problem else { return };
        tracing::warn!("{problem_title}: {problem}");
        // The window may be gone by now.
        let _ = report_in.update(cx, |_, window, cx| {
            // The image viewer may be in front of it.
            window.activate_window();
            report(window, cx, problem_title, problem);
        });
    })
    .detach();
}

/// The clipboard that holds a copied image, kept for as long as rumble runs: on Linux the program that copied hands out the
/// content, and dropping this at once would leave the clipboard empty wherever no clipboard manager takes it over.
struct ImageClipboard(arboard::Clipboard);

impl gpui::Global for ImageClipboard {}

/// Copies `image` to the system clipboard as a real image (not just cached inside `rumble`) via
/// `arboard` — `gpui`'s own clipboard never offers an image mime type on Linux, see STEP 5.8/5.9 in
/// `PLAN.md`. Decodes the already-validated bytes to RGBA8 since `arboard::ImageData` takes raw
/// pixels, not an encoded blob.
pub(crate) fn copy_image_to_clipboard(image: &ChatImage, cx: &mut App) {
    let decoded = match image::load_from_memory(image.bytes()) {
        Ok(decoded) => decoded.to_rgba8(),
        Err(e) => {
            tracing::warn!("failed to decode image for clipboard copy: {e}");
            return;
        }
    };
    let (width, height) = (decoded.width() as usize, decoded.height() as usize);
    let clipboard_image = arboard::ImageData { width, height, bytes: decoded.into_raw().into() };

    if !cx.has_global::<ImageClipboard>() {
        match arboard::Clipboard::new() {
            Ok(clipboard) => cx.set_global(ImageClipboard(clipboard)),
            Err(e) => {
                tracing::warn!("failed to open the clipboard: {e}");
                return;
            }
        }
    }
    if let Err(e) = cx.global_mut::<ImageClipboard>().0.set_image(clipboard_image) {
        tracing::warn!("failed to copy image to clipboard: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{div, prelude::*, Context, Render, TestAppContext, Window};
    use gpui_component::{Root, WindowExt};

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui::test]
    async fn an_image_that_cannot_be_saved_is_reported(cx: &mut TestAppContext) {
        cx.update(gpui_component::init);
        // The file is written in the background, on a real disk.
        cx.executor().allow_parking();
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| Empty);
            Root::new(view, window, cx)
        });
        let folder = std::env::temp_dir().join(format!("rumble-save-image-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let image = crate::chat::model::test_support::image(4, 4);
        let mut save_to = |path: std::path::PathBuf| {
            cx.update(|window, cx| save_image(image.clone(), window.window_handle(), cx));
            cx.simulate_new_path_selection(move |_| Some(path));
            cx.run_until_parked();
            cx.update(|window, cx| window.has_active_dialog(cx))
        };
        assert!(!save_to(folder.join("image.png")));
        assert_eq!(std::fs::read(folder.join("image.png")).unwrap(), image.bytes());
        assert!(save_to(folder.join("missing").join("image.png")), "the folder does not exist");
        std::fs::remove_dir_all(&folder).unwrap();
    }
}
