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
//! STEP 7.2 adds `keyboard.svg` for the Shortcuts settings page — vendored to disk in that STEP but
//! never wired in here (a missing match arm, not a missing file: `include_bytes!` only catches an
//! absent *file*, nothing catches a `path` string this loader's `match` simply doesn't recognize),
//! so the icon silently 404'd at runtime (`gpui::elements::svg`'s "could not find asset" log) despite
//! `cargo build`/`test` passing clean. Fixed here — every entry in this file needs three matching
//! touches (the `include_bytes!` const, the `load` match arm, the `list` array) or it silently
//! doesn't resolve; nothing enforces that invariant automatically.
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

use std::borrow::Cow;

use gpui::{AssetSource, Result, SharedString};

const MIC: &[u8] = include_bytes!("../../assets/icons/rumble/mic.svg");
const MIC_OFF: &[u8] = include_bytes!("../../assets/icons/rumble/mic-off.svg");
const VOLUME_2: &[u8] = include_bytes!("../../assets/icons/rumble/volume-2.svg");
const SPEECH: &[u8] = include_bytes!("../../assets/icons/rumble/speech.svg");
const MEGAPHONE: &[u8] = include_bytes!("../../assets/icons/rumble/megaphone.svg");
const HEADPHONES: &[u8] = include_bytes!("../../assets/icons/rumble/headphones.svg");
const VOLUME_1: &[u8] = include_bytes!("../../assets/icons/rumble/volume-1.svg");
const VOLUME_X: &[u8] = include_bytes!("../../assets/icons/rumble/volume-x.svg");
const USERS: &[u8] = include_bytes!("../../assets/icons/rumble/users.svg");
const USER: &[u8] = include_bytes!("../../assets/icons/rumble/user.svg");
const KEY: &[u8] = include_bytes!("../../assets/icons/rumble/key.svg");
const SLASH: &[u8] = include_bytes!("../../assets/icons/rumble/slash.svg");
const ARROW_UP: &[u8] = include_bytes!("../../assets/icons/rumble/arrow-up.svg");
const ARROW_DOWN: &[u8] = include_bytes!("../../assets/icons/rumble/arrow-down.svg");
const DOWNLOAD: &[u8] = include_bytes!("../../assets/icons/rumble/download.svg");
const KEYBOARD: &[u8] = include_bytes!("../../assets/icons/rumble/keyboard.svg");
const LOG_OUT: &[u8] = include_bytes!("../../assets/icons/rumble/log-out.svg");
const BELL: &[u8] = include_bytes!("../../assets/icons/rumble/bell.svg");
const CABLE: &[u8] = include_bytes!("../../assets/icons/rumble/cable.svg");
const MAIL: &[u8] = include_bytes!("../../assets/icons/rumble/mail.svg");
const CALENDAR: &[u8] = include_bytes!("../../assets/icons/rumble/calendar.svg");
const FINGERPRINT: &[u8] = include_bytes!("../../assets/icons/rumble/fingerprint.svg");
const LOCK: &[u8] = include_bytes!("../../assets/icons/rumble/lock.svg");
const MESSAGE_SQUARE_TEXT: &[u8] = include_bytes!("../../assets/icons/rumble/message-square-text.svg");
const BASELINE: &[u8] = include_bytes!("../../assets/icons/rumble/baseline.svg");
const CODE: &[u8] = include_bytes!("../../assets/icons/rumble/code.svg");
const LIST: &[u8] = include_bytes!("../../assets/icons/rumble/list.svg");
const TEXT_QUOTE: &[u8] = include_bytes!("../../assets/icons/rumble/text-quote.svg");
const TYPE: &[u8] = include_bytes!("../../assets/icons/rumble/type.svg");
const BOLD: &[u8] = include_bytes!("../../assets/icons/rumble/bold.svg");
const IMAGE: &[u8] = include_bytes!("../../assets/icons/rumble/image.svg");
const ITALIC: &[u8] = include_bytes!("../../assets/icons/rumble/italic.svg");
const LINK: &[u8] = include_bytes!("../../assets/icons/rumble/link.svg");
const REMOVE_FORMATTING: &[u8] = include_bytes!("../../assets/icons/rumble/remove-formatting.svg");
const STRIKETHROUGH: &[u8] = include_bytes!("../../assets/icons/rumble/strikethrough.svg");
const UNDERLINE: &[u8] = include_bytes!("../../assets/icons/rumble/underline.svg");
const STAR: &[u8] = include_bytes!("../../assets/icons/rumble/star.svg");
const EAR_OFF: &[u8] = include_bytes!("../../assets/icons/rumble/ear-off.svg");
const MESSAGE_SQUARE_OFF: &[u8] = include_bytes!("../../assets/icons/rumble/message-square-off.svg");
const WIFI_OFF: &[u8] = include_bytes!("../../assets/icons/rumble/wifi-off.svg");
const TIMER: &[u8] = include_bytes!("../../assets/icons/rumble/timer.svg");

pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        let rumble_icon = match path {
            "icons/rumble/mic.svg" => Some(MIC),
            "icons/rumble/mic-off.svg" => Some(MIC_OFF),
            "icons/rumble/volume-2.svg" => Some(VOLUME_2),
            "icons/rumble/headphones.svg" => Some(HEADPHONES),
            "icons/rumble/speech.svg" => Some(SPEECH),
            "icons/rumble/megaphone.svg" => Some(MEGAPHONE),
            "icons/rumble/volume-1.svg" => Some(VOLUME_1),
            "icons/rumble/volume-x.svg" => Some(VOLUME_X),
            "icons/rumble/users.svg" => Some(USERS),
            "icons/rumble/user.svg" => Some(USER),
            "icons/rumble/key.svg" => Some(KEY),
            "icons/rumble/slash.svg" => Some(SLASH),
            "icons/rumble/arrow-up.svg" => Some(ARROW_UP),
            "icons/rumble/arrow-down.svg" => Some(ARROW_DOWN),
            "icons/rumble/download.svg" => Some(DOWNLOAD),
            "icons/rumble/keyboard.svg" => Some(KEYBOARD),
            "icons/rumble/log-out.svg" => Some(LOG_OUT),
            "icons/rumble/bell.svg" => Some(BELL),
            "icons/rumble/cable.svg" => Some(CABLE),
            "icons/rumble/mail.svg" => Some(MAIL),
            "icons/rumble/calendar.svg" => Some(CALENDAR),
            "icons/rumble/fingerprint.svg" => Some(FINGERPRINT),
            "icons/rumble/lock.svg" => Some(LOCK),
            "icons/rumble/message-square-text.svg" => Some(MESSAGE_SQUARE_TEXT),
            "icons/rumble/baseline.svg" => Some(BASELINE),
            "icons/rumble/code.svg" => Some(CODE),
            "icons/rumble/list.svg" => Some(LIST),
            "icons/rumble/text-quote.svg" => Some(TEXT_QUOTE),
            "icons/rumble/type.svg" => Some(TYPE),
            "icons/rumble/bold.svg" => Some(BOLD),
            "icons/rumble/image.svg" => Some(IMAGE),
            "icons/rumble/italic.svg" => Some(ITALIC),
            "icons/rumble/link.svg" => Some(LINK),
            "icons/rumble/remove-formatting.svg" => Some(REMOVE_FORMATTING),
            "icons/rumble/strikethrough.svg" => Some(STRIKETHROUGH),
            "icons/rumble/underline.svg" => Some(UNDERLINE),
            "icons/rumble/star.svg" => Some(STAR),
            "icons/rumble/ear-off.svg" => Some(EAR_OFF),
            "icons/rumble/message-square-off.svg" => Some(MESSAGE_SQUARE_OFF),
            "icons/rumble/wifi-off.svg" => Some(WIFI_OFF),
            "icons/rumble/timer.svg" => Some(TIMER),
            _ => None,
        };
        if let Some(bytes) = rumble_icon {
            return Ok(Some(Cow::Borrowed(bytes)));
        }
        gpui_kit_assets::Assets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = gpui_kit_assets::Assets.list(path)?;
        const RUMBLE_ICONS: &[&str] = &[
            "icons/rumble/mic.svg",
            "icons/rumble/mic-off.svg",
            "icons/rumble/volume-2.svg",
            "icons/rumble/headphones.svg",
            "icons/rumble/speech.svg",
            "icons/rumble/megaphone.svg",
            "icons/rumble/volume-1.svg",
            "icons/rumble/volume-x.svg",
            "icons/rumble/users.svg",
            "icons/rumble/user.svg",
            "icons/rumble/key.svg",
            "icons/rumble/slash.svg",
            "icons/rumble/arrow-up.svg",
            "icons/rumble/arrow-down.svg",
            "icons/rumble/download.svg",
            "icons/rumble/keyboard.svg",
            "icons/rumble/log-out.svg",
            "icons/rumble/bell.svg",
            "icons/rumble/cable.svg",
            "icons/rumble/mail.svg",
            "icons/rumble/calendar.svg",
            "icons/rumble/fingerprint.svg",
            "icons/rumble/lock.svg",
            "icons/rumble/message-square-text.svg",
            "icons/rumble/baseline.svg",
            "icons/rumble/code.svg",
            "icons/rumble/list.svg",
            "icons/rumble/text-quote.svg",
            "icons/rumble/type.svg",
            "icons/rumble/bold.svg",
            "icons/rumble/image.svg",
            "icons/rumble/italic.svg",
            "icons/rumble/link.svg",
            "icons/rumble/remove-formatting.svg",
            "icons/rumble/strikethrough.svg",
            "icons/rumble/underline.svg",
            "icons/rumble/star.svg",
            "icons/rumble/ear-off.svg",
            "icons/rumble/message-square-off.svg",
            "icons/rumble/wifi-off.svg",
            "icons/rumble/timer.svg",
        ];
        items.extend(RUMBLE_ICONS.iter().filter(|p| p.starts_with(path)).map(|p| SharedString::from(*p)));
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
