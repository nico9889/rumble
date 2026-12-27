# STEP 10.3: Windows

**Status: it starts.** The owner tried a build of 2026-12-27 (commit `37ab850`) on Windows; nothing beyond the start was tried yet.

## Builds: only on request

`scripts/build-windows.sh` builds a zip for Windows (x86_64) on Linux, with MinGW-w64, and Wine for Microsoft's shader compiler. Its header says what it
needs. There is no automatic build: compiling is expensive and Windows has a low priority (owner, 2026-12-27).

The code did not have to change. The same build passed the 1049 tests of that commit under Wine 9. The window does not open there, since Wine 9 lacks
parts of DirectWrite.

## Open

Not tried on Windows: sound, the tray icon, notifications, stored passwords, the way back from the background.

Known from the code:

| What | Where |
| --- | --- |
| A console opens beside the window. Without it, the log and the output of `--help` and `--version` need another place. | `main.rs` |
| The program has no icon: that needs a build script, perhaps a dependency. | |
| rumble can be started several times. | `desktop/other.rs`, `claim` |
| No global shortcuts: push to talk only works while the window is in front. | `desktop/other.rs`, `serve_shortcuts` |
| Only the tray icon brings the window back from the background. | `desktop/other.rs`, `is_reachable` |
| The program is not signed, so SmartScreen may warn. | |
| Files with secrets have the permissions of the user's profile, not their own (decided in STEP 9.4). | `secure_fs.rs` |
