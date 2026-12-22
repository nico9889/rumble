# WP-R18: an icon in the system tray (STEP 10.2)

**Status: done**, see `STEP_10.2_tray_icon.md`. Accepted (owner, 2026-12-22): D-1 **2** (also closing into the background, since the owner uses GNOME and the Flatpak), D-2 **2**
(`tray-icon`, because the other systems come anyway), D-3 and D-4 as recommended.

Put off to this point in `WP-R15` (D-4) and `WP-R17` (D-6). The result is a small icon that shows whether one is muted, deafened or
talking, with a menu for the most used commands, without going to the window.

**Sources.** Read on 2026-12-22. Upstream `master`: `widgets/TrayIcon.cpp`, `MainWindow.cpp` (`closeEvent`), `Settings.h`,
`LookConfig.ui`. gpui 0.3.0 and its Linux part. The crates `ksni` 0.3.9 and `tray-icon` 0.28.0. GNOME Shell `main`:
`status/backgroundApps.js`. The interface `org.freedesktop.portal.Background`. In rumble: `main.rs`, `ui/main_window.rs`,
`event_loop.rs`, `ui/roster.rs`, `ui/talking_ui.rs`. Nothing was tried live yet.

## 1. How it is today

- rumble has no such icon. Closing the main window ends it, after a question while connected ("Disconnect and quit?").
- Upstream has the icon on each system. A click hides or shows the window, the menu has show or hide, mute, deafen, Talking UI and quit,
  and the picture follows one's own state. Closing can also minimize: always, or only while connected.

## 2. Limits of the platform

- **GNOME**, the default of Fedora, shows no such icons without the extension "AppIndicator and KStatusNotifierItem Support". KDE and most
  others show them. rumble can find out whether somebody shows them.
- **Hiding the window:** gpui has no way on Linux. A window can be minimized, or closed for good. `App::hide` does nothing useful there.
- **Bringing it back on Wayland:** a program needs a token from the desktop. `ksni` receives it with the click, gpui 0.3.0 has no way to
  take it. The desktop may then only mark the window as asking for attention, as after a click on a notification.
- **Push to talk works only while a window of rumble has the keyboard.** So with the window minimized one talks by voice activation or
  continuously. Only global shortcuts, a later piece of work, change that.
- **GNOME's own way:** its quick settings list the Flatpaks that run without a window ("Background Apps"), with a line of text from the
  program. A click there starts the program again, so rumble would have to notice that it is already running. See D-1, 2.
- **Flatpak:** one more permission, to speak to `org.kde.StatusNotifierWatcher`.

## 3. What the user sees

- **The icon:** the headset of rumble on its blue tile; yellow while talking, grey while not connected, a crossed out microphone for muted
  and a crossed out headset for deafened (by oneself or by the server). The channel and the server when the pointer rests on it.
- **A click** closes the window into the background, or brings it back. **The menu:** "Show rumble" or "Hide rumble", "Mute", "Deafen",
  "Talking UI", "Disconnect", "Quit". Mute, Deafen and Talking UI have a tick.
- **In the background** rumble has no window at all: the others close with the main one and the Talking UI comes back with it. The chat, the
  message being written and the connection go on. GNOME lists it among its "Background Apps" with the channel and the server.
- **Starting rumble again** brings back the one that runs. `--multiple` starts another, as upstream has it.
- **Settings, page Appearance:** a switch "Show an icon in the system tray", on at first. Where the desktop shows none, the text
  below says so instead of leaving one to wonder.
- **Closing the window while connected:** "Ask", "Keep running" or "Quit" (D-3). "Minimize" of D-3 became "Keep running" with D-1, 2; it
  still minimizes where nothing could bring the window back. "Quit" in the menu asks too, if closing does.

## 4. How it is built

- **librumble and librumble-bot: nothing.**
- `ui/background.rs`: the main window as a guest of what it shows. `RumbleWindow` with the chat and the tree lives as long as rumble and moves
  from one window to the next. rumble ends when told to, no longer with the last window.
- `tray.rs`: what the icon shows, a pure function of one's state, and its commands. No type of the crate leaves this module.
- `desktop/linux.rs`: the name `me.nico9889.rumble` on the session bus with `org.freedesktop.Application` behind it, the Background portal,
  and whether anybody shows icons. `zbus` for it became a direct dependency (approved by the owner on 2026-12-22); it was in the
  program already.
- Muting goes through `RosterView::toggle_self_mute` and `toggle_self_deaf`, so sounds and settings stay as they are.
- No desktop that shows icons, no session bus, or an error: one line in the log, and rumble goes on without.

## 5. Checks

- Tests: state to picture and menu; each command; nothing sent without a change; older settings files; closing in each of its ways.
- Live, here: a small program that plays the desktop's part, in and outside of the Flatpak: the icon appears, its commands work, it comes
  back when the desktop restarts.
- **For the owner, on Fedora:** with the GNOME extension, or on KDE: icon, menu, and whether a click brings the window forward.

## 6. Decisions

**D-1. How far.**
1. **(recommended)** The icon with its menu, and minimizing. Small, and of use on every desktop that shows such icons. Global shortcuts
   come next: on GNOME they are worth more than the icon, because they make push to talk work from other programs.
2. Also closing the window while rumble goes on, listed among GNOME's "Background Apps". On GNOME it needs no extension, but it works
   only in the Flatpak. Much larger: the chat and its history must live without a window, rumble must run only once, and all other
   windows must close and return. Without global shortcuts nobody could push to talk in that state.
3. Nothing now: global shortcuts first, the icon afterwards.

**D-2. The new dependency.**
1. **(recommended)** `ksni` (Unlicense), for Linux only. It adds one crate, since rumble already has all it needs. Windows and macOS get
   theirs with their packages, when they can be tried.
2. `tray-icon` (MIT or Apache-2.0), for all three systems at once. On Linux it can use `ksni` too. It adds more crates, and its Windows
   and macOS parts cannot be tried here.

**D-3. Closing the window while connected.** Today a switch, "Confirm before quitting while connected".
1. **(recommended)** A choice of three in its place: "Ask", "Minimize", "Quit". The question gets a third button, "Minimize". The
   present switch becomes "Ask" or "Quit" by itself. It is of use without the icon too.
2. As today: a question, or quitting.
3. As upstream: also a choice for when one is not connected, five in all.

**D-4. Talking in the icon.**
1. **(recommended)** It shows when one is talking, as upstream does at first, without a switch of its own.
2. The same, with a switch, as upstream.
3. Only muted and deafened, which change rarely.

## 7. Not included

The icon blinking for messages (desktop notifications do that), starting hidden or with the system, Windows and macOS, global shortcuts.
