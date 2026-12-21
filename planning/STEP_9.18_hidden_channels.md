# STEP 9.18: hidden channels can be shown again

B4 of `WP-R04-parity-waves.md`: "Hide" removed a channel's row and its menu, so nothing could undo it before the next
connection. The owner chose a menu entry (2026-12-21) over always listing hidden channels dimmed, and over removing "Hide"
until the channel filter exists.

## What changed

- **"Show hidden channels" in the Server menu**, with a check mark. While it is on, hidden channels are listed dimmed, with
  an `eye-off` icon and tooltip, and their accessible name says "hidden".
- **"Hide" in the channel menu shows its state**, so choosing it again unhides the channel.
- The menu entry keeps its state across connections, but not across restarts. The hidden channels themselves are still
  forgotten at each connection.

## Checks

- 668 tests pass. Clippy reports only the known `enum_variant_names`.
- Live, under Xvfb against the official server 1.5.517: hide, show hidden, unhide, turn the entry off.
- Not checked: Wayland, the native menu bar of macOS.
