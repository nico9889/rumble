//! Persisted app settings (PLAN.md STEP 7 requirement: the Talking UI's on/off state must survive a
//! restart). STEP 7.1 grows this considerably (identity/audio-device/voice-DSP settings, anticipating
//! part of STEP 9's original "Settings & config persistence" scope — see PLAN.md).
//!
//! Stored as TOML under the OS-standard per-user config directory (`directories::ProjectDirs`, same
//! `app_identity::PROJECT_DIRS_IDENTIFIER` `identity::IdentityStore` already uses for its own
//! `data_dir()`), one level below the original client's own storage (`QSettings`, an INI file on
//! Linux, the registry on Windows, a plist on macOS) — genuinely new territory here too, not a port.

use std::cell::Cell;
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::{App, Global};
use serde::{Deserialize, Serialize};

use super::key_combo::KeyCombo;
use super::shortcuts::ShortcutAction;
use super::window_geometry::WindowGeometry;
use crate::audio::capture::CaptureChannels;
use crate::audio::levels::valid_volume;
use crate::audio::loopback::LoopbackOptions;
use crate::audio::position::PositionalOptions;
use crate::net::VoiceOptions;
use crate::recording::{Format, Layout};
use crate::state::{NoticeSettings, TargetKey};

/// The default hold-to-talk key (STEP 6b's own former `RUMBLE_PTT_KEY` default) — produces no text, so
/// it never interferes with the chat compose box.
const DEFAULT_PTT_KEY: &str = "f8";

/// How a conversation was recorded the last time.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RecordingChoices {
    pub layout: Layout,
    pub format: Format,
    /// `None` for the one in the user's documents.
    pub folder: Option<PathBuf>,
}

/// `#[serde(default)]` at the container level (not per-field) fills in *any* field missing from an
/// older/partial TOML file — e.g. a STEP 7-era file with only `show_talking_ui` — from [`Settings::
/// default`], so every field added since then is optional to have on disk without needing its own
/// `#[serde(default = "...")]` attribute.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Whether the Talking UI window is shown.
    pub show_talking_ui: bool,
    /// Whether the tree leaves out the channels with nobody in them.
    pub hide_empty_channels: bool,
    /// STEP 9.23: whether the formatting bar is shown over the message box.
    pub show_formatting_bar: bool,
    /// STEP 7.1: the identity (`identity::IdentityStore` entry, identified by its stable `.p12` file
    /// path — see `identity::StoredIdentity`'s doc for why a path, not a label) used by default once a
    /// real connect flow exists (STEP 8). `None` connects anonymously, same as today.
    pub active_identity_path: Option<PathBuf>,
    /// STEP 7.4: the audio backend ("host" in `cpal` terms, e.g. `"Alsa"`/`"Wasapi"`/`"CoreAudio"`) to
    /// open devices against (`audio::AudioController`), `None` meaning "the default/only host" — same
    /// pattern as `input_device`/`output_device` below, one level up. See `audio::device::resolve_host`.
    pub audio_backend: Option<String>,
    /// STEP 7.1: the input/output device name to (re)open (`audio::AudioController`), `None` meaning
    /// "system default" — the *only* thing `cpal` gives us to identify a device by across runs, since
    /// it exposes no stable ID.
    pub input_device: Option<String>,
    pub output_device: Option<String>,
    /// STEP 7.5: Mono (default, this app's only behavior before this STEP) or Stereo capture — a
    /// device/stream-level setting like `input_device`/`output_device` above it (changing it reopens
    /// the capture stream, see `audio::AudioController::set_capture_channels`), deliberately *not*
    /// folded into `voice_options` like the per-connection DSP knobs: it drives the shared capture ring
    /// itself, which exists independently of any Mumble connection (`audio::AudioController` opens it
    /// at app startup), not just what a `net::voice::VoicePath` does with it.
    pub capture_channels: CaptureChannels,
    /// STEP 9: the unified local-shortcut framework — every [`ShortcutAction`], PushToTalk included,
    /// binds through this one map instead of a dedicated field per action. Only actions the user has
    /// actually bound appear as keys; absent means unbound. Deliberately **not migrated** from STEP
    /// 7.1/7.2's former dedicated `ptt_key: KeyCombo` field (explicit user decision — the project isn't
    /// released yet) — an upgrading dev build simply starts with `PushToTalk` back at its default and
    /// nothing else bound, same as any other pre-STEP-9 settings file. Read fresh from here on every
    /// key event so a settings change takes effect immediately with no extra plumbing.
    pub shortcuts: BTreeMap<ShortcutAction, KeyCombo>,
    /// The keys for users and channels: whisper, shout, listen, join.
    pub target_keys: Vec<TargetKey>,
    /// Whether the desktop is asked to let shortcuts work in every program (STEP 12). Off until the user wants it, because
    /// the desktop then shows a dialog.
    pub global_shortcuts: bool,
    /// The names of what the user did not allow while the other shortcuts stayed. They are not offered again, or the desktop
    /// would ask at each start.
    pub declined_global_shortcuts: BTreeSet<String>,
    /// STEP 7.1: transmission mode/VAD threshold/AEC/noise-suppression/AGC — see `net::voice::
    /// VoiceOptions`'s own doc for why this is hot-applied over the existing command channels rather
    /// than shared behind an `Arc<Mutex<_>>`.
    pub voice_options: VoiceOptions,
    /// STEP 7.2: self-loopback ("echo test") toggle + simulated packet loss/delay — see
    /// `audio::loopback`'s module doc for what this drives and why it lives connection-independently
    /// rather than inside `voice_options`.
    pub loopback_options: LoopbackOptions,
    /// STEP 7.2: mirrors the original client's `Settings::audioWizardShown` (`Settings.cpp`/
    /// `main.cpp:844-849`) — set once the forced first-run audio setup wizard (`ui::audio_wizard`) has
    /// run to completion *or* been dismissed any other way, so it never nags again. Defaults to `false`
    /// like every other field here, but the wizard's actual *trigger* condition in `main.rs` is not just
    /// "this is `false`" — it's gated on [`SettingsStore::had_existing_config`] (a genuinely fresh
    /// install), matching the original's own `configVersion == 0` check rather than firing again for
    /// every pre-STEP-7.2 settings file that simply predates this field (see that method's own doc).
    pub audio_wizard_shown: bool,
    /// STEP 7.7: whether identity private keys are stored in the OS Keychain
    /// (`identity::IdentityStore`'s `use_keychain`/`migrate_all`) instead of alongside their
    /// certificate in a `.p12` file. Defaults to `false` (opt-in) — see PLAN.md's STEP 7.7 entry for
    /// why: existing installs must see unchanged behavior until the user actively flips this switch in
    /// the Identity settings page.
    pub use_keychain_for_identities: bool,
    /// STEP 8: saved servers (`ui::server_list`), ordered however the caller likes (the Server List
    /// window sorts alphabetically by name for display — this field itself carries no ordering
    /// guarantee). See `servers::Favorite`'s own doc for why this lives here rather than a dedicated
    /// store the way `identity::IdentityStore` does.
    pub favorites: Vec<crate::servers::Favorite>,
    /// STEP 8: whether a *new* favorite's password is stored in the OS Keychain
    /// (`servers::FavoritesStore`'s `use_keychain`/`migrate_all`) instead of in cleartext right here in
    /// this file — independent of `use_keychain_for_identities` (a saved server's password is a
    /// different secret with a different lifecycle, see `servers`'s own module doc). Defaults to
    /// `false`, same opt-in reasoning as `use_keychain_for_identities`.
    pub use_keychain_for_servers: bool,
    /// STEP 8.1: per-remote-user client-side preferences (Local Mute/Ignore/Ignore TTS/Nickname), keyed
    /// by certificate hash (`state::roster::User::cert_hash`) — this is a buddy-list-style identity, not
    /// a per-session one, so it survives the user reconnecting or joining from a different session. A
    /// certificate-less (anonymous) user has no key to persist under; `ui::user_actions` keeps that case
    /// entirely in-memory for the current connection (mirrors the original client's own
    /// `logChangeNotPermanent`). Entries whose value is `LocalUserPrefs::default()` are removed rather
    /// than kept (see `SettingsStore::set_local_user_prefs`), so this map never accumulates no-op rows.
    pub local_user_prefs: std::collections::BTreeMap<String, LocalUserPrefs>,
    /// Bugfix (user-reported: "the original client remembers mic mute across restarts, rumble
    /// doesn't"): the local user's own self-mute/self-deafen toggle, mirroring the original's
    /// persisted `Settings::bMute`/`bDeaf`. `ui::RosterView::new` reads these to initialize the
    /// toolbar's own state immediately (so it's correct even before any connection exists), and
    /// `event_loop.rs` re-sends them as part of the initial connect state once `NetEvent::ServerConnected`
    /// arrives, the same way the original re-applies its saved mute/deafen state to every new
    /// connection.
    pub self_mute: bool,
    pub self_deaf: bool,
    /// Whether the light or the dark theme is shown.
    pub theme_mode: ThemeModeChoice,
    /// The names of the themes chosen for light and for dark. `None` is the default theme of `gpui-component`, and so is a name
    /// that no theme has (any more).
    pub light_theme: Option<String>,
    pub dark_theme: Option<String>,
    /// The one theme that was chosen before there was one for light and one for dark. `ui::settings::adopt_earlier_theme` turns
    /// it into the fields above.
    pub theme_name: Option<String>,
    /// STEP 9: the main window's last known size/position, restored on next launch — `None` before the
    /// first close (falls back to `ui/main_window.rs`'s existing centered-on-screen default). Only ever a
    /// `WindowGeometry` captured at close time, never a live-tracked value; see that type's own doc for
    /// why maximized/fullscreen state isn't remembered too.
    pub window_geometry: Option<WindowGeometry>,
    /// How the messages of the chat are drawn.
    pub chat_layout: ChatLayout,
    /// What closing the main window does while connected.
    #[serde(alias = "confirm_quit_while_connected")]
    pub closing_while_connected: ClosingWhileConnected,
    /// Whether rumble shows an icon in the system tray (STEP 10.2).
    pub show_tray_icon: bool,
    /// WP-R02 part 2: upstream's "Force TCP mode" (`bTCPCompat`): voice only through the TCP tunnel and
    /// no UDP pings. Set on the Settings "Network" page, applied at once to the running connection.
    pub force_tcp: bool,
    /// Whether a connection that drops is made again on its own (STEP 9.21), upstream's "Reconnect automatically".
    pub auto_reconnect: bool,
    /// Whether the open server list asks the saved servers for their users and latency (STEP 9.21, D-4). Each of them
    /// then sees the user's address without a connection.
    pub ping_saved_servers: bool,
    /// WP-R02 part 2: servers on which UDP did not work (a direction never counted a datagram before the
    /// fallback), keyed by `host:port` as typed (`net::server_key`, R-D3). A connection to one starts its
    /// voice on the TCP tunnel and probes UDP in the background; a return to UDP removes the entry.
    /// Unbounded, like upstream's table: one short entry per server that ever failed.
    pub udp_broken_servers: BTreeSet<String>,
    /// The volume of everything rumble plays (STEP 9.22), from 0 to `audio::levels::MAX_VOLUME`.
    pub output_volume: f32,
    /// Where the voices of players are heard from (STEP 15).
    pub positional_audio: PositionalOptions,
    /// What rumble tells about, and how.
    pub notices: NoticeSettings,
    /// The last choices for a recording.
    pub recording: RecordingChoices,
}

/// One remote user's client-side-only preferences (STEP 8.1) — none of this is sent to the server or
/// visible to anyone else, matching the original client's local buddy-list behavior for the same
/// actions (Local Mute/Ignore/Ignore TTS/Nickname/Volume in `MainWindow`'s user context menu).
///
/// Does *not* derive `Default`: `local_volume`'s meaningful default is `1.0` (unity gain), not `f32`'s
/// own `0.0` (silence) — see the manual `impl Default` below.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LocalUserPrefs {
    /// Silences this user's incoming voice locally (STEP 8.1's "real" Local Mute — see
    /// `net::command::ConnectionCommand::SetLocalMute`), independent of any server-side mute and of
    /// `local_volume` below (muted overrides whatever volume is set, rather than the two multiplying).
    pub local_mute: bool,
    /// Drops this user's chat messages as they arrive (`event_loop.rs`'s `NetEvent::TextMessage` handler); the ones
    /// already in the log stay.
    pub local_ignore: bool,
    /// Not used: `rumble` has no text-to-speech and nothing sets this. Saved so that the messages of this user
    /// can be left out of it once it exists (STEP 14).
    pub local_ignore_tts: bool,
    /// A local name for this user, shown beside their real one in the roster and the Talking UI, as upstream does
    /// by default. The chat keeps the real name.
    pub nickname: Option<String>,
    /// The name this user had when they were added as a friend; `None` for whoever is not one. The server knows nothing
    /// of friends.
    pub friend_name: Option<String>,
    /// Local playback gain multiplier for this user's incoming voice (STEP 8.1's "Local Volume" menu
    /// item), `1.0` = unchanged. Independent of `local_mute` — see that field's doc. Wired the same way
    /// as Local Mute: `net::command::ConnectionCommand::SetLocalVolume` updates a plain `HashMap<u32,
    /// f32>` inside `drive_connection`, consulted by `Mixer::render`/`JitterBuffer::render_into`.
    pub local_volume: f32,
}

/// The name shown beside a user's current one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtherName<'a> {
    /// The one the local user gave them.
    Nickname(&'a str),
    /// The one a friend had when they were added, if they have changed it.
    AddedAs(&'a str),
}

impl<'a> OtherName<'a> {
    pub fn text(self) -> &'a str {
        match self {
            Self::Nickname(name) | Self::AddedAs(name) => name,
        }
    }
}

impl LocalUserPrefs {
    /// Whether the user plays louder or quieter than normal.
    pub fn changes_volume(&self) -> bool {
        (self.local_volume - 1.0).abs() > 0.004
    }

    pub fn is_friend(&self) -> bool {
        self.friend_name.is_some()
    }

    /// What to show beside `current_name`, which itself is always shown. A nickname already says who a renamed friend is.
    pub fn other_name(&self, current_name: &str) -> Option<OtherName<'_>> {
        let added_as = || self.friend_name.as_deref().filter(|name| *name != current_name).map(OtherName::AddedAs);
        self.nickname.as_deref().map(OtherName::Nickname).or_else(added_as)
    }
}

impl Default for LocalUserPrefs {
    fn default() -> Self {
        Self { local_mute: false, local_ignore: false, local_ignore_tts: false, nickname: None, friend_name: None, local_volume: 1.0 }
    }
}

/// Only `PushToTalk` ships pre-bound (to `f8`, matching STEP 7.1's original default) — every other
/// action starts unbound, same "no default key" behavior as the original client's own `MuteSelf`/
/// `DeafenSelf` (`MainWindow.cpp:240-247` constructs both with a trailing `0`, no default sequence).
fn default_shortcuts() -> BTreeMap<ShortcutAction, KeyCombo> {
    BTreeMap::from([(ShortcutAction::PushToTalk, KeyCombo::bare(DEFAULT_PTT_KEY))])
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_talking_ui: false,
            hide_empty_channels: false,
            show_formatting_bar: false,
            active_identity_path: None,
            audio_backend: None,
            input_device: None,
            output_device: None,
            capture_channels: CaptureChannels::default(),
            shortcuts: default_shortcuts(),
            target_keys: Vec::new(),
            global_shortcuts: false,
            declined_global_shortcuts: BTreeSet::new(),
            voice_options: VoiceOptions::default(),
            loopback_options: LoopbackOptions::default(),
            audio_wizard_shown: false,
            use_keychain_for_identities: false,
            favorites: Vec::new(),
            use_keychain_for_servers: false,
            local_user_prefs: std::collections::BTreeMap::new(),
            self_mute: false,
            self_deaf: false,
            theme_mode: ThemeModeChoice::default(),
            light_theme: None,
            dark_theme: None,
            theme_name: None,
            window_geometry: None,
            chat_layout: ChatLayout::default(),
            closing_while_connected: ClosingWhileConnected::default(),
            show_tray_icon: true,
            force_tcp: false,
            auto_reconnect: true,
            ping_saved_servers: true,
            udp_broken_servers: BTreeSet::new(),
            output_volume: 1.0,
            positional_audio: PositionalOptions::default(),
            notices: NoticeSettings::default(),
            recording: RecordingChoices::default(),
        }
    }
}

/// See [`Settings::theme_mode`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThemeModeChoice {
    /// As the desktop is.
    #[default]
    System,
    Light,
    Dark,
}

/// How the messages of the chat are drawn.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ChatLayout {
    #[default]
    Bubbles,
    /// Lines of text, as in upstream's log.
    Text,
}

/// What closing the main window does while connected. Without a connection it ends rumble.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub enum ClosingWhileConnected {
    #[default]
    Ask,
    /// Stay connected, without a window.
    KeepRunning,
    Quit,
}

impl<'de> Deserialize<'de> for ClosingWhileConnected {
    /// Also reads the switch "Confirm before quitting while connected" that was in its place up to 1.0.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        enum Choice {
            Ask,
            KeepRunning,
            Quit,
        }
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Saved {
            Choice(Choice),
            Confirm(bool),
        }
        Ok(match Saved::deserialize(deserializer)? {
            Saved::Choice(Choice::Ask) | Saved::Confirm(true) => Self::Ask,
            Saved::Choice(Choice::KeepRunning) => Self::KeepRunning,
            Saved::Choice(Choice::Quit) | Saved::Confirm(false) => Self::Quit,
        })
    }
}

/// Who uses a key combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOwner {
    Shortcut(ShortcutAction),
    /// The one at this place in [`Settings::target_keys`].
    Target(usize),
}

impl Settings {
    /// Updates what refers to the identities that changed file.
    pub fn identities_moved(&mut self, moved: &[crate::identity::MigratedIdentity]) {
        let of_favorites = self.favorites.iter_mut().map(|favorite| &mut favorite.identity_path);
        for path in of_favorites.chain([&mut self.active_identity_path]).flatten() {
            if let Some(moved) = moved.iter().find(|moved| moved.old_path == *path) {
                path.clone_from(&moved.new_path);
            }
        }
    }
}

/// How long after a change it is saved, with what else changed meanwhile: turning the wheel over a volume changes it many
/// times a second.
const SAVE_DELAY: Duration = Duration::from_millis(500);

/// Why the saved settings are not in use. Its text is for the user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadProblem {
    /// The file could not be read, or was damaged and could not be moved aside. It is left as it is: nothing is saved over
    /// it.
    InPlace { path: PathBuf, detail: String },
    /// The file was damaged, and is now at `backup`.
    MovedAside { path: PathBuf, backup: PathBuf },
}

impl std::fmt::Display for LoadProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InPlace { path, detail } => write!(
                f,
                "The settings and saved servers ({}) could not be read: {detail}. rumble started with the default settings. Changes are not saved, so that the file is not replaced. Restart rumble once the file can be read.",
                path.display()
            ),
            Self::MovedAside { path, backup } => write!(
                f,
                "The settings and saved servers ({}) were damaged. The file was moved to {}, and rumble started with the default settings.",
                path.display(),
                backup.display()
            ),
        }
    }
}

/// Why a change that had to be on disk is not. Either way the settings are without it again.
#[derive(Debug)]
pub enum NotSaved {
    /// The file does not have the change, and will not get it.
    TakenBack(io::Error),
    /// The file may have the change: nothing that it refers to may be deleted.
    Unclear(io::Error),
}

/// Settings to write, away from the interface thread if wanted.
#[must_use]
pub struct PendingSave {
    file: Arc<SettingsFile>,
    revision: u64,
    settings: Settings,
}

impl PendingSave {
    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn write(self) -> io::Result<()> {
        self.file.write(self.revision, &self.settings)
    }

    /// Writes these settings, which are without the change of the revision `changed`, and sees to it that no write that is
    /// still on its way brings the change to the file. Fails if the file has the change and cannot be written.
    pub fn write_without(self, changed: u64) -> io::Result<()> {
        self.file.oldest_wanted.fetch_max(self.revision, Ordering::AcqRel);
        // This also waits for a write that had already begun.
        let written = self.file.write(self.revision, &self.settings);
        if self.file.saved.load(Ordering::Acquire) < changed { Ok(()) } else { written }
    }
}

/// Where the settings are saved. Shared with the background task that writes them.
struct SettingsFile {
    /// `None` if there is no home directory, or if the file there holds settings that could not be read.
    path: Option<PathBuf>,
    /// Held while writing: one write at a time.
    writing: Mutex<()>,
    /// The revision that is in the file. Changes only while `writing` is held.
    saved: AtomicU64,
    /// Older revisions are not written any more: they have a change that was taken back.
    oldest_wanted: AtomicU64,
}

impl SettingsFile {
    /// Writes `settings` atomically, unless a later revision has overtaken this one: old settings must not come back.
    fn write(&self, revision: u64, settings: &Settings) -> io::Result<()> {
        // What the lock guards is in the file and in `saved`, both correct also after a panic.
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        if self.saved.load(Ordering::Acquire) >= revision || self.oldest_wanted.load(Ordering::Acquire) > revision {
            return Ok(());
        }
        let Some(path) = self.path.as_deref() else {
            return Err(io::Error::other("there is no settings file that can be written"));
        };
        crate::config_file::write_pretty_toml(path, settings)?;
        self.saved.store(revision, Ordering::Release);
        Ok(())
    }
}

/// Owns the current in-memory [`Settings`] plus where they're persisted, as a `gpui::Global` so any
/// view/action handler can read or flip a setting without threading a value through every
/// constructor — same pattern `state::LinkWarningPreference` already uses, just with a disk-backed
/// value instead of a session-only one. It is the only source of the settings: a view that needs one reads it here.
///
/// A setter changes the settings at once. [`Self::install`] sees to it that they are saved shortly after, and when the
/// program closes. What must be on disk before the next step uses [`Self::change_and_save`], or [`Self::change`] when the
/// steps run away from the interface thread.
pub struct SettingsStore {
    file: Arc<SettingsFile>,
    settings: Settings,
    /// Counts the changes of `settings`.
    revision: u64,
    /// STEP 7.2: whether a `settings.toml` file already existed on disk at open time, regardless of
    /// whether it could be used — see [`Self::had_existing_config`]'s own doc.
    file_existed: bool,
    load_problem: Option<LoadProblem>,
}

impl SettingsStore {
    /// Opens the real per-user settings file, loading whatever is there, or the defaults if there is none or it cannot be
    /// used (see [`Self::load_problem`]).
    pub fn open() -> Self {
        match default_path() {
            Some(path) => Self::from_read(std::fs::read(&path), path),
            // "Never block app start", as `IdentityStore`/`SoundEngine`: the settings then last until the program ends.
            None => Self::new(None, Settings::default(), false, None),
        }
    }

    /// For tests: a store rooted at an arbitrary path, so tests never touch the real per-user config
    /// directory `open()` resolves to — same rationale as `IdentityStore::at`. `pub(crate)` (not
    /// private): `ui/main_window.rs`'s own window-level test needs this too, now that `RumbleWindow`'s PTT
    /// handling reads `SettingsStore` on every keystroke (STEP 7.1).
    #[cfg(test)]
    pub(crate) fn at(path: PathBuf) -> Self {
        Self::from_read(std::fs::read(&path), path)
    }

    /// The store of the file at `path`, given what reading it returned. Only a file that is not there means that there are no
    /// settings. A damaged one (not text, not TOML, or of a shape that `Settings` no longer accepts) is renamed to the same
    /// name plus a `.bck` suffix, in place of the backup of an earlier damage. One that cannot be read, or cannot be renamed,
    /// is never written. There is no attempt to recover single fields of a damaged file (deferred by the user, see PLAN.md's
    /// STEP 9 entry).
    fn from_read(contents: io::Result<Vec<u8>>, path: PathBuf) -> Self {
        let in_place = |path: PathBuf, detail: String| {
            tracing::warn!("{} is left alone: {detail}", path.display());
            Self::new(None, Settings::default(), true, Some(LoadProblem::InPlace { path, detail }))
        };
        let contents = match contents {
            Ok(contents) => zeroize::Zeroizing::new(contents),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Self::new(Some(path), Settings::default(), false, None),
            Err(e) => return in_place(path, e.to_string()),
        };
        // The errors are reduced to their message: their full text quotes the file, which can hold passwords.
        let parsed = std::str::from_utf8(&contents)
            .map_err(|e| e.to_string())
            .and_then(|text| toml::from_str(text).map_err(|e| e.message().to_string()));
        let detail = match parsed {
            Ok(settings) => return Self::new(Some(path), settings, true, None).with_target_ids(),
            Err(detail) => detail,
        };
        let backup = backup_path(&path);
        if let Err(e) = std::fs::rename(&path, &backup) {
            return in_place(path, format!("it is damaged, and could not be moved to {}: {e}", backup.display()));
        }
        tracing::warn!("{} was damaged ({detail}) and is now {}", path.display(), backup.display());
        Self::new(Some(path.clone()), Settings::default(), true, Some(LoadProblem::MovedAside { path, backup }))
    }

    fn new(path: Option<PathBuf>, settings: Settings, file_existed: bool, load_problem: Option<LoadProblem>) -> Self {
        let file = SettingsFile { path, writing: Mutex::new(()), saved: AtomicU64::new(0), oldest_wanted: AtomicU64::new(0) };
        Self { file: Arc::new(file), settings, revision: 0, file_existed, load_problem }
    }

    /// Gives the keys from before STEP 12 their ids.
    fn with_target_ids(mut self) -> Self {
        let without: Vec<&mut TargetKey> = self.settings.target_keys.iter_mut().filter(|key| key.id.is_empty()).collect();
        if !without.is_empty() {
            for key in without {
                key.id = uuid::Uuid::new_v4().to_string();
            }
            self.changed();
        }
        self
    }

    /// Makes this the program's settings, and keeps them saved: a change is written [`SAVE_DELAY`] later away from the
    /// interface thread, and one still waiting when the program closes is written then.
    pub fn install(self, cx: &mut App) {
        cx.set_global(self);
        let saving = Rc::new(Cell::new(false));
        cx.observe_global::<Self>(move |cx| {
            if saving.get() || !cx.global::<Self>().has_unsaved_changes() {
                return;
            }
            saving.set(true);
            let saving = saving.clone();
            cx.spawn(async move |cx| {
                loop {
                    cx.background_executor().timer(SAVE_DELAY).await;
                    let (file, revision, settings) = cx.update(|cx| {
                        let store = cx.global::<Self>();
                        (store.file.clone(), store.revision, store.settings.clone())
                    });
                    let written = cx.background_executor().spawn(async move { file.write(revision, &settings) }).await;
                    if let Err(e) = written {
                        tracing::warn!("failed to save settings: {e}");
                    }
                    // After a failure the next change tries again, and so does closing.
                    if cx.update(|cx| cx.global::<Self>().revision) == revision {
                        break;
                    }
                }
                saving.set(false);
            })
            .detach();
        })
        .detach();
        cx.on_app_quit(|cx| {
            cx.global::<Self>().save_when_closing();
            async {}
        })
        .detach();
    }

    pub(crate) fn save_when_closing(&self) {
        if self.has_unsaved_changes() {
            if let Err(e) = self.save_now() {
                tracing::warn!("failed to save settings while closing: {e}");
            }
        }
    }

    /// Whether there are changes that the file could have and does not.
    fn has_unsaved_changes(&self) -> bool {
        self.file.path.is_some() && self.file.saved.load(Ordering::Acquire) < self.revision
    }

    /// Notes that `settings` changed.
    fn changed(&mut self) {
        self.revision += 1;
    }

    /// Saves the settings before returning, on this thread.
    pub fn save_now(&self) -> io::Result<()> {
        self.file.write(self.revision, &self.settings)
    }

    /// Changes the settings and saves them before returning, or changes nothing. For changes that something irreversible
    /// follows, such as deleting a secret that the old settings refer to.
    pub fn change_and_save(&mut self, change: impl FnOnce(&mut Settings)) -> io::Result<()> {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings == before && !self.has_unsaved_changes() {
            return Ok(());
        }
        self.changed();
        let saved = self.save_now();
        if saved.is_err() {
            self.settings = before;
            self.changed();
        }
        saved
    }

    /// Changes the settings now, and returns what is to be written before the next step. If writing it fails,
    /// [`Self::take_back`] follows.
    pub fn change(&mut self, change: impl FnOnce(&mut Settings)) -> PendingSave {
        let before = self.settings.clone();
        change(&mut self.settings);
        if self.settings != before {
            self.changed();
        }
        self.pending_save()
    }

    /// Undoes with `take_back` a change whose revision `changed` could not be written, and returns what is to be written to
    /// settle it ([`PendingSave::write_without`]). `None` if the file has the change after all, by a later save.
    pub fn take_back(&mut self, changed: u64, take_back: impl FnOnce(&mut Settings)) -> Option<PendingSave> {
        if self.file.saved.load(Ordering::Acquire) >= changed {
            return None;
        }
        take_back(&mut self.settings);
        self.changed();
        Some(self.pending_save())
    }

    fn pending_save(&self) -> PendingSave {
        PendingSave { file: self.file.clone(), revision: self.revision, settings: self.settings.clone() }
    }

    /// Why the saved settings are not in use, if they are not.
    pub fn load_problem(&self) -> Option<&LoadProblem> {
        self.load_problem.as_ref()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Whether a `settings.toml` already existed on disk when this store was opened, regardless of
    /// whether every field in it actually parsed. This is the rumble port's equivalent of the original
    /// client's `Settings::configVersion == 0` genuine-first-run check (`Settings.cpp:1129-1134`, read via
    /// `LOAD(configVersion, "lastupdate")`) — the one caller that needs this (`main.rs`'s forced first-run
    /// audio setup wizard trigger) only cares "is this a genuine fresh install," not "did every field in a
    /// growing struct happen to still deserialize."
    ///
    /// STEP 7.6 hotfix: this used to be `existing.is_some()` — i.e. successful parse, not file existence.
    /// That conflated two genuinely different situations `main.rs`'s caller cannot afford to conflate: "no
    /// file at all" (a real first run) and "a file exists but a field's on-disk shape no longer matches
    /// this build" (an upgrade, `toml::from_str`'s all-or-nothing struct deserialization then wipes the
    /// *entire* `Settings` back to `Settings::default()` — see `net::voice::TransmitMode`'s own doc for a
    /// concrete instance of exactly this). Under the old `existing.is_some()` definition, that second case
    /// silently re-satisfied "genuine fresh install" on every subsequent launch until the user changed any
    /// setting again, re-opening the forced first-run wizard — a live-tested trigger for a real startup
    /// crash (a `RefCell` reentrancy panic in gpui's Wayland backend, hit by opening a second window during
    /// startup). Checking file existence instead decouples "is this a first run" from "did this one struct
    /// happen to still parse," which is the actual recurring hazard as the settings schema keeps growing —
    /// a schema-shape change degrading gracefully to defaults (STEP 7.2's own precedent, `ptt_key: String
    /// -> KeyCombo`) is fine; it must never also silently re-arm a forced-window-open at every launch.
    pub fn had_existing_config(&self) -> bool {
        self.file_existed
    }

    /// Sets the Talking UI's persisted visibility.
    pub fn set_show_talking_ui(&mut self, show: bool) {
        self.settings.show_talking_ui = show;
        self.changed();
    }

    pub fn change_recording(&mut self, change: impl FnOnce(&mut RecordingChoices)) {
        change(&mut self.settings.recording);
        self.changed();
    }

    pub fn change_notices(&mut self, change: impl FnOnce(&mut NoticeSettings)) {
        change(&mut self.settings.notices);
        self.changed();
    }

    pub fn set_hide_empty_channels(&mut self, hide: bool) {
        self.settings.hide_empty_channels = hide;
        self.changed();
    }

    pub fn set_show_formatting_bar(&mut self, show: bool) {
        self.settings.show_formatting_bar = show;
        self.changed();
    }

    /// STEP 7.1: sets the default identity for a future connect flow (STEP 8) — see `Settings::
    /// active_identity_path`'s doc.
    pub fn set_active_identity_path(&mut self, path: Option<PathBuf>) {
        self.settings.active_identity_path = path;
        self.changed();
    }

    pub fn set_audio_backend(&mut self, name: Option<String>) {
        self.settings.audio_backend = name;
        self.changed();
    }

    pub fn set_input_device(&mut self, name: Option<String>) {
        self.settings.input_device = name;
        self.changed();
    }

    pub fn set_output_device(&mut self, name: Option<String>) {
        self.settings.output_device = name;
        self.changed();
    }

    pub fn set_capture_channels(&mut self, capture_channels: CaptureChannels) {
        self.settings.capture_channels = capture_channels;
        self.changed();
    }

    /// Binds `action` to `combo`, replacing whatever it was previously bound to (or adding it, if it
    /// was unbound). Does **not** enforce single-ownership-per-combo itself — the Shortcuts settings
    /// page (`ui::settings::shortcuts_page`) is responsible for detecting a combo already bound to a
    /// *different* action and confirming the reassignment with the user before calling this; by the
    /// time this runs, any such reassignment has already been decided.
    pub fn bind_shortcut(&mut self, action: ShortcutAction, combo: KeyCombo) {
        self.settings.shortcuts.insert(action, combo);
        self.changed();
    }

    /// Removes any binding for `action` — used when the Shortcuts page reassigns a combo away from its
    /// previous owner, and by a row's Clear button (F27, STEP 9.8).
    pub fn unbind_shortcut(&mut self, action: ShortcutAction) {
        self.settings.shortcuts.remove(&action);
        self.changed();
    }

    /// Who has `combo`. An empty one, for no key, belongs to nobody.
    pub fn key_owner(&self, combo: &KeyCombo) -> Option<KeyOwner> {
        if combo.key.is_empty() {
            return None;
        }
        let shortcut = self.settings.shortcuts.iter().find(|(_, used)| *used == combo).map(|(action, _)| KeyOwner::Shortcut(*action));
        shortcut.or_else(|| self.settings.target_keys.iter().position(|key| key.combo == *combo).map(KeyOwner::Target))
    }

    /// What `owner` does, in words.
    pub fn key_owner_label(&self, owner: KeyOwner) -> String {
        match owner {
            KeyOwner::Shortcut(action) => action.label().to_string(),
            KeyOwner::Target(index) => self.settings.target_keys.get(index).map(|key| key.action.label()).unwrap_or_default(),
        }
    }

    /// Takes the key from `owner`, which stays without one.
    pub fn free_key(&mut self, owner: KeyOwner) {
        match owner {
            KeyOwner::Shortcut(action) => self.unbind_shortcut(action),
            KeyOwner::Target(index) => {
                if let Some(key) = self.settings.target_keys.get_mut(index) {
                    key.combo = KeyCombo::default();
                    self.changed();
                }
            }
        }
    }

    /// Saves `key` in place of the one at `index`, or as a new one, and takes its combination from whoever had it.
    pub fn save_target_key(&mut self, index: Option<usize>, mut key: TargetKey) {
        if let Some(owner) = self.key_owner(&key.combo).filter(|owner| index.map(KeyOwner::Target) != Some(*owner)) {
            self.free_key(owner);
        }
        match index.and_then(|index| self.settings.target_keys.get_mut(index)) {
            Some(present) => {
                if present.action == key.action {
                    key.id = std::mem::take(&mut present.id);
                }
                *present = key;
            }
            None => self.settings.target_keys.push(key),
        }
        self.changed();
    }

    pub fn remove_target_key(&mut self, index: usize) {
        if index < self.settings.target_keys.len() {
            self.settings.target_keys.remove(index);
            self.changed();
        }
    }

    pub fn set_voice_options(&mut self, options: VoiceOptions) {
        self.settings.voice_options = options;
        self.changed();
    }

    pub fn set_loopback_options(&mut self, options: LoopbackOptions) {
        self.settings.loopback_options = options;
        self.changed();
    }

    /// STEP 7.2: marks the forced first-run audio setup wizard as done — called exactly once, from
    /// `ui::audio_wizard`'s window-closed hook, regardless of *how* the wizard's window closed (Finish,
    /// the native close button, …) — mirrors the original's own `main.cpp` sequence, which sets
    /// `audioWizardShown = true` unconditionally right after `wizard->exec()` returns, independent of the
    /// dialog's own accept/reject result.
    pub fn set_audio_wizard_shown(&mut self, shown: bool) {
        self.settings.audio_wizard_shown = shown;
        self.changed();
    }

    /// STEP 8.1: the current local prefs for a certificate hash, or an all-`false`/`None` default if
    /// none have ever been set for it (indistinguishable from "explicitly reset to default," which is
    /// intentional — see `set_local_user_prefs`'s doc on why a default-valued entry isn't kept on disk).
    pub fn local_user_prefs(&self, cert_hash: &str) -> LocalUserPrefs {
        self.settings.local_user_prefs.get(cert_hash).cloned().unwrap_or_default()
    }

    /// Sets one certificate hash's local prefs. A `prefs` equal to
    /// `LocalUserPrefs::default()` (every toggle off, no nickname) removes the entry instead of storing
    /// it — an all-default row carries no information over just being absent, and this keeps the map
    /// from accumulating a permanent entry for every user ever right-clicked.
    pub fn set_local_user_prefs(&mut self, cert_hash: &str, prefs: LocalUserPrefs) {
        if prefs == LocalUserPrefs::default() {
            self.settings.local_user_prefs.remove(cert_hash);
        } else {
            self.settings.local_user_prefs.insert(cert_hash.to_string(), prefs);
        }
        self.changed();
    }

    /// Bugfix: persists the local user's own self-mute toggle — see `Settings::self_mute`'s doc.
    pub fn set_self_mute(&mut self, mute: bool) {
        self.settings.self_mute = mute;
        self.changed();
    }

    /// Bugfix: persists the local user's own self-deafen toggle — see `Settings::self_deaf`'s doc.
    pub fn set_self_deaf(&mut self, deaf: bool) {
        self.settings.self_deaf = deaf;
        self.changed();
    }

    /// `ui::settings::apply_theme` shows what is chosen here.
    pub fn set_theme_mode(&mut self, mode: ThemeModeChoice) {
        self.settings.theme_mode = mode;
        self.settings.theme_name = None;
        self.changed();
    }

    pub fn set_light_theme(&mut self, name: Option<String>) {
        self.settings.light_theme = name;
        self.settings.theme_name = None;
        self.changed();
    }

    pub fn set_dark_theme(&mut self, name: Option<String>) {
        self.settings.dark_theme = name;
        self.settings.theme_name = None;
        self.changed();
    }

    /// STEP 9: captures the main window's current size/position — called once, right before the window
    /// actually closes (`ui/main_window.rs`'s `on_window_should_close` hook), not on every resize/move.
    pub fn set_window_geometry(&mut self, geometry: WindowGeometry) {
        self.settings.window_geometry = Some(geometry);
        self.changed();
    }

    pub fn set_chat_layout(&mut self, layout: ChatLayout) {
        self.settings.chat_layout = layout;
        self.changed();
    }

    pub fn set_closing_while_connected(&mut self, choice: ClosingWhileConnected) {
        self.settings.closing_while_connected = choice;
        self.changed();
    }

    /// Turns the shortcuts that work in every program on or off. Turning them on offers everything again.
    pub fn set_global_shortcuts(&mut self, wanted: bool) {
        self.settings.global_shortcuts = wanted;
        if wanted {
            self.settings.declined_global_shortcuts.clear();
        }
        self.changed();
    }

    /// The user did not allow the shortcuts with these names.
    pub fn decline_global_shortcuts(&mut self, names: impl IntoIterator<Item = String>) {
        self.settings.declined_global_shortcuts.extend(names);
        self.changed();
    }

    pub fn set_show_tray_icon(&mut self, enabled: bool) {
        self.settings.show_tray_icon = enabled;
        self.changed();
    }

    /// WP-R02 part 2: persists the Network page's "Force TCP mode" switch. The caller also applies it to
    /// the network bridge (`NetworkBridge::set_force_tcp`).
    pub fn set_force_tcp(&mut self, force_tcp: bool) {
        self.settings.force_tcp = force_tcp;
        self.changed();
    }

    pub fn set_ping_saved_servers(&mut self, enabled: bool) {
        self.settings.ping_saved_servers = enabled;
        self.changed();
    }

    /// The caller also applies it (`ui::positional_audio`).
    pub fn set_positional_audio(&mut self, options: PositionalOptions) {
        self.settings.positional_audio = options;
        self.changed();
    }

    /// The caller also applies it (`NetworkBridge::output_volume`).
    pub fn set_output_volume(&mut self, volume: f32) {
        self.settings.output_volume = valid_volume(volume);
        self.changed();
    }

    /// The caller also tells the network bridge (`NetworkBridge::set_auto_reconnect`).
    pub fn set_auto_reconnect(&mut self, enabled: bool) {
        self.settings.auto_reconnect = enabled;
        self.changed();
    }

    /// Whether the server `host:port` is remembered as having no working UDP (see
    /// `Settings::udp_broken_servers`).
    pub fn udp_known_broken(&self, host: &str, port: u16) -> bool {
        self.settings.udp_broken_servers.contains(&crate::net::server_key(host, port))
    }

    /// Applies one transport memory update for `server` (`net::TransportTransition::memory_update`):
    /// `Some(true)` marks it, `Some(false)` clears the mark, `None` leaves it. Saves only when the set
    /// actually changed; returns whether it did.
    pub fn apply_udp_memory(&mut self, server: &str, update: Option<bool>) -> bool {
        let changed = apply_udp_memory_update(&mut self.settings.udp_broken_servers, server, update);
        if changed {
            self.changed();
        }
        changed
    }
}

impl Global for SettingsStore {}

/// The pure part of [`SettingsStore::apply_udp_memory`]: returns whether `servers` changed.
fn apply_udp_memory_update(servers: &mut BTreeSet<String>, server: &str, update: Option<bool>) -> bool {
    match update {
        Some(true) => servers.insert(server.to_owned()),
        Some(false) => servers.remove(server),
        None => false,
    }
}

fn default_path() -> Option<PathBuf> {
    crate::config_file::default_path("settings.toml")
}

/// `settings.toml` -> `settings.toml.bck` — appends to the whole file name (not a sibling with a
/// different extension), so it stays obviously associated with the original in a directory listing.
fn backup_path(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".bck");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A unique temp directory, removed on drop — same rationale as `identity::test_support::TestDir`
    /// (not reused directly: that one is private to the `identity` module).
    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
            let path = std::env::temp_dir().join(format!("rumble-settings-test-{nanos}"));
            Self(path)
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn default_is_talking_ui_hidden() {
        assert!(!Settings::default().show_talking_ui);
        // STEP 9: only PushToTalk ships pre-bound — see `default_shortcuts`'s own doc.
        assert_eq!(Settings::default().shortcuts.get(&ShortcutAction::PushToTalk), Some(&KeyCombo::bare(DEFAULT_PTT_KEY)));
        assert_eq!(Settings::default().shortcuts.len(), 1);
        assert_eq!(Settings::default().active_identity_path, None);
        // STEP 7.4: `None` means "the default/only host" — see `audio::device::resolve_host`.
        assert_eq!(Settings::default().audio_backend, None);
        // STEP 7.5: matches this app's only behavior before this STEP.
        assert_eq!(Settings::default().capture_channels, CaptureChannels::Mono);
        // STEP 7.2: matches the pre-existing hardcoded `JITTER_TARGET_SAMPLES` (40ms).
        assert_eq!(Settings::default().voice_options.jitter_buffer_margin_ms, 40);
        // STEP 7.3: matches this app's pre-STEP-7.3 hardcoded behavior (`QualityPreset::Balanced` ==
        // 40000bps/20ms) and the original client's own "Allow low delay mode" default (on).
        assert_eq!(Settings::default().voice_options.quality_preset, crate::net::QualityPreset::Balanced);
        assert!(Settings::default().voice_options.low_delay_mode);
        // STEP 7.2: loopback off, no simulated impairment, matching upstream's own `LoopMode::None`/
        // `dPacketLoss = 0`/`dMaxPacketDelay = 0` defaults.
        assert_eq!(Settings::default().loopback_options, LoopbackOptions::default());
        assert!(!Settings::default().loopback_options.enabled);
        assert_eq!(Settings::default().loopback_options.packet_loss, 0.0);
        assert_eq!(Settings::default().loopback_options.max_delay_ms, 0);
        // STEP 7.2: mirrors upstream's own `audioWizardShown` default (`false` until the wizard runs, or
        // the on-disk config predates the field's introduction and never explicitly ran it either).
        assert!(!Settings::default().audio_wizard_shown);
        // STEP 7.7: opt-in, off until the user flips the Identity page's toggle — see that field's doc.
        assert!(!Settings::default().use_keychain_for_identities);
        // STEP 8: no saved servers, and opt-in off, until the user adds a favorite / flips the Server
        // List window's toggle — see those fields' own docs.
        assert!(Settings::default().favorites.is_empty());
        assert!(!Settings::default().use_keychain_for_servers);
        // STEP 8.1: no per-user client-side prefs until the user right-clicks someone.
        assert!(Settings::default().local_user_prefs.is_empty());
        // Bugfix: unmuted/undeafened until the user actually mutes, matching the original client's
        // own bMute/bDeaf defaults.
        assert!(!Settings::default().self_mute);
        assert!(!Settings::default().self_deaf);
        // STEP 9: follows the OS light/dark appearance until the user picks a specific theme; no
        // remembered window geometry before the first close; asks before quitting while connected,
        // matching the original's own default.
        assert_eq!(Settings::default().theme_mode, ThemeModeChoice::System);
        assert_eq!(Settings::default().window_geometry, None);
        assert_eq!(Settings::default().chat_layout, ChatLayout::Bubbles);
        assert_eq!(Settings::default().closing_while_connected, ClosingWhileConnected::Ask);
        assert!(Settings::default().show_tray_icon);
    }

    /// STEP 9: the Appearance page's three new settings follow the same setter/persist pattern as
    /// everything else here.
    #[test]
    fn appearance_settings_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_theme_mode(ThemeModeChoice::Dark);
        store.set_light_theme(Some("Paper".to_string()));
        store.set_dark_theme(Some("Dracula".to_string()));
        store.set_window_geometry(WindowGeometry { x: 10.0, y: 20.0, width: 900.0, height: 700.0 });
        store.set_chat_layout(ChatLayout::Text);
        store.set_closing_while_connected(ClosingWhileConnected::KeepRunning);
        store.set_show_tray_icon(false);

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.settings().theme_mode, ThemeModeChoice::Dark);
        assert_eq!(reopened.settings().light_theme.as_deref(), Some("Paper"));
        assert_eq!(reopened.settings().dark_theme.as_deref(), Some("Dracula"));
        assert_eq!(reopened.settings().window_geometry, Some(WindowGeometry { x: 10.0, y: 20.0, width: 900.0, height: 700.0 }));
        assert_eq!(reopened.settings().chat_layout, ChatLayout::Text);
        assert_eq!(reopened.settings().closing_while_connected, ClosingWhileConnected::KeepRunning);
        assert!(!reopened.settings().show_tray_icon);
    }

    #[test]
    fn the_switch_of_older_versions_becomes_a_choice() {
        let read = |text: &str| toml::from_str::<Settings>(text).unwrap().closing_while_connected;
        assert_eq!(read("confirm_quit_while_connected = true"), ClosingWhileConnected::Ask);
        assert_eq!(read("confirm_quit_while_connected = false"), ClosingWhileConnected::Quit);
        assert_eq!(read("closing_while_connected = \"KeepRunning\""), ClosingWhileConnected::KeepRunning);
        assert_eq!(read(""), ClosingWhileConnected::Ask);
    }

    /// Bugfix: `self_mute`/`self_deaf` follow the same setter/persist pattern as every other field here.
    #[test]
    fn self_mute_and_self_deaf_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_self_mute(true);
        store.set_self_deaf(true);

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().self_mute);
        assert!(reopened.settings().self_deaf);
    }

    /// STEP 8: `favorites`/`use_keychain_for_servers` follow the exact same setter/persist pattern as
    /// `use_keychain_for_identities` just above them.
    #[test]
    fn favorites_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let favorite = crate::servers::Favorite {
            id: "test-id".to_string(),
            name: "Home".to_string(),
            host: "h.example".to_string(),
            port: 64738,
            username: "me".to_string(),
            password: crate::servers::SavedSecret::None,
            url: None,
            identity_path: None,
            tokens: crate::servers::SavedSecret::None,
        };

        let mut store = SettingsStore::at(path.clone());
        store
            .change_and_save(|settings| {
                settings.favorites = vec![favorite.clone()];
                settings.use_keychain_for_servers = true;
            })
            .unwrap();

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.settings().favorites, vec![favorite]);
        assert!(reopened.settings().use_keychain_for_servers);
    }

    /// STEP 7.7: `use_keychain_for_identities` follows the same setter/persist pattern as
    /// `audio_wizard_shown` just above it.
    #[test]
    fn use_keychain_for_identities_persists_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.change_and_save(|settings| settings.use_keychain_for_identities = true).unwrap();

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().use_keychain_for_identities);
        assert!(reopened.had_existing_config());
    }

    /// The whole point of [`SettingsStore::had_existing_config`]: opening a path with nothing there at
    /// all (never written to) must report "no prior config" — the genuine-first-run case that gates
    /// `main.rs`'s forced audio setup wizard.
    #[test]
    fn had_existing_config_is_false_for_a_path_never_written_to() {
        let dir = TestDir::new();
        let store = SettingsStore::at(dir.0.join("settings.toml"));
        assert!(!store.had_existing_config());
    }

    /// Once *anything* has been persisted (even just the default values, via any setter), a freshly
    /// reopened store at the same path must report "yes, there was a prior config" — this is the signal
    /// that must flip once the wizard's own completion writes `audio_wizard_shown = true`, so it's never
    /// shown again on a later run.
    #[test]
    fn had_existing_config_is_true_once_a_file_has_been_saved() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        assert!(!store.had_existing_config());
        store.set_show_talking_ui(false); // writes the file even though the value itself is unchanged

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.had_existing_config());
    }

    /// STEP 7.6 hotfix: a corrupt/unparseable-but-*present* file must NOT report "no prior config" —
    /// see `had_existing_config`'s own doc for the real, live-tested crash this used to cause (a schema
    /// change failing to parse silently re-armed the forced first-run wizard on every later launch,
    /// opening a second window during startup). `settings()` still degrades to `Settings::default()`
    /// either way (the corrupt content itself is still unusable) — only "was there a file at all" changed.
    #[test]
    fn had_existing_config_is_true_for_a_present_but_corrupt_file() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "not valid toml {{{").unwrap();

        let store = SettingsStore::at(path);
        assert!(store.had_existing_config(), "a present file, even an unparseable one, is not a genuine first run");
        assert_eq!(store.settings(), &Settings::default(), "corrupt content itself still degrades to defaults");
    }

    /// STEP 9: a corrupt file must be backed up, not just silently discarded — the original path is
    /// gone (freeing it up for the next `save()` to write a fresh default file there) and the exact
    /// corrupt bytes now live at `settings.toml.bck` instead of vanishing with no trace.
    #[test]
    fn a_corrupt_file_is_renamed_to_a_bck_backup() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "not valid toml {{{").unwrap();

        SettingsStore::at(path.clone());

        assert!(!path.exists(), "the corrupt file should have been moved, not left in place");
        let backup_path = dir.0.join("settings.toml.bck");
        assert!(backup_path.exists());
        assert_eq!(std::fs::read_to_string(backup_path).unwrap(), "not valid toml {{{");
    }

    /// STEP 9: only the most recent corruption is kept — a second corrupt file overwrites the first
    /// backup rather than accumulating a history (explicit user decision, see `SettingsStore::from_read`'s
    /// doc).
    #[test]
    fn a_second_corruption_overwrites_the_previous_backup() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        let backup_path = dir.0.join("settings.toml.bck");

        std::fs::write(&path, "first corruption {{{").unwrap();
        SettingsStore::at(path.clone());
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "first corruption {{{");

        std::fs::write(&path, "second corruption {{{").unwrap();
        SettingsStore::at(path.clone());
        assert_eq!(std::fs::read_to_string(&backup_path).unwrap(), "second corruption {{{");
    }

    /// A settings file that's simply missing (the genuine first-run case) must never trigger any
    /// backup — there's nothing corrupt to back up.
    #[test]
    fn no_backup_is_created_for_a_missing_file() {
        let dir = TestDir::new();
        SettingsStore::at(dir.0.join("settings.toml"));
        assert!(!dir.0.join("settings.toml.bck").exists());
    }

    /// A pre-STEP-7.2 file that predates `audio_wizard_shown` entirely (same container-level
    /// `#[serde(default)]` scenario as `a_step_7_era_file_with_only_show_talking_ui_still_loads`) must
    /// still report `had_existing_config() == true` — this is the case the original client's own
    /// `configVersion` field-presence check would have conflated with a genuine first run (see
    /// `had_existing_config`'s doc), which this port deliberately avoids.
    #[test]
    fn had_existing_config_is_true_for_a_file_that_predates_audio_wizard_shown() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "show_talking_ui = true\n").unwrap();

        let store = SettingsStore::at(path);
        assert!(store.had_existing_config());
        assert!(!store.settings().audio_wizard_shown);
    }

    /// CLAUDE.md rule / review M8: `Settings` derives `Debug` and embeds the favorites list, so its
    /// output must not contain a plaintext saved password.
    #[test]
    fn settings_debug_output_redacts_saved_passwords() {
        let favorite = crate::servers::Favorite {
            id: "id".into(),
            name: "name".into(),
            host: "example.org".into(),
            port: 64738,
            username: "user".into(),
            password: crate::servers::SavedSecret::Plaintext("hunter2-very-secret".into()),
            url: None,
            identity_path: None,
            tokens: crate::servers::SavedSecret::None,
        };
        let settings = Settings { favorites: vec![favorite], ..Default::default() };
        let output = format!("{settings:?}");
        assert!(!output.contains("hunter2-very-secret"));
        assert!(output.contains("<redacted>"));
    }

    /// Review AR-06: `settings.toml` can hold plaintext server passwords, so it is written owner-only
    /// in a directory created owner-only.
    #[cfg(unix)]
    #[test]
    fn the_settings_file_is_written_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        let mut store = SettingsStore::at(path.clone());
        store.set_show_talking_ui(true);
        store.save_now().unwrap();
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::metadata(&dir.0).unwrap().permissions().mode() & 0o777, 0o700);
    }

    /// `set_audio_wizard_shown` follows the same persist pattern as every other setter.
    #[test]
    fn audio_wizard_shown_persists_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_audio_wizard_shown(true);

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().audio_wizard_shown);
        assert!(reopened.had_existing_config());
    }

    #[test]
    fn opening_a_missing_file_falls_back_to_defaults() {
        let dir = TestDir::new();
        let store = SettingsStore::at(dir.0.join("settings.toml"));
        assert!(!store.settings().show_talking_ui);
    }

    #[test]
    fn opening_a_corrupt_file_falls_back_to_defaults() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "not valid toml {{{").unwrap();

        let store = SettingsStore::at(path);
        assert!(!store.settings().show_talking_ui);
    }

    #[test]
    fn setting_a_value_persists_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_show_talking_ui(true);

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().show_talking_ui);
    }

    #[test]
    fn saving_creates_missing_parent_directories() {
        let dir = TestDir::new();
        let path = dir.0.join("nested").join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_show_talking_ui(true);
        store.save_now().unwrap();

        assert!(path.exists());
    }

    /// STEP 7.1's new setters follow the exact same save pattern as
    /// `set_show_talking_ui` — one representative check per field is enough, they all funnel through
    /// the same private `save`.
    #[test]
    fn step_7_1_setters_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.bind_shortcut(ShortcutAction::PushToTalk, KeyCombo::bare("f9"));
        store.set_audio_backend(Some("Alsa".to_string()));
        store.set_input_device(Some("USB Microphone".to_string()));
        store.set_output_device(None);
        store.set_capture_channels(CaptureChannels::Stereo);
        store.set_active_identity_path(Some(PathBuf::from("/tmp/identity-123.p12")));
        store.set_voice_options(VoiceOptions {
            aec_enabled: false,
            jitter_buffer_margin_ms: 20,
            quality_preset: crate::net::QualityPreset::Custom,
            custom_bitrate_bps: 24_000,
            custom_frame_duration_ms: 60,
            low_delay_mode: false,
            ..Default::default()
        });

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.settings().shortcuts.get(&ShortcutAction::PushToTalk), Some(&KeyCombo::bare("f9")));
        // STEP 7.4: `audio_backend` persists through its own dedicated setter, same pattern as
        // `input_device`/`output_device` just above it.
        assert_eq!(reopened.settings().audio_backend.as_deref(), Some("Alsa"));
        assert_eq!(reopened.settings().input_device.as_deref(), Some("USB Microphone"));
        assert_eq!(reopened.settings().output_device, None);
        // STEP 7.5: `capture_channels` persists through its own dedicated setter, same "device/stream-
        // level" category as `audio_backend`/`input_device`/`output_device`.
        assert_eq!(reopened.settings().capture_channels, CaptureChannels::Stereo);
        assert_eq!(reopened.settings().active_identity_path, Some(PathBuf::from("/tmp/identity-123.p12")));
        assert!(!reopened.settings().voice_options.aec_enabled);
        // STEP 7.2: `jitter_buffer_margin_ms` persists through `voice_options` like every other DSP
        // knob on this page — no dedicated setter, same as `aec_enabled`/`noise`/`agc_max_gain_db`.
        assert_eq!(reopened.settings().voice_options.jitter_buffer_margin_ms, 20);
        // STEP 7.3: same "no dedicated setter" pattern for the quality/latency fields.
        assert_eq!(reopened.settings().voice_options.quality_preset, crate::net::QualityPreset::Custom);
        assert_eq!(reopened.settings().voice_options.custom_bitrate_bps, 24_000);
        assert_eq!(reopened.settings().voice_options.custom_frame_duration_ms, 60);
        assert!(!reopened.settings().voice_options.low_delay_mode);
    }

    /// STEP 7.2: `loopback_options` follows the same setter/persist pattern as `voice_options` above,
    /// just via its own dedicated setter (not folded into `voice_options` — see `Settings::
    /// loopback_options`'s doc).
    #[test]
    fn loopback_options_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_loopback_options(LoopbackOptions { enabled: true, packet_loss: 0.25, max_delay_ms: 150 });

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.settings().loopback_options, LoopbackOptions { enabled: false, packet_loss: 0.25, max_delay_ms: 150 }, "the test itself is off again");

        // Older versions saved the switch too.
        let path = dir.0.join("older.toml");
        std::fs::write(&path, "[loopback_options]\nenabled = true\npacket_loss = 0.25\nmax_delay_ms = 150\n").unwrap();
        assert_eq!(SettingsStore::at(path).settings().loopback_options, reopened.settings().loopback_options);
    }

    /// The crux of the container-level `#[serde(default)]` choice (see `Settings`'s own doc): a
    /// STEP-7-era file on disk with only the one field that existed back then must still load cleanly,
    /// with every field added since then falling back to `Settings::default()` — not a parse error.
    #[test]
    fn a_step_7_era_file_with_only_show_talking_ui_still_loads() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "show_talking_ui = true\n").unwrap();

        let store = SettingsStore::at(path);
        assert!(store.settings().show_talking_ui);
        assert_eq!(store.settings().shortcuts.get(&ShortcutAction::PushToTalk), Some(&KeyCombo::bare(DEFAULT_PTT_KEY)));
        assert_eq!(store.settings().active_identity_path, None);
    }

    /// WP-R02 part 2: a file written before `force_tcp`/`udp_broken_servers` existed loads with Force TCP
    /// off and no remembered server; both fields then round-trip through a fresh store.
    #[test]
    fn settings_default_without_the_new_fields() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "show_talking_ui = true\nself_mute = true\n").unwrap();

        let mut store = SettingsStore::at(path.clone());
        assert!(store.settings().self_mute, "the old fields still load");
        assert!(!store.settings().force_tcp);
        assert!(store.settings().udp_broken_servers.is_empty());

        store.set_force_tcp(true);
        assert!(store.apply_udp_memory("voice.example.org:64738", Some(true)));
        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().force_tcp);
        assert!(reopened.udp_known_broken("voice.example.org", 64738));
        assert!(!reopened.udp_known_broken("voice.example.org", 64739), "the key includes the port");
    }

    /// WP-R02 part 2: `Some(true)` marks the server, `Some(false)` clears the mark, `None` changes
    /// nothing, and only a real change is reported (and saved).
    #[test]
    fn remember_marks_and_unmarks_the_server() {
        let mut servers = BTreeSet::new();
        assert!(!apply_udp_memory_update(&mut servers, "h:1", None));
        assert!(servers.is_empty());
        assert!(apply_udp_memory_update(&mut servers, "h:1", Some(true)));
        assert!(!apply_udp_memory_update(&mut servers, "h:1", Some(true)), "already marked");
        assert!(!apply_udp_memory_update(&mut servers, "h:1", None));
        assert!(servers.contains("h:1"));
        assert!(apply_udp_memory_update(&mut servers, "h:1", Some(false)));
        assert!(servers.is_empty());
        assert!(!apply_udp_memory_update(&mut servers, "h:1", Some(false)), "nothing to clear");
    }

    /// STEP 9: a modifier combo (not just a bare key) must persist and reload exactly through the
    /// unified `shortcuts` map, not just the bare-key zero-modifier case already covered by
    /// `step_7_1_setters_persist_across_a_fresh_store`.
    #[test]
    fn a_modifier_combo_persists_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let combo = KeyCombo { key: "f8".to_string(), modifiers: gpui::Modifiers { control: true, shift: true, ..Default::default() } };
        let mut store = SettingsStore::at(path.clone());
        store.bind_shortcut(ShortcutAction::PushToTalk, combo.clone());

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.settings().shortcuts.get(&ShortcutAction::PushToTalk), Some(&combo));
    }

    #[test]
    fn a_target_key_keeps_its_id_while_it_does_the_same() {
        use crate::state::{ChannelChoice, TargetAction};
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        std::fs::create_dir_all(&dir.0).unwrap();
        std::fs::write(&path, "[[target_keys]]\naction = { join = \"root\" }\n[target_keys.combo]\nkey = \"f7\"\n").unwrap();
        let mut store = SettingsStore::at(path.clone());
        let id = store.settings().target_keys[0].id.clone();
        assert!(!id.is_empty() && store.has_unsaved_changes(), "one from before STEP 12 gets an id, for good");
        store.save_now().unwrap();
        assert_eq!(SettingsStore::at(path).settings().target_keys[0].id, id);

        store.save_target_key(Some(0), TargetKey::new(KeyCombo::bare("f6"), TargetAction::Join(ChannelChoice::Root)));
        assert_eq!(store.settings().target_keys[0].id, id);
        store.save_target_key(Some(0), TargetKey::new(KeyCombo::bare("f6"), TargetAction::Listen(ChannelChoice::Root)));
        assert_ne!(store.settings().target_keys[0].id, id, "the desktop would keep the old text");
    }

    /// STEP 9: `unbind_shortcut` removes the entry entirely rather than leaving a stale/empty one
    /// behind — matches `set_local_user_prefs`'s "absence, not a placeholder" convention.
    #[test]
    fn a_key_has_one_owner_among_both_lists() {
        use crate::state::{ChannelChoice, SavedUser, ShoutTarget, SpeechTarget, TargetAction};
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        let mut store = SettingsStore::at(path.clone());
        let key = |combo: &str, action| TargetKey::new(KeyCombo::bare(combo), action);
        let staff = ChannelChoice::Saved { server: "here:64738".into(), id: 2, name: "Staff".into() };
        let anna = SavedUser { cert_hash: "abc".into(), name: "Anna".into() };
        store.bind_shortcut(ShortcutAction::MuteSelf, KeyCombo::bare("m"));
        store.save_target_key(None, key("m", TargetAction::Speak(SpeechTarget::Users(vec![anna]))));
        assert!(!store.settings().shortcuts.contains_key(&ShortcutAction::MuteSelf));
        assert_eq!(store.key_owner(&KeyCombo::bare("m")), Some(KeyOwner::Target(0)));

        let shout = ShoutTarget { linked: true, below: false, group: Some("admin".into()), channel: staff.clone() };
        store.save_target_key(None, key("m", TargetAction::Speak(SpeechTarget::Channel(shout))));
        assert_eq!(store.key_owner(&KeyCombo::bare("m")), Some(KeyOwner::Target(1)));
        assert_eq!(store.settings().target_keys[0].combo, KeyCombo::default());
        assert_eq!(store.key_owner(&KeyCombo::default()), None, "no key is nobody's");

        // Its own key is no conflict.
        store.save_target_key(Some(1), key("m", TargetAction::Listen(staff)));
        store.save_target_key(None, key("j", TargetAction::Join(ChannelChoice::Mine)));
        store.save_target_key(None, key("s", TargetAction::Speak(SpeechTarget::Selected)));
        store.remove_target_key(2);
        let saved = store.settings().target_keys.clone();
        assert_eq!(saved.iter().map(|key| key.combo.key.as_str()).collect::<Vec<_>>(), ["", "m", "s"]);
        store.save_now().unwrap();
        assert_eq!(SettingsStore::at(path).settings().target_keys, saved);
    }

    #[test]
    fn unbinding_a_shortcut_removes_it_and_persists() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.bind_shortcut(ShortcutAction::MuteSelf, KeyCombo::bare("m"));
        store.unbind_shortcut(ShortcutAction::MuteSelf);

        assert!(!store.settings().shortcuts.contains_key(&ShortcutAction::MuteSelf));
        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(!reopened.settings().shortcuts.contains_key(&ShortcutAction::MuteSelf));
    }

    /// STEP 8.1: `local_user_prefs` follows the same setter/persist pattern as `favorites`, keyed by
    /// certificate hash rather than index.
    #[test]
    fn local_user_prefs_persist_across_a_fresh_store() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let prefs = LocalUserPrefs { local_mute: true, nickname: Some("buddy".to_string()), ..Default::default() };
        let mut store = SettingsStore::at(path.clone());
        store.set_local_user_prefs("abc123", prefs.clone());

        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert_eq!(reopened.local_user_prefs("abc123"), prefs);
    }

    #[test]
    fn a_friend_is_remembered_with_the_name_they_had() {
        let friend = LocalUserPrefs { friend_name: Some("bob".to_string()), ..Default::default() };
        assert!(friend.is_friend());
        assert_eq!(friend.other_name("bob"), None);
        assert_eq!(friend.other_name("robert"), Some(OtherName::AddedAs("bob")));
        let named = LocalUserPrefs { nickname: Some("Bobby".to_string()), ..friend };
        assert_eq!(named.other_name("robert"), Some(OtherName::Nickname("Bobby")));

        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        let mut store = SettingsStore::at(path.clone());
        store.set_local_user_prefs("abc123", named.clone());
        store.save_now().unwrap();
        assert_eq!(SettingsStore::at(path).local_user_prefs("abc123"), named);
    }

    /// A hash never explicitly set reads back as an all-default `LocalUserPrefs`, not an error/panic.
    #[test]
    fn local_user_prefs_defaults_for_an_unknown_hash() {
        let store = SettingsStore::at(TestDir::new().0.join("settings.toml"));
        assert_eq!(store.local_user_prefs("never-set"), LocalUserPrefs::default());
    }

    /// `local_volume`'s meaningful default is unity gain (`1.0`), not `f32`'s own zero — see
    /// `LocalUserPrefs`'s manual `impl Default` doc for why this can't just be `#[derive(Default)]`.
    #[test]
    fn local_user_prefs_default_volume_is_unity_gain_not_silence() {
        assert_eq!(LocalUserPrefs::default().local_volume, 1.0);
    }

    /// Setting a hash back to all-default prefs removes its entry rather than persisting a no-op row —
    /// see `SettingsStore::set_local_user_prefs`'s doc for why.
    #[test]
    fn resetting_local_user_prefs_to_default_removes_the_entry() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");

        let mut store = SettingsStore::at(path.clone());
        store.set_local_user_prefs("abc123", LocalUserPrefs { local_mute: true, ..Default::default() });
        store.set_local_user_prefs("abc123", LocalUserPrefs::default());

        assert!(store.settings().local_user_prefs.is_empty());
        store.save_now().unwrap();
        let reopened = SettingsStore::at(path);
        assert!(reopened.settings().local_user_prefs.is_empty());
    }

    #[test]
    fn a_file_that_is_not_text_is_moved_aside() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        let damaged = b"theme_name = \"Dr\xffcula\"\n";
        std::fs::write(&path, damaged).unwrap();

        let mut store = SettingsStore::at(path.clone());
        assert!(matches!(store.load_problem(), Some(LoadProblem::MovedAside { .. })));
        store.set_self_mute(true);
        store.save_now().unwrap();

        assert_eq!(std::fs::read(backup_path(&path)).unwrap(), damaged);
        assert!(SettingsStore::at(path).settings().self_mute);
    }

    /// The error is given and not provoked, because permissions do not stop every user.
    #[test]
    fn a_file_that_cannot_be_read_is_never_replaced() {
        let dir = TestDir::new();
        std::fs::create_dir_all(&dir.0).unwrap();
        let path = dir.0.join("settings.toml");
        std::fs::write(&path, "self_deaf = true\n").unwrap();

        let mut store = SettingsStore::from_read(Err(io::ErrorKind::PermissionDenied.into()), path.clone());
        assert!(store.had_existing_config());
        assert!(store.load_problem().unwrap().to_string().contains("Changes are not saved"));
        store.set_self_mute(true);
        assert!(store.settings().self_mute, "it works until the program ends");
        assert!(store.save_now().is_err());
        assert!(store.change_and_save(|settings| settings.use_keychain_for_servers = true).is_err());

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "self_deaf = true\n");
        assert!(!backup_path(&path).exists());
    }

    #[test]
    fn a_damaged_file_that_cannot_be_moved_is_never_replaced() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        // A folder with something in it in the place of the backup.
        std::fs::create_dir_all(backup_path(&path).join("something")).unwrap();
        std::fs::write(&path, "not valid toml {{{").unwrap();

        let mut store = SettingsStore::at(path.clone());
        assert!(matches!(store.load_problem(), Some(LoadProblem::InPlace { .. })));
        store.set_self_mute(true);
        assert!(store.save_now().is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not valid toml {{{");
    }

    #[test]
    fn a_change_that_cannot_be_saved_is_taken_back() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("something"), "").unwrap();
        let mut store = SettingsStore::from_read(Err(io::ErrorKind::NotFound.into()), path.clone());

        assert!(store.change_and_save(|settings| settings.self_mute = true).is_err());
        assert!(!store.settings().self_mute);

        std::fs::remove_dir_all(&path).unwrap();
        store.change_and_save(|settings| settings.self_mute = true).unwrap();
        assert!(SettingsStore::at(path).settings().self_mute);
    }

    #[test]
    fn an_overtaken_write_does_not_bring_old_settings_back() {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        let mut store = SettingsStore::at(path.clone());
        store.set_output_volume(0.5);
        let (file, revision, waiting) = (store.file.clone(), store.revision, store.settings.clone());
        store.set_output_volume(0.7);
        store.save_now().unwrap();

        file.write(revision, &waiting).unwrap();

        assert_eq!(SettingsStore::at(path).settings().output_volume, 0.7);
    }

    fn saved_volume(path: &Path) -> Option<f32> {
        let text = std::fs::read_to_string(path).ok()?;
        Some(toml::from_str::<Settings>(&text).unwrap().output_volume)
    }

    #[gpui::test]
    fn many_changes_are_saved_once_shortly_after(cx: &mut gpui::TestAppContext) {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        cx.update(|cx| SettingsStore::at(path.clone()).install(cx));
        let set = |volume: f32, cx: &mut gpui::TestAppContext| cx.update(|cx| cx.global_mut::<SettingsStore>().set_output_volume(volume));

        for step in 1..=5 {
            set(step as f32 / 10.0, cx);
            cx.run_until_parked();
            assert_eq!(saved_volume(&path), None, "not at each step");
        }
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(saved_volume(&path), Some(0.5));

        set(0.8, cx);
        cx.run_until_parked();
        cx.executor().advance_clock(SAVE_DELAY);
        cx.run_until_parked();
        assert_eq!(saved_volume(&path), Some(0.8), "it goes on after the first save");
    }

    #[gpui::test]
    fn a_change_just_before_closing_is_saved(cx: &mut gpui::TestAppContext) {
        let dir = TestDir::new();
        let path = dir.0.join("settings.toml");
        cx.update(|cx| {
            SettingsStore::at(path.clone()).install(cx);
            cx.global_mut::<SettingsStore>().set_output_volume(0.3);
        });
        cx.update(|cx| cx.shutdown());
        assert_eq!(saved_volume(&path), Some(0.3));
    }

    #[test]
    fn moved_identities_are_followed_by_the_active_one_and_the_servers() {
        let moved = crate::identity::MigratedIdentity { old_path: "/i/identity-1.p12".into(), new_path: "/i/identity-1.cert".into() };
        let favorite = |identity: &str| crate::servers::Favorite {
            id: identity.to_string(),
            name: "Home".to_string(),
            host: "h.example".to_string(),
            port: 64738,
            username: "me".to_string(),
            password: crate::servers::SavedSecret::None,
            url: None,
            identity_path: Some(identity.into()),
            tokens: crate::servers::SavedSecret::None,
        };
        let mut settings = Settings {
            active_identity_path: Some(moved.old_path.clone()),
            favorites: vec![favorite("/i/identity-1.p12"), favorite("/i/identity-2.p12")],
            ..Default::default()
        };
        settings.identities_moved(std::slice::from_ref(&moved));
        assert_eq!(settings.active_identity_path, Some(moved.new_path.clone()));
        assert_eq!(settings.favorites[0].identity_path, Some(moved.new_path));
        assert_eq!(settings.favorites[1].identity_path, Some("/i/identity-2.p12".into()));
    }

    /// Settings with a theme that could not be written, and what was to be written.
    fn change_not_written(dir: &TestDir) -> (SettingsStore, PathBuf, PendingSave) {
        let path = dir.0.join("settings.toml");
        let mut store = SettingsStore::at(path.clone());
        std::fs::create_dir_all(path.join("something")).unwrap();
        let save = store.change(|settings| settings.theme_name = Some("Matrix".into()));
        assert!(store.pending_save().write().is_err());
        (store, path, save)
    }

    #[test]
    fn a_change_that_was_taken_back_does_not_reach_the_file_later() {
        let dir = TestDir::new();
        let (mut store, path, late) = change_not_written(&dir);
        let changed = late.revision();
        let without = store.take_back(changed, |settings| settings.theme_name = None).unwrap();
        assert!(without.write_without(changed).is_ok(), "the file does not have it");

        std::fs::remove_dir_all(&path).unwrap();
        late.write().unwrap();
        assert!(!path.exists());
        assert_eq!(store.settings().theme_name, None);
        store.save_now().unwrap();
        assert_eq!(SettingsStore::at(path).settings().theme_name, None);
    }

    #[test]
    fn a_change_that_a_later_save_wrote_stays() {
        let dir = TestDir::new();
        let (mut store, path, save) = change_not_written(&dir);
        std::fs::remove_dir_all(&path).unwrap();
        store.save_now().unwrap();
        assert!(store.take_back(save.revision(), |settings| settings.theme_name = None).is_none());
        assert_eq!(store.settings().theme_name.as_deref(), Some("Matrix"));
    }

    #[test]
    fn it_is_known_when_the_file_may_still_have_a_change() {
        let dir = TestDir::new();
        let (mut store, path, late) = change_not_written(&dir);
        let changed = late.revision();
        let without = store.take_back(changed, |settings| settings.theme_name = None).unwrap();
        // A write that had begun before succeeds, and then the file cannot be written again.
        std::fs::remove_dir_all(&path).unwrap();
        late.write().unwrap();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir_all(path.join("something")).unwrap();
        assert!(without.write_without(changed).is_err());
    }
}
