# STEP 10.2: an icon in the system tray, and rumble in the background

The second part of STEP 10, planned in `WP-R18-tray-icon.md`, which says what the user sees and how it is built.
Built and tried here on 2026-12-22; not yet tried on a real GNOME or KDE.

## Found on the way

- **`tray-icon` without its default features.** They bring GTK 3 for Linux. With `ksni` it speaks to the desktop itself.
- **`zbus` with `async-io`, never with `tokio`.** Cargo joins the features of all users of a crate, and `tokio` would make the portals and the
  accessibility part of gpui look for a tokio runtime that they do not run in.
- **Views survive a window, text fields do not.** A field of `gpui-component` belongs to the window it was made in, so the message box
  makes a new one and takes the text along; the search above the tree closes.
- `gpui` asks the active window to carry out an action. The menu of the tray calls the functions behind the actions instead: with the
  Talking UI in front, its own window would be asked to close itself while in use.
- Enter in the question before closing presses "Cancel": `gpui-component` gives the focus to the first button of a dialog. Left as it is.
- The status for GNOME's list is taken from Flatpaks only. The portal lists no other programs.

## Limits

- GNOME shows icons in its top bar only with the extension "AppIndicator and KStatusNotifierItem Support". The background works without it.
- On Wayland gpui cannot take the token that a click hands over, so the desktop may only mark a window that is open already, instead of
  bringing it in front. A window that opens again is new and not affected.
- Push to talk works in the background only with a key from the desktop (STEP 12). Otherwise the question before closing says so.
- Windows and macOS: the icon is written for them too, but not tried. On macOS rumble can be started several times; for Windows see
  `STEP_10.3_windows.md`.
