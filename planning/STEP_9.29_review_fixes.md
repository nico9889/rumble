# STEP 9.29: corrections from the BeautifulRust review

All 28 findings of `reviews/2026-12_beautifulrust_review.md`, planned and logged in `WP-R16-review-fixes.md`. Done on 2026-12-22.

## What there is now

- **The chat** keeps the last 1000 messages, 64 MiB of image files and 256 MiB of decoded images, and draws only what is in view.
- **The tree and the settings pages** stay fast on servers with a thousand channels.
- **The Keychain** never stops the windows. While rumble waits for it, a server shows "Connecting…" with "Cancel", and the
  settings say what is being moved.
- **Settings that cannot be read** are reported in the chat at start instead of being replaced in silence, and a failed "Save image" is
  shown.
- **The first start** shows the audio wizard, then the server list. Before, the list covered the wizard.
- Muting stops the microphone at once; a held key does not stay on when a dialog opens.

## How

- `net/`: `start.rs`, `command.rs`, `event.rs`, `command_loop.rs`, `connect.rs`, `server_trust.rs` and `connection/`, where
  `RunningConnection` has a method for each thing that can happen to a connection.
- `event_loop.rs`: what an event of the network changes in the interface. `ui/main_window.rs`: the main window and its closing question.
  `main.rs` only starts things.
- `keychain.rs`: requests run away from the interface, one at a time, in the order asked.
- librumble and librumble-bot: nothing. No new dependency.

## Left as it is

- `NetEvent` still carries types of `mumble_proto`.
- A hostile server could still make rumble hold about 2 GB while the interface does not draw.
- GIFs stay on their first frame in the chat, as before. A damaged GIF is not shown.
- After "Cancel", an open question of the system's Keychain keeps later Keychain requests waiting until it is answered.
- An image removed from the message box stays decoded until rumble closes.
- Quitting while a server is being edited can leave an unused entry in the Keychain.

## Checks

- 1016 tests; clippy with only the known `enum_variant_names`.
- On the official server 1.5.517: chat, images, scrolling and selection; the Voice page; a real GNOME Keyring stopped in the middle of a
  request. Two rumbles in a call, one sending a tone: it arrives without a gap over UDP and with Force TCP mode, which sends no UDP at
  all. The server stopped and started again: rumble connects by itself. The closing question, and the first start.
- Not checked: a real desktop (Fedora, Wayland), loudspeakers and echo, Windows and macOS, a screen reader.
