# STEP 9.17: local preferences that show and work

First report of wave 2 of `WP-R04-parity-waves.md` (owner, 2026-12-21): a user muted with "Mute for me" looks like any other.

## What changed

- **Icons on the user's row**, in the roster and the Talking UI: `ear-off` for "Mute for me", `message-square-off` for
  "Ignore messages". They come after the server's mute and deafen icon, whose symbols mean a state everyone sees. In the
  roster they have a tooltip, and the row's accessible name says the same.
- **"Ignore messages" works.** The preference was saved since STEP 8.1 and never read. The user's messages are now dropped
  as they arrive, without a sound, as upstream does. Messages already in the log stay.
- **"Nickname…" works.** It was saved and never shown either. The nickname appears in a muted colour beside the real name.
  Upstream does the same by default, in brackets. The chat keeps the real name, as upstream.
- Changing one of these preferences repaints the row at once.

## Checks

- 667 tests pass. Clippy reports only the known `enum_variant_names`.
- Live, under Xvfb against the official server 1.5.517, with a scripted user who writes every two seconds: both icons, the
  nickname, and no new message after "Ignore messages".
- Not checked live: the Talking UI, the tooltips, Wayland.
