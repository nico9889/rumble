# WP-R19: global shortcuts (STEP 12)

**Status: done**, see `STEP_12_global_shortcuts.md`. The owner chose the recommended option of all five decisions (section 6) on 2026-12-23.
D-4 turned out not to work with GNOME, so its second option was built; the log says why.

Shortcuts that work while another program has the keyboard, push to talk above all. Since STEP 10.2 rumble can go on without a window, and
there nobody can push to talk.

**Sources.** Read on 2026-12-22. The interface `org.freedesktop.portal.GlobalShortcuts` (version 2). GNOME, `main` unless said otherwise:
`xdg-desktop-portal-gnome` (`globalshortcuts.c`, also 47 to 50), `gnome-control-center` (`global-shortcuts-provider/`, `keyboard-shortcuts.c`),
`gnome-shell` (`shellDBus.js`), `mutter` (`keybindings.c`). KDE: `xdg-desktop-portal-kde` (`globalshortcuts.cpp`). Upstream `master`:
`GlobalShortcut.cpp`, `GlobalShortcut_unix.cpp`, `GlobalShortcutTypes.h`. The crates `ashpd` 0.13.13 and `global-hotkey` 0.11.0. In rumble:
`ui/main_window.rs`, `state/shortcuts.rs`, `ui/settings.rs`, `desktop/linux.rs`. Nothing was tried live yet.

## 1. How it is today

- Eleven actions can have a key, and so can any number of whispers, shouts, channels to listen to and to join. All need the main window
  in front.
- Upstream reads the keyboard itself on Linux, through X11 or `/dev/input`. Wayland does not allow the first, a Flatpak not the second.

## 2. What the desktop offers

On Wayland the desktop owns the keys. A program hands in a list of actions, each with a wish for a key; the desktop shows it to the
user, who accepts or changes the keys. From then on the desktop reports when a key goes down and when it comes up. This is what push to
talk needs. It works in the Flatpak without a further permission.

- **GNOME** has it since version 48, KDE and Hyprland too. The GTK and wlroots portals do not, so not every small desktop.
- **GNOME asks once.** After "Add" it stays silent at later starts, and asks again only when the list has something new. After a
  refusal it remembers nothing and would ask at each start.
- **Afterwards the keys belong to GNOME.** A key changed in rumble has no effect there. It is changed in GNOME's settings, on the
  page of the app rumble. A button for that page works on KDE; GNOME does not have it up to version 50.
- **Allowed keys:** F8 and the like alone; letters, digits and the space bar only with Ctrl, Alt or Super. No mouse buttons, and not Ctrl
  or another modifier alone. Upstream allows both.
- The key reaches rumble only, not the program in front.

**Two traps on GNOME, found in its sources:**

- While a key is held, GNOME reports "down" again and again, as in typing. Taken literally, "Mute" would flicker. rumble counts only the
  first until "up".
- **With a combination such as Ctrl+F8, letting go of Ctrl first seems to lose the "up".** The microphone would stay open until the key is
  pressed and let go of again. rumble cannot notice that. Therefore: the settings advise a single key for push to talk, and warn if the desktop reports
  one with a modifier. To be confirmed on a real GNOME.

## 3. What the user sees

- **Settings, page Shortcuts:** a switch at the top, "Use shortcuts in other programs". Turning it on brings the desktop's dialog with the
  actions of D-1 and the present keys as wishes.
- Refused or closed: the switch goes back to off, with a line that says why. Where the desktop has no such interface, the switch is
  disabled and says so.
- Each action with a key from the desktop shows that key (D-3), and a text says where to change it. On KDE a button opens the page.
- The question before closing the window says "push-to-talk needs the window" only while that is still true.
- Below the toolbar, "Hold F8 to talk" names the key that counts.

## 4. How it is built

- **librumble and librumble-bot: nothing.** It concerns the desktop, not the protocol.
- **`desktop/linux/shortcuts.rs`** (new): the session with the portal. It takes the list of actions and reports "down", "up", "keys changed"
  and "ended". No type of the portal leaves the module. `desktop/other.rs` says that there is none.
- **`state/global_shortcuts.rs`** (new): names of the actions for the desktop, the translation of rumble's keys into wishes, and which presses
  count. Pure functions with tests.
- **`ui/main_window.rs`**: carrying out an action no longer needs a window. What is held through the desktop is kept apart from what is held
  in the window, so that changing windows or closing into the background does not cut one off.
- **Safety:** if the session with the desktop ends, everything held through it is let go of. An action that the desktop has a key for
  ignores rumble's own key, so nothing fires twice.
- The keys of whispers and channels get a number in the settings, so that the desktop knows them again after a restart.

## 5. Checks

- Tests: translation of keys; repeated "down"; "up" without "down"; the end of the session while talking; focus lost while a global key is held;
  each action without a window; older settings files.
- Live, here: the small program that plays the desktop gets this interface too, in and outside of the Flatpak: accept, refuse, change
  a key, end the session, restart.
- **For the owner, on Fedora:** GNOME's dialog; push to talk while another program is in front and without the window; Ctrl+F8 with Ctrl let go of first.

`beautiful-rust:rust-review` of the diff, STEP log, one Flatpak.

**Not included:** mouse buttons and modifiers alone (the desktops do not offer them); upstream's other actions, which rumble does not have as
shortcuts yet; X11 desktops without the portal.

## 6. Decisions

**D-1. Which actions work in other programs.**
1. **(recommended)** All that make sense without looking at rumble: push to talk, push to mute, mute, deafen, volume up and down, Talking UI,
   transmit mode, disconnect, and the keys for whispering, shouting, listening and joining. "Open Settings" and "Clear chat log" stay
   in the window. The desktop asks once for all; a whisper key added later makes it ask for that one.
2. Only push to talk, push to mute, mute and deafen. A shorter dialog, but no whispering from a game.
3. Only those that have a key in rumble at that moment. The shortest dialog, but it comes back with each key one adds.

**D-2. How it is turned on.**
1. **(recommended)** Off at first, with the switch in the settings. The question before closing the window mentions it while push to talk would not
   work in the background. Nobody meets a dialog of the desktop unasked.
2. On at first: the desktop's dialog appears at the first connection. Found by everybody, but it interrupts at the worst moment.

**D-3. Two places for one key.** GNOME ignores later changes made in rumble.
1. **(recommended)** One key per action: if the desktop has one, it counts everywhere, and the settings of rumble show it without letting one change it there.
   Actions without a key from the desktop keep rumble's own, in the window.
2. Both side by side: rumble's key in the window, the desktop's key everywhere. More freedom, but two different keys for the same action are easy
   to forget.

**D-4. The way to the portal.**
1. **(recommended)** `ashpd` (MIT) as a direct dependency, in the version that gpui already brings along. No new crate in the program, only one more part of it
   turned on. It takes care of the handshake that each request to a portal needs.
2. By hand with `zbus`, which rumble already uses. No new line in the list of dependencies, but more code of our own to maintain.

**D-5. Windows, macOS and X11.** With the tray icon one crate served all systems. Here none does: `global-hotkey` (MIT or Apache-2.0) has Windows,
macOS and X11, but not Wayland.
1. **(recommended)** Wayland now, behind a boundary that the others fit into; `global-hotkey` together with the Windows and macOS packages, when it can
   be tried there.
2. Both now. The Windows and macOS part would be written without ever having run.
