//! An image the user picks from a file or pastes, made to fit what the server accepts.

use std::path::{Path, PathBuf};

use gpui::{App, AsyncWindowContext, ClipboardEntry, ClipboardItem, PathPromptOptions, Window};
use gpui_component::WindowExt;

use crate::chat::fit_image::{fit_image, FitImageError, ImageLimit, MAX_FILE_BYTES};
use crate::state::ServerLimits;

/// The longest side of an image that is sent, as in the official client's avatars.
const MAX_SIDE: u32 = 1024;
/// The size of an image on a server that states no limit: the limit servers have by default.
const DEFAULT_BYTES: usize = 128 * 1024;

/// The room for images on a server with `limits`.
pub(crate) fn room_for_image(limits: ServerLimits) -> usize {
    limits.image.unwrap_or(DEFAULT_BYTES)
}

/// Where an image comes from.
pub(crate) enum ImageSource {
    File(PathBuf),
    Bytes(Vec<u8>),
}

impl ImageSource {
    /// The image in the clipboard, if that is what it holds.
    pub(crate) fn from_clipboard(item: &ClipboardItem) -> Option<Self> {
        // A program that copies text with a picture of it means the text.
        if item.text().is_some_and(|text| !text.is_empty()) {
            return None;
        }
        item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(image) => Some(Self::Bytes(image.bytes.clone())),
            ClipboardEntry::ExternalPaths(paths) => paths.paths().first().cloned().map(Self::File),
            ClipboardEntry::String(_) => None,
        })
    }
}

/// Lets the user pick a file, then goes on as [`prepare_image`].
pub(crate) fn pick_image(
    window: &mut Window,
    cx: &mut App,
    problem_title: &'static str,
    max_bytes: impl FnOnce(&mut App) -> usize + 'static,
    done: impl FnOnce(Vec<u8>, &mut Window, &mut App) + 'static,
) {
    pick_file(window, cx, problem_title, move |path, window, cx| {
        let max_bytes = max_bytes(cx);
        prepare_image(window, cx, ImageSource::File(path), problem_title, max_bytes, done);
    });
}

/// Lets the user pick a file. A problem is shown in a dialog with `problem_title`.
pub(crate) fn pick_file(
    window: &mut Window,
    cx: &mut App,
    problem_title: &'static str,
    done: impl FnOnce(PathBuf, &mut Window, &mut App) + 'static,
) {
    let picked = cx.prompt_for_paths(PathPromptOptions { files: true, directories: false, multiple: false, prompt: None });
    window
        .spawn(cx, async move |cx: &mut AsyncWindowContext| {
            // The window may be gone by the time something is picked: then there is nothing left to do.
            let _ = match picked.await {
                Ok(Ok(Some(paths))) => cx.update(|window, cx| {
                    if let Some(path) = paths.into_iter().next() {
                        done(path, window, cx);
                    }
                }),
                Ok(Err(e)) => cx.update(|window, cx| report(window, cx, problem_title, format!("Unable to open the file chooser: {e}."))),
                // Cancelled.
                Ok(Ok(None)) | Err(_) => Ok(()),
            };
        })
        .detach();
}

/// Makes the image a PNG or JPEG of at most `max_bytes`, off the interface thread, and hands it to `done`. A problem is
/// shown in a dialog with `problem_title`.
pub(crate) fn prepare_image(
    window: &mut Window,
    cx: &mut App,
    source: ImageSource,
    problem_title: &'static str,
    max_bytes: usize,
    done: impl FnOnce(Vec<u8>, &mut Window, &mut App) + 'static,
) {
    let limit = image_limit(max_bytes);
    work_on_image(window, cx, problem_title, move || read_and_fit(source, limit), done);
}

/// What an image that is sent must respect on a server that takes `max_bytes`.
pub(crate) fn image_limit(max_bytes: usize) -> ImageLimit {
    ImageLimit { side: MAX_SIDE, bytes: max_bytes }
}

/// Runs `work` off the interface thread and hands the result to `done`. A problem, a sentence for the user, is shown in a
/// dialog with `problem_title`.
pub(crate) fn work_on_image<T: Send + 'static>(
    window: &mut Window,
    cx: &mut App,
    problem_title: &'static str,
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
    done: impl FnOnce(T, &mut Window, &mut App) + 'static,
) {
    let prepared = cx.background_executor().spawn(async move { work() });
    window
        .spawn(cx, async move |cx: &mut AsyncWindowContext| {
            let prepared = prepared.await;
            // The window may be gone by now.
            let _ = cx.update(|window, cx| match prepared {
                Ok(image) => done(image, window, cx),
                Err(problem) => report(window, cx, problem_title, problem),
            });
        })
        .detach();
}

/// Shows a problem in a dialog.
pub(crate) fn report(window: &mut Window, cx: &mut App, title: &'static str, problem: String) {
    window.open_alert_dialog(cx, move |alert, _window, _cx| alert.title(title).description(problem.clone()));
}

/// The error is a sentence for the user.
fn read_and_fit(source: ImageSource, limit: ImageLimit) -> Result<Vec<u8>, String> {
    let bytes = match source {
        ImageSource::File(path) => read_file(&path)?,
        ImageSource::Bytes(bytes) => bytes,
    };
    fit_image(&bytes, None, limit).map_err(problem_text)
}

/// A sentence for the user.
pub(crate) fn problem_text(e: FitImageError) -> String {
    match e {
        FitImageError::Unreadable(_) => "It is not an image rumble can read, or it is damaged.".to_string(),
        FitImageError::LimitTooSmall { .. } => "The server's limit leaves no room for it.".to_string(),
        FitImageError::Unwritable(_) => format!("{e}."),
    }
}

/// A Flatpak sees only the files chosen in the system's dialog, not one that was dropped on the window: for it that file
/// does not exist.
fn unreadable_text(error: &std::io::Error, in_flatpak: bool) -> String {
    use std::io::ErrorKind::{NotFound, PermissionDenied};
    if in_flatpak && matches!(error.kind(), NotFound | PermissionDenied) {
        return "The Flatpak of rumble can't read a file dropped on it. Add it with the Image button instead.".to_string();
    }
    format!("Unable to read the file: {error}.")
}

pub(crate) fn read_file(path: &Path) -> Result<Vec<u8>, String> {
    let in_flatpak = std::env::var_os("FLATPAK_ID").is_some();
    let unreadable = |e: std::io::Error| unreadable_text(&e, in_flatpak);
    if std::fs::metadata(path).map_err(unreadable)?.len() > MAX_FILE_BYTES {
        return Err(format!("The file is larger than {} MB.", MAX_FILE_BYTES / (1024 * 1024)));
    }
    std::fs::read(path).map_err(unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_clipboard_gives_an_image_only_when_it_holds_no_text() {
        let image = gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1, 2]);
        let item = ClipboardItem::new_image(&image);
        assert!(matches!(ImageSource::from_clipboard(&item), Some(ImageSource::Bytes(bytes)) if bytes == [1, 2]));
        assert!(ImageSource::from_clipboard(&ClipboardItem::new_string("text".into())).is_none());
    }

    #[test]
    fn a_flatpak_says_how_to_add_a_file_it_cannot_see() {
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(unreadable_text(&missing, true).contains("Image button"));
        assert!(unreadable_text(&missing, false).starts_with("Unable to read the file: "));
        let broken = std::io::Error::other("broken");
        assert_eq!(unreadable_text(&broken, true), "Unable to read the file: broken.");
    }

    #[test]
    fn a_problem_is_a_sentence_for_the_user() {
        let limit = ImageLimit { side: 10, bytes: 10_000 };
        let missing = read_and_fit(ImageSource::File("/nowhere/at-all.png".into()), limit).unwrap_err();
        assert!(missing.starts_with("Unable to read the file: ") && missing.ends_with('.'), "{missing}");
        assert!(read_and_fit(ImageSource::Bytes(vec![0; 9]), limit).unwrap_err().ends_with("damaged."));
        let png = crate::state::avatar_test_support::png(4, 4);
        assert!(read_and_fit(ImageSource::Bytes(png.clone()), ImageLimit { bytes: 1, ..limit }).unwrap_err().contains("no room"));
        assert!(read_and_fit(ImageSource::Bytes(png), limit).is_ok());
    }
}
