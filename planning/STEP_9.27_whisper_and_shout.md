# STEP 9.27: whisper and shout

Wave 10 of `WP-R04-parity-waves.md`, planned in `WP-R14-whisper-and-shout.md`. Done on 2026-12-22.

## What there is now

- **Keys for users and channels**, in the Shortcuts settings under "Users and channels", and in the menus of users
  ("Whisper key…") and channels ("Shout key…"): whisper to users, shout to a channel, whisper or shout to whatever is selected,
  listen to a channel, join a channel.
- While a whisper or shout key is held, the voice goes to its target in every transmit mode, and the line under the toolbar says
  whom it reaches. If it reaches nobody, nothing is sent, not even to the user's own channel. Mute wins.
- Whoever whispers or shouts has an icon in the tree and in the Talking UI, which now shows them from other channels too.
- "Whispers only from friends" in the Voice settings, off by default.
- One key has one use, among these and the other shortcuts. The dialog says whose key is being taken.

**Repaired on the way:** after the start, no shortcut worked until the first click in the window, push to talk included, because
nothing had the keyboard focus. The same happened when what had the focus went away.

## How

- `state/target_keys.rs`: the keys, and `Reach`, which finds the sessions and channels of the present server for them. It runs again
  whenever the roster, the permissions or the selection change while a key is held.
- `net/voice_targets.rs`: the numbers from 1 to 30 of the protocol. `net/voice.rs`: `Destination`. A change of destination ends the
  speech with a last packet to the old one, so the end of a whisper cannot reach the channel.
- A connection made again while a key is held begins silent, until the key's audience is known again.
- `ui/target_key_dialog.rs`: the dialog. `RumbleWindow::idle_focus` in `main.rs`: the focus when nothing else has it.
- librumble and librumble-bot: nothing.

## Different from the plan

- The settings group is called "Users and channels", because it also holds the keys to listen and join. The file with the
  targets is `state/target_keys.rs` for the same reason.
- The texts for a key without effect are "This key reaches nobody" and "Not allowed to whisper": longer ones did not fit in the row.
- A whisper that "Whispers only from friends" leaves out is silent, but its icon still shows, as with "Mute for me".

## Checks

- 892 tests; clippy with only the known `enum_variant_names`.
- On the official server 1.5.517, with a simulated microphone and three scripted users who report what they hear: speech, a whisper
  to the selected user, a shout to a channel, to a channel with its sub-channels, and to a group, each heard by the right ones and
  marked as the right kind; a whisper with continuous transmission, ended with its own last packet before speech went on; the
  SuperUser, who may not whisper; whispers and shouts received; listening and joining by key; the dialog and a key already in use.
- Not checked: a whisper with a real person, "Whispers only from friends" and a channel without the permission on a real server (unit
  tests only), server 1.6, Fedora and Wayland, a screen reader.
