# WP-R09: listening and volume (wave 6, STEP 9.22)

**Status: accepted** (owner, 2026-12-22): D-1, D-2, D-4 and D-5 as recommended; D-3 as recommended but with a better icon than an
ear, to be shown to the owner before the second build. First build done, log in `STEP_9.22_listening_and_volume.md`.

Wave 6 of `WP-R04-parity-waves.md`: master output volume, push to mute, quieter others while someone talks, Ctrl and wheel on
a user, listened channels in the tree with their volume. The server's bandwidth limit, found missing in STEP 9.21, is
proposed as an addition (D-4).

**Sources.** Upstream `master` read on 2026-12-22: `mumble/AudioOutput.cpp`, `AudioOutput.ui`, `AudioInput.cpp`,
`MainWindow.cpp`, `UserModel.cpp`, `ListenerVolumeSlider.cpp`, `VolumeSliderWidgetAction.cpp`, `PulseAudio.cpp`,
`WASAPI.cpp`, `Settings.h`, `MumbleProtocol.cpp`, `MumbleUDP.proto`, `murmur/Messages.cpp`, `murmur/Server.cpp`. Nothing was
tried live yet.

## 1. How it works today

- **Volume of a listened channel.** The client tells the server (`listening_volume_adjustment`). Since 1.5 the server
  writes the volume into each voice packet and **the receiving client must apply it**. librumble reads the field and drops
  it, so a volume set with the official client has no effect in rumble. Before 1.5 the client applies its own value.
- **Who remembers.** The server keeps the listened channels and their volume for registered users only. Everyone else loses
  them with the connection.
- **"Quieter others" is three things upstream:**
  - *A priority speaker talks:* all the other voices go down by 18 dB, always. rumble shows and sets the priority
    speaker, but lowers nobody, so today the status has no audible effect.
  - *Listened channels:* quieter by a chosen amount, always or while someone in one's own channel talks. Off by default.
  - *Other applications* (music, games): lowered while oneself or others talk. Only on Windows and with PulseAudio, through
    the system's own interfaces.
- **Bandwidth.** The server counts each voice packet and drops what exceeds its limit. Upstream lowers the bitrate and
  lengthens the packets to stay under it, and says so. rumble does not.

## 2. What the user sees

- **Output volume.** A slider from 0 to 200% in the Audio Devices settings, applied while it moves. It covers voices and
  rumble's own sounds, as upstream. Two new shortcuts, "Volume up" and "Volume down", change it by 10%.
- **Push to mute.** A new shortcut: the microphone is silent while the key is held, in every transmit mode. The line under the
  toolbar says so. The others do not see it as a mute. It is released if the window loses the focus, so nobody stays muted
  without knowing.
- **Ctrl and wheel** over a user changes their volume by 5%, from 0 to 200%, like the "Volume…" dialog. It acts on the user
  under the pointer; upstream acts on the selected one, which is easy to get wrong. On macOS the key is Command.
- **A volume that is not 100%** is shown on the user's row, with an icon and the percentage. Today nothing shows it.
- **Priority speaker.** While one talks, the others are quieter, as upstream. A switch in the Voice settings, off by
  default as upstream, also lowers the others while one is the priority speaker and talks oneself.
- **Listened channels.** See D-3 for the tree. Their menu has "Volume…" and "Stop listening". A setting makes them quieter
  while someone in one's own channel talks, off by default.
- **After an automatic reconnection** the listened channels and their volume come back, as the last channel does. For
  registered users the server already does it.

**Known limit.** Shortcuts, push to mute included, work only while the rumble window is in front, as push to talk today.
Global shortcuts are not placed in a wave yet.

## 3. How it is built

**In librumble first, as WP-L11.** The voice events (`VoiceEvent`, `DecodedVoice`, `RawVoiceEvent`, `RawVoiceEventRef`) get
`volume_adjustment: f32`: 1.0 when the packet has none, as upstream. The value comes from the network: one that is not a
finite, non-negative number counts as 1.0. The enums are exhaustive on purpose, so this breaks every `match`, and two of
them lose `Eq`. Allocations per packet stay at zero.

**librumble-bot follows in the same piece of work, as WP-B10:** its received frames carry the same field. `near` pins the
bot's version, so nothing changes for it until it moves the pin; its main session is told.

**In rumble.**
- **One gain per speaker and block**, computed in one pure function: the user's volume, the packet's adjustment, the
  priority speaker, the listened channel. The mixer keeps receiving a map, now filled with the result. No allocation is
  added to the audio path.
- **No clicks.** A gain that changes goes to its new value across one 20 ms block instead of jumping.
- **The output volume** is applied before the clamp and before the echo canceller's reference, which must hear what the
  loudspeaker plays. `sound::SoundEngine` takes the same value.
- **The network task** learns who is a priority speaker, and who is in one's own channel, from the messages it already
  passes on. Session ids are reused, so the entry of a user who leaves is dropped, as for the volume.
- **The volume of a listened channel** is sent to the server when the dialog is confirmed. The value shown is the one the
  server sends back. Servers from 1.4 to before 1.5 only keep the number, so there rumble applies it.
- **The tree.** `RowKind` gets a third kind, a listener with its session and channel, because the same user can be in the
  tree several times. Keyboard, selection and accessible names follow.
- **Bandwidth** (D-4). A pure function takes the chosen quality and the limit and gives bitrate and packet length, with
  upstream's steps. The limit can change while connected. The user's setting is not touched.

No new dependency.

## 4. Tasks

**First build: volume**

1. Output volume: setting, slider, shortcuts, mixer, own sounds.
2. The gain function, with the priority speaker and the smooth change.
3. Ctrl and wheel, and the volume on the row.
4. Push to mute.
5. The server's bandwidth limit, if D-4 is accepted.

**Second build: listening**

6. librumble WP-L11, librumble-bot WP-B10, near told, pin moved here.
7. The packet's adjustment in the gain; own value with servers before 1.5.
8. Listened channels in the tree, menu, volume, setting to make them quieter.
9. Listened channels again after a reconnection.

Each build: `beautiful-rust:rust-review` of the diff, a live check against the official server (a priority speaker, a
listened channel with its volume, a low bandwidth limit), STEP log, release build.

**Checked by the owner on a real server:** how the volumes sound with several people talking. In the cloud there is no
sound card, so levels are measured in tests and not heard.

## 5. Not included

- A volume for each kind of sound of rumble, and choosing one's own sounds: wave 11.
- A shortcut that listens to a channel while held, which upstream has: with whispering and its targets, wave 10.
- Upstream's shortcuts for the attenuation of listened channels. The setting is enough.

## 6. Decisions for the owner

**D-1. Lowering other applications (music, games) while someone talks.**
1. **(recommended)** Not now, written down in `MISSING_FEATURES.md`. The audio library that rumble uses cannot touch other
   applications: each system needs its own code, and Linux also a new dependency. Fedora's desktop can already lower or
   mute an application by hand.
2. In this wave, for Linux only, through the PulseAudio interface that PipeWire also offers. I would propose the
   dependency first. If rumble crashes, the other applications could stay quiet.

**D-2. Where the output volume is.**
1. **(recommended)** In the Audio Devices settings, plus the two shortcuts, as upstream. It is set once and seldom touched.
2. Also in the main window, with a slider that opens from a new button in the toolbar. Quicker, one more button in a
   narrow bar.

**D-3. Listened channels in the tree.**
1. **(recommended)** As upstream: under a listened channel there is a row with an ear icon (another icon, owner) and the name of who listens,
   also for the others. One sees who can hear a channel, and one's own row has the menu with the volume.
2. Only an ear icon on the row of the channels one listens to, with the volume in the channel's menu. The tree stays
   shorter, but it does not show which others are listening.

**D-4. The server's bandwidth limit.**
1. **(recommended)** In this wave, first build. Quality goes down only as much as the server requires, and a line in the chat
   log says so. It is small and concerns the same code.
2. Another time. Nothing changes with most servers, whose limit is far above what rumble uses.

**D-5. How many builds.**
1. **(recommended)** Two, as in section 4: first the volumes, then listening, which also touches librumble and the bot.
2. One with everything.
