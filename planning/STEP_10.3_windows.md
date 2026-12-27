# STEP 10.3: Windows

**Status: it starts.** The owner tried a build of 2026-12-27 (commit `37ab850`) on Windows; nothing beyond the start was tried yet.

## Builds: only on request

`scripts/build-windows.sh` builds a zip for Windows (x86_64) on Linux, with MinGW-w64, and Wine for Microsoft's shader compiler. Its header says what it
needs. There is no automatic build: compiling is expensive and Windows has a low priority (owner, 2026-12-27).

The tests run under Wine 9 too, with a stand-in for `icuuc.dll`. The window does not open there, since Wine 9 lacks parts of DirectWrite.

## What Windows has of its own (owner, 2026-12-27)

- **No console.** `main.rs` asks for a program with windows. Started from a terminal, it writes the log, `--help` and `--version` there
  (`desktop::use_console`). Closing that terminal ends rumble. There is no log file: a log can name servers and users. To make one, start
  `rumble.exe *> rumble.log` in PowerShell.
- **Icon.** `packaging/windows/rumble.ico` is drawn from the icon for Linux, in nine sizes. The build script puts it into the program as resource 1,
  which gpui takes for the window as well. A build with plain `cargo build` has none.
- **One rumble** (`desktop/windows.rs`). An event with a name in the user session tells whether one runs. A second start sets it and ends; the first one
  shows its window, also from the background. `--multiple` starts another one.
- **Shortcuts in other programs** (`desktop/windows/shortcuts.rs`), with the crate `global-hotkey` (WP-R19 D-5). Windows asks the user nothing, so the
  keys are those of the Shortcuts settings and follow each change (`KeyOwner::Rumble`). While a field records a key, all of them are given back,
  or the field would not see it.

Limits of these shortcuts, which are hot keys of Windows:

- Other programs no longer get the key. That is why keys that type text are not offered.
- No modifier alone (such as the right Ctrl) and no mouse button. The original client reads all input for that; it would be a step of its own.
- A key that another program has registered is not available. The settings name the actions that it concerns.

## Open

Not tried on Windows: all of the above on a real screen, sound, the tray icon, notifications, stored passwords.

| What | Where |
| --- | --- |
| The program is not signed, so SmartScreen may warn. | |
| Files with secrets have the permissions of the user's profile, not their own (decided in STEP 9.4). | `secure_fs.rs` |
