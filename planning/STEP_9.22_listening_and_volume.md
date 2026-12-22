# STEP 9.22: Listening and volume (WP-R09)

Status: both builds done on 2026-12-22. Wave 6 of `WP-R04-parity-waves.md`.

## First build

- **Levels** (`audio::levels`). `VoiceLevels` holds what decides how loud each voice plays: muted for me, volume, priority
  speakers. It replaces the two maps that the mixer took. A gain that changes gets to its new value across one block.
- **Output volume**, 0 to 200%, in the Audio Devices settings: applied while the slider moves, saved when it stops. It
  covers voices, the loopback test and rumble's own sounds. It is one shared atomic value (`OutputVolume`), because three
  threads use it and a command for each step of a slider would be waste. It comes before the echo canceller's reference.
- **New shortcuts**, without a default key: "Push-to-mute", "Volume up", "Volume down". The last two show the new volume in a
  notification.
- **Held keys.** The window remembers which `Hold` shortcuts are engaged. They end when their key is let go of, whatever the
  modifiers, and when the window loses the focus. Both used to leave push-to-talk engaged.
- **Priority speaker.** While one talks, the others play 18 dB lower. "Lower the others while I talk" in the Voice settings
  does the same for the local user, off by default.
- **Ctrl and wheel** (Command on macOS) over a user in the roster changes their volume by 5%. A volume that is not 100% is
  shown on the row and in the Talking UI, and read by screen readers.
- **The server's bandwidth limit** (`VoiceOptions::within_bandwidth`), with upstream's steps. The setting keeps what the user
  chose. One log line says so, and again only when the limit or the bitrate changes. The server information shows what is
  really sent.
- **Quality applies at once**, packet length included. It used to wait for the next connection.

**Checked live** with the official server 1.5: a limit of 30 kbit/s gives 22 kbit/s and the log line; wheel, shortcuts,
push-to-mute, the end of a held key with Ctrl let go of first and with another window in front, the slider and its value
after a shortcut.

**Not checked:** how anything sounds (no sound card here; the levels are measured in tests), the wheel on Wayland, macOS and
Windows.

## Library

librumble moved to `ca290f8` (WP-L11: the volume adjustment of received audio). librumble-bot follows it since WP-B10.

## Second build

- **Listeners in the tree.** Under a listened channel there is a row for everyone who listens to it, before the users who are
  there, as upstream. It has a headphones icon (owner, 2026-12-22, instead of an ear) and a muted name. `RowKind::Listener`
  holds the session and the channel, because one user can have several such rows.
  - One's own row has "Volume…" and "Stop listening"; the others' rows have the menu of the user.
  - When a selected listener stops listening, the selection moves to the channel.
- **Volume of a listened channel**, 5 to 200%. The server keeps it and sends it with the voices; the tree shows the value
  the server confirms. The server reads 0 as "unchanged", hence the 5%.
- **What a packet says** (`PacketLevel`): why the voice is heard (speech, whisper, listened channel) and the volume the server
  asks for, limited to 200%. The latest packet of a speaker counts for the whole stream.
- **A whisper is no longer lowered** by a priority speaker, as upstream.
- **"Lower listened channels while mine talks"** in the Voice settings, off by default: 18 dB lower while anybody is heard
  without listening. Voices that a priority speaker lowers already are not lowered twice; upstream multiplies the two.
- **After an automatic reconnection** rumble listens again to the same channels with the same volume, if they still have the
  same name. What the server remembers by itself, for registered users, wins.

**Differs from the plan:** with servers before Mumble 1.5, "Volume…" is not offered. Those servers know no such volume, and
rumble cannot talk there anyway. The amount of the lowering is fixed, not chosen.

**Checked live** with the official server 1.5: rows of oneself and of another user, menu, volume, stopping, and the return of
channel and volume after a restart of the server that had forgotten them.

**Not checked:** how it sounds. The levels are measured in tests, from the packet to the mixed block.
