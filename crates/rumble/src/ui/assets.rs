//! Combines `rumble`'s own small set of icons (STEP 5.1 — mic/volume, missing from
//! `gpui_component::IconName`, see that module's doc) with `gpui-component`'s embedded icon set, so
//! `main.rs` only needs to register one [`gpui::AssetSource`] with `Application::with_assets`.
//!
//! STEP 5.5 adds `users.svg`: `gpui-component`'s own `IconName` has `Folder`/`FolderOpen` but nothing
//! conveying "group of people" — used for channel rows in `ui::roster` instead of a folder, which read
//! as a filesystem directory rather than a chat channel.
//!
//! STEP 5.8 adds `download.svg`: `gpui-component`'s `IconName` has no save/download icon (`Inbox`/
//! `FolderClosed`/`File` don't read as "save this"), used for the image viewer's save button.
//!
//! STEP 7.2 adds `keyboard.svg` for the Shortcuts settings page.
//!
//! STEP 8 adds `log-out.svg` (`ui::roster`'s toolbar disconnect button) — no `IconName` variant covers
//! it (checked against the full enum, same as every prior addition here).
//!
//! WP-R02 part 2 adds `cable.svg` (Lucide, as the others): the voice transport icon on the own roster row
//! while voice goes through the TCP tunnel. Its `radio.svg` (voice over UDP) was removed in STEP 9.8, when
//! the owner decided to show no icon over UDP.
//!
//! The owner's "no text separators" rule (2026-12-12) adds `mail.svg`, `calendar.svg` and `fingerprint.svg`
//! (Lucide `fingerprint-pattern`, as vendored by `gpui-kit-assets`): each detail of a saved identity (UX-36)
//! is its own item with an icon instead of a " · "-joined line.
//!
//! STEP 9.23 adds `type.svg`, `code.svg`, `list.svg` and `text-quote.svg` for the message box.
//!
//! STEP 9.22 adds `headphones.svg`, for a user who listens to a channel (owner, 2026-12-22). STEP 9.27 adds `speech.svg` for a
//! whisper and `megaphone.svg` for a shout.
//!
//! STEP 9.17 adds `ear-off.svg` and `message-square-off.svg` (Lucide, as vendored by `gpui-kit-assets`): the
//! user is muted for me, or their messages are ignored.
//!
//! STEP 9.19 adds `lock.svg` (a channel one may not enter) and `message-square-text.svg` (a comment or a
//! description to read), from the same source.
//!
//! STEP 9.20 adds `star.svg` (a friend) and the toolbar of the rich text editor (`bold.svg`, `italic.svg`, `underline.svg`,
//! `strikethrough.svg`, `baseline.svg` for the colour, `link.svg`, `image.svg`, `remove-formatting.svg`), from the same source.
//!
//! STEP 9.21 adds `timer.svg` (latency) and `wifi-off.svg` (no answer) for the server list, from the same source.
//!
//! STEP 9.26 adds `user.svg` and `key.svg` (who an access rule is for), `slash.svg` (a permission that is not set),
//! `arrow-up.svg` and `arrow-down.svg` (the order of the rules), from the same source.
//!
//! STEP 9.28 adds `bell.svg` (the "Notifications" settings page), from the same source.
//!
//! STEP 15 adds `gamepad-2.svg` (positional audio), from the same source.
//!
//! STEP 13 adds `circle-dot.svg` (somebody records) and `circle-stop.svg` (ends a recording), from the same source.

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

/// Pairs the path of each icon with its file.
macro_rules! rumble_icons {
    ($($name:literal),* $(,)?) => {
        &[$((concat!("icons/rumble/", $name, ".svg"), include_bytes!(concat!("../../assets/icons/rumble/", $name, ".svg")))),*]
    };
}

/// The icons of `rumble` itself.
const RUMBLE_ICONS: &[(&str, &[u8])] = rumble_icons![
    "circle-dot",
    "circle-stop",
    "mic",
    "mic-off",
    "volume-2",
    "speech",
    "megaphone",
    "headphones",
    "gamepad-2",
    "volume-1",
    "volume-x",
    "users",
    "user",
    "key",
    "slash",
    "arrow-up",
    "arrow-down",
    "download",
    "keyboard",
    "log-out",
    "bell",
    "cable",
    "mail",
    "calendar",
    "fingerprint",
    "lock",
    "message-square-text",
    "baseline",
    "code",
    "list",
    "text-quote",
    "type",
    "bold",
    "image",
    "italic",
    "link",
    "remove-formatting",
    "strikethrough",
    "underline",
    "star",
    "ear-off",
    "message-square-off",
    "wifi-off",
    "timer",
];

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        match RUMBLE_ICONS.iter().find(|(icon, _)| *icon == path) {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui_kit_assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit_assets::Assets.list(path)?;
        items.extend(RUMBLE_ICONS.iter().filter(|(icon, _)| icon.starts_with(path)).map(|(icon, _)| SharedString::from(*icon)));
        Ok(items)
    }
}

/// STEP 9 fix: the 22 built-in themes vendored in `assets/themes/` (STEP 5.9) used to be loaded via
/// `gpui_component::ThemeRegistry::watch_dir`, which reads them from a **runtime filesystem path**
/// resolved from `env!("CARGO_MANIFEST_DIR")` — a compile-time constant baked into the binary at build
/// time. Built inside the devcontainer (workspace mounted at `/workspace`) and run on the real host
/// (a different path entirely), that path simply doesn't exist there, so `ThemeRegistry` silently fell
/// back to just its 2 built-in defaults — never caught before because nothing rendered the theme list
/// anywhere until STEP 9's Appearance page. Every other bundled asset in this file already uses
/// `include_bytes!`/`include_str!` (a relative path from *this source file*, embedded at compile time,
/// correct regardless of where the binary is later run) — themes now follow the same convention via
/// `ThemeRegistry::load_themes_from_str` (see `main.rs`), no runtime directory involved at all.
pub(crate) const BUILTIN_THEME_JSONS: &[&str] = &[
    include_str!("../../assets/themes/adventure.json"),
    include_str!("../../assets/themes/alduin.json"),
    include_str!("../../assets/themes/asciinema.json"),
    include_str!("../../assets/themes/aurora.json"),
    include_str!("../../assets/themes/ayu.json"),
    include_str!("../../assets/themes/catppuccin.json"),
    include_str!("../../assets/themes/everforest.json"),
    include_str!("../../assets/themes/fahrenheit.json"),
    include_str!("../../assets/themes/flexoki.json"),
    include_str!("../../assets/themes/gruvbox.json"),
    include_str!("../../assets/themes/harper.json"),
    include_str!("../../assets/themes/hybrid.json"),
    include_str!("../../assets/themes/jellybeans.json"),
    include_str!("../../assets/themes/kibble.json"),
    include_str!("../../assets/themes/macos-classic.json"),
    include_str!("../../assets/themes/matrix.json"),
    include_str!("../../assets/themes/mellifluous.json"),
    include_str!("../../assets/themes/molokai.json"),
    include_str!("../../assets/themes/solarized.json"),
    include_str!("../../assets/themes/spaceduck.json"),
    include_str!("../../assets/themes/tokyonight.json"),
    include_str!("../../assets/themes/twilight.json"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_icon_file_can_be_loaded_and_is_listed() {
        let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/icons/rumble");
        let mut files: Vec<_> = std::fs::read_dir(folder).unwrap().map(|file| format!("icons/rumble/{}", file.unwrap().file_name().display())).collect();
        files.sort();
        let mut listed: Vec<_> = Assets.list("icons/rumble/").unwrap().into_iter().map(String::from).collect();
        listed.sort();
        assert_eq!(listed, files);
        for file in files {
            assert!(Assets.load(&file).unwrap().is_some_and(|bytes| bytes.starts_with(b"<svg")), "{file}");
        }
    }
}
