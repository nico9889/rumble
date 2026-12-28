# STEP 15: positional audio

Planned in `WP-R27-positional-audio.md`. librumble's part is WP-L16: positions of received voice, `VoiceSession::set_position`. There is no new
dependency.

## What there is

- **The page "Positional audio"** in the settings: one switch, off at first; whether a game is found; headphones or loudspeakers; five sound profiles
  with a voice to try them; the distances and the volume of distant voices.
- **A mark** beside one's own name in the tree while the server gets the position. Its tooltip names the game.
- **In the Flatpak** without the permission for shared memory, the page shows the command that gives it.
- `cargo run --example link_writer` plays a game, to try all of this without one (Linux).

## How it works

- `game_link/` is one thread that looks for a game once a second and reads it 50 times a second. It understands the blocks of Linux and of Windows
  games on both systems. The only unsafe code is in `game_link/windows.rs`. Whatever is in the block is untrusted, and so are the positions of others.
- `audio/position.rs` says where a voice is from the listener, and how loud. `audio/head.rs` has the filters: 64 values and a delay for each ear, mixed from
  the four measured directions around the wanted one. `JitterBuffer::render_into` applies them, across one block when something changes. It does not
  allocate after the first voice, and never waits for the settings or the game.
- `net/connection/voice_link.rs` puts the position into the voice packets and tells the server about the game, every half second if it changed. The bytes of the
  context are those of the official client, also for odd texts (`game_link/link_contexts.txt`, made with Qt), because the server compares them.
- "Try it" (`audio/demo.rs`) plays on the output device chosen in rumble, also without a server and during a call.

## Limits worth knowing

- A game that gives no context: its player hears nobody from a place, and the position is not sent. The server would otherwise show it to everybody without a game.
- A recording has the voices as they came, without the places.
- Windows games under Proton are not found: their shared memory is not visible outside (D-3).
- rumble leaves its block behind on Linux, as many games look for it only when they start. A game that has ended is recognized because the block does not change.
- macOS has no reader yet.

## Checked

- Tests: directions, distances and odd numbers, every profile (near and far ear, delay, front and back), both layouts, contexts against Qt, a game that comes and
  goes, a connection that sends positions and hears that the game ended, bandwidth with a position.
- Live on 2026-12-28 with mumble-server 1.5.517 under Xvfb and scripted clients that send tones, levels measured at the output. A voice 5 m to the left:
  4668 left, 2141 right; 5 m to the right: 928 and 4045; 50 m in front: 1135 and 1179; somebody in another game: 5975 on both sides. The same with the layout
  of Windows, with loudspeakers, with distant voices at 0%, and switched off while the game runs.
- `game_link` built for Windows, under Wine with a small program that writes. **Found there:** rumble closed the memory between two searches, so a game
  that looks only once could miss it. The whole program passes `cargo check` for Windows.
- The reminder of the Flatpak, with a pretended `/.flatpak-info`.
- **Not tried:** a real game, real headphones and ears, the installed Flatpak, rumble itself on Windows.
