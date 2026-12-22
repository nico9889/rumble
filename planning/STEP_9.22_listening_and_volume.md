# STEP 9.22: Listening and volume (WP-R09)

Status: first build done on 2026-12-22, second one to do. Wave 6 of `WP-R04-parity-waves.md`.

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

**Left for the second build:** a whisper should not be lowered by a priority speaker. The context of a voice packet reaches
the jitter buffer together with its volume there.
