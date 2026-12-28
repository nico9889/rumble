# WP-R27: positional audio (STEP 15)

**Status: done**, decided on 2026-12-28 (section 8). What was built, and where it differs from this plan: `STEP_15_positional_audio.md`.

While a game runs that supports it, each voice comes from where that player stands in the game: from the left or the right, and quieter with the
distance.

**Sources.** Read on 2026-12-28. Upstream `v1.5.857`: `plugins/link/`, `PluginManager.cpp`, `Plugin.cpp`, `AudioOutput.cpp`, `AudioOutputSpeech.cpp`,
`AudioInput.cpp`, `Settings.h`, and the server's `Messages.cpp`, `AudioReceiverBuffer.cpp`, `Server.cpp`. librumble `ea39d7f`. The Flathub manifests of
Mumble, Steam and Prism Launcher. In rumble: `audio/mixer.rs`, `audio/jitter.rs`, `net/voice.rs`, `net/connection/voice_link.rs`. `mumble.info`, the
Guild Wars 2 wiki and `modrinth.com` could not be opened from here; what is said about games comes from search results only.

## 1. Where positions come from

The plugins stay excluded, and so does reading the memory of games. What remains is **Mumble Link**: a small block of shared memory with a fixed layout
that the game, or a mod for it, fills in by itself. rumble only reads the block.

**What a user can expect.** Few games, but the ones that have it keep it through their updates, unlike upstream's plugins that read memory.

| Game | Needs | Where |
| --- | --- | --- |
| Guild Wars 2 | nothing | Windows, on Linux only through Proton |
| Black Mesa | nothing | Windows; on Linux not checked |
| Minecraft | a mod, for Fabric, listed for 1.21 and 26.1 | every system |
| Vintage Story, Valheim, Luanti, Arma 3 | a mod | depends on the mod |

Most of upstream's list of games is **not** in this: those are plugins that read memory. Many games also have voice chat with positions of their own now.
Everybody who wants to be heard from a place needs the same game with Link, and rumble or Mumble with the feature on.

**What works where**, tried here (Flatpak 1.14, Wine 9) unless said otherwise:

| rumble | Game | Result |
| --- | --- | --- |
| Windows | Windows | Works by design, as upstream. Not tried. |
| Linux, Flatpak as it is now | any | **Nothing.** The sandbox has a `/dev/shm` of its own. Neither `--share=ipc` nor `--device=all` changes that, and `--filesystem=/dev/shm` is refused. |
| Linux, Flatpak with `--device=shm` | native, outside a sandbox | Works |
| the same | Steam as a Flatpak | The game's block is in a subfolder (`/dev/shm/flatpak-<app>-…/`), which rumble can read. Tried with another app that has Steam's setting. |
| the same | Prism Launcher (Minecraft) as a Flatpak | Needs `--device=shm` for the launcher too, by a command or Flatseal: its manifest has no access to shared memory. |
| Linux | Windows game under Wine or Proton | **Not by itself:** Wine keeps the block in a deleted file of its own. **With a small helper it works,** see below. |

**The helper for Wine.** A Windows program of about ten lines, started in the same Wine prefix *before* the game, creates the block upon a file in
`/dev/shm`. The game finds it there and writes into it without knowing. Tried: a program that behaves like a game wrote, and Linux read the changing values at
once. Started *after* the game it does not work, unless it also copies all the time. The layout differs from that of Linux (5460 bytes instead of 10580,
because a character has two bytes), so rumble must know both. Proton's container shares `/dev/shm` with the system according to its documentation; not
tried with Proton itself or with a real game.

## 2. What upstream does

- Two switches, both off at first: "Positional audio" for hearing, "Link to game and transmit position" for sending. Hearing needs the second one too,
  because without it no plugin is asked.
- It looks for a game once a second. A block that has not changed for five seconds counts as lost.
- **Sending:** the position of the *character* goes with each voice packet (three numbers, metres). Every half second, if they changed, the server is told the
  *context* (which game, which server, which team, as the game says) and the *identity* (the name in the game, or what the game writes there).
- **The server** passes a position on only to users whose context is exactly the same, byte by byte; the others get the voice without it. It
  shows neither context nor identity to users. The programs of its administrators can read both.
- **Hearing:** from the place of the *camera*. The volume for each ear follows the direction, never below a quarter for the far ear. The far ear hears
  up to 0.43 ms later. Full volume up to 1 m, then falling to the "minimum volume" at 15 m, which is 0 at first: **who is farther than 15 m is silent**.
  "Bloom" makes near voices sound from both sides. With headphones only left and right count, in front and behind sound the same.
- A voice without a position plays as always. A stereo voice with a position is mixed to one channel first. With a mono device there is no effect.

**Traps found in its sources**
- The context that is sent is the game's name, a zero byte and the game's context, but the latter **ends at its first zero byte** and passes
  through a conversion of text, and the result is cut to its number of characters, not bytes. rumble has to produce the same bytes, or the two clients do
  not hear each other's positions. To be checked against the original code with contexts that are not text, as in Guild Wars 2.
- Two empty contexts count as the same. Upstream therefore sends positions to everybody in the channel if the game gives no context. **rumble will not
  send a position without a context.**
- The place (0, 0, 0) means "none". A player exactly there is moved by a hair.

**Its method is old, and known to be.** An open issue of a maintainer (mumble-voip/mumble#6597, October 2024) proposes what is modern today: HRTF, that is
filters measured at the ears of a head, which change the sound as head and ears do for each direction. In April 2026 the same maintainer wrote that it has no
priority at the moment; a draft of a contributor exists. Older requests (#1933, #2324) were closed in favor of it.

## 2a. A modern method, tried

The owner asked for something more modern than upstream's method (2026-12-28). A prototype outside the repository, Rust without any crate, compared both on the same
sound. The filters are those that OpenAL Soft carries: made from the SADIE II database of the University of York (subject D1), 1982 directions, 48 kHz, 64
values each, 382 KB, Apache-2.0.

| Noise from | Upstream, near and far ear | HRTF, near and far ear |
| --- | --- | --- |
| the right | 0 and -12 dB at every pitch | -2 and -7 dB for low notes, -2 and -28 dB above 4 kHz |
| in front | -4 dB at every pitch | -7 dB for low notes, -4 dB above 8 kHz |
| behind | the same as in front | -6 dB for low notes, **-14 dB above 8 kHz** |

- In front and behind differ, and above and below too. How well one hears it depends on one's own ears: the filters are those of one head, and some people keep
  confusing front and back. Moving the head or the camera helps.
- One voice that moves all the time costs 0.3 % of one processor core. The delay added is that of the sound around the head, about one millisecond.
- **Only for headphones.** From loudspeakers each ear hears both sides, and the filters only color the sound. There a plain shift between left and right is better.

**Ways to have it**

| | For | Against |
| --- | --- | --- |
| Own convolution (about 200 lines) with those filters | no dependency, no allocation, the same on every system, tried | the filters are a file of 382 KB in the program, to be named among the licenses |
| Crate `hrtf` 0.10 (MIT, pure Rust) | ready | brings `rubato`; works in blocks with a Fourier transform; its filters are a separate file from the IRCAM database, whose license is not clear |
| Steam Audio (`audionimbus`) | also rooms, walls, echoes | large C++ library, to be built for Flatpak and MinGW; what it adds needs the shape of the game's world, which Link does not have |
| OpenAL Soft | what upstream considers | C++, LGPL, a whole sound system beside `cpal` |

**Fitting it to the listener** (owner's question of 2026-12-28):

| | Own convolution | Crate `hrtf` |
| --- | --- | --- |
| Filters of another head | yes | yes, `HrirSphere` reads any file in its own format |
| Size of the head, that is the delay between the ears | yes: the delay is stored apart from the filter and can be scaled | no: the delay is part of the filter. Each filter could be changed before, by hand |
| Between two measured directions | delay and filter are mixed separately | two filters with different delays are mixed, which weakens some pitches |
| Loudspeakers | another method beside it | the same, the crate has none |
| Upkeep | ours | alive: 0.9 in August, 0.10 in November 2026, last change on 2026-12-19, after nearly three years without a release. One main author |

So: several heads to choose from by ear in "Try it" (the voice says where it is, one keeps the head with which it is right), and a slider for the size of the head.
The database has 18 people and two artificial heads; a selection of about five is enough, 0.4 MB each. **Take the files from Zenodo, version 2-2 (record 12092466)**:
Apache-2.0, checked in five of the people's files. Some older copies elsewhere, as on sofacoustics.org, still name a non-commercial license.
Nine heads compared: from behind, between 8 and 12 kHz, a voice is from 9 dB weaker to 3 dB louder than from in front, and the delay between the ears goes from 0.70 to
0.79 ms. So the choice matters. A file of one's own, measured or computed from photos, can be
allowed later in the format of OpenAL Soft, for which a converter exists. This makes the wrong impression rarer; nobody can promise it disappears.

Not taken up: echoes of a room (they make a voice seem farther outside the head, but harder to understand) and the change of pitch with speed.

## 3. What the user sees

- **Settings, new page "Positional audio":** the switch, off at first (D-4), and below it what is happening: "No game found", "Connected to Minecraft",
  or why it cannot work (no access to shared memory in the Flatpak, mono output). What is told to whom is said beside the switch.
- **"Listening with"**: headphones (at first) or loudspeakers, which chooses the method (section 2a, D-6).
- **Distances:** full volume up to, quietest from, and volume there, with upstream's limits and the values of D-7. "Bloom" only if upstream's method is taken.
- **"Try it"**, which needs no game, no server and no switch: a voice walks around the listener once, near and then far, with the present distances. This is how
  the effect can be heard and the distances chosen.
- While a game is connected, a small mark in the main window says that the position is being sent.
- Everything else sounds as before: voices without a position, whispers from another game, sounds of rumble.

## 4. How it is built

**librumble, WP-L16** (first, small):
- Received audio gets `position: Option<[f32; 3]>`, in the raw and in the decoded events. `None` unless there are exactly three finite numbers and not all are
  zero. No allocation.
- `VoiceSession::set_position(Option<[f32; 3]>)` for sending: it stays until changed and takes 14 bytes in each packet. The largest packet is then 1002 of
  1024 bytes.
- A new field in enums that are exhaustive on purpose: code that names every field has to be adapted. rumble's does not, the bot's is checked in WP-L16. The main
  session tells Near.
- Encoding uses a reused buffer, `alloc_free_voice.rs` gets both directions.

**rumble**

- `game_link/` (new):
  - `layout.rs`: from bytes to a `LinkFrame` (versions 1 and 2, both layouts). Pure and tested. **All content is untrusted:** lengths are limited, numbers
    that are not finite or absurdly large are refused, directions are normalized, text is cut at its end mark and invalid characters replaced.
  - `linux.rs`: **no unsafe code and no new dependency.** On Linux the block is a file, `/dev/shm/MumbleLink.<uid>`, that is read with ordinary reads, and
    rumble creates it as upstream does, since many mods only open an existing one. Only a regular file of the same user is accepted, links are not
    followed: others can write in that folder.
  - `windows.rs`: the only unsafe code, behind a type that can only copy the block out. The crate `windows` is there already; one more of its features.
  - macOS: "not available", until there is a package.
  - A thread of its own reads 50 times a second while the feature is on, and looks for a game once a second while there is none. Nobody reads while it
    is off. The network thread only takes the latest value and never waits for it.
- `audio/position.rs` (new): the listener, direction and distance as pure functions. `audio/head.rs` (new): the filters, read once from the embedded file, the
  one for a direction mixed from its neighbors, and the convolution. In `render_into` a speaker with a position goes through it instead of being added directly:
  mixed to one channel, a fixed memory of 136 samples, and each block goes over from the old direction to the new, so that nothing clicks. No allocation, no lock.
- For loudspeakers: a shift between the sides with constant power, and a little less volume behind.
- `net/`: position in the packets, context to the server when it changes, empty when the game ends or the feature is turned off, again after a
  reconnection. The bandwidth counts the 14 bytes.
- A mono device: distance without direction, which is more than upstream does.
- **With recording** (WP-R26): its tap comes before the position. Both change the loop in `render_into`; this one replaces the gain by two in one place.
  Recording is merged first if both are ready.

**A tool for tests:** `crates/rumble/examples/link_writer.rs` plays the game: it writes a block with a player who walks in a circle, with a context to
choose. With two rumbles on one server this tries everything but a real game.

## 5. Steps

1. WP-L16 in librumble.
2. `audio/position.rs`, `audio/head.rs` and the change in `render_into`, compared with the measurements of section 2a.
3. "Try it" and the settings page. From here on the owner can hear it.
4. `game_link/` for Linux and Windows, `link_writer`.
5. Sending, context, the state in the interface.
6. Flatpak (D-2), live checks, `beautiful-rust:rust-review`, log `STEP_15_positional_audio.md`, `PLAN.md`, `MISSING_FEATURES.md`, README, pull request.

**Checks.** Tests: broken and hostile blocks of every length, a block that stops changing, a game that starts, ends and starts again, moving voices without
clicks, a voice that loses its position, `alloc_count` around a tick. Live: a local server and scripted clients that send tones with positions, the volume of
each side measured at the output; same, different and empty context; turning off in the middle; a Flatpak with and without the permission; the Windows version
under Wine with `link_writer`.

## 6. Privacy

- Off: nothing is read, nothing is sent.
- On, with a game connected: users with the same context get the position with each word. The server gets it too, and the context, in which
  games write things like the address of the game server or the map.
- The name in the game goes to the server, as with upstream (D-5). Other users do not get it.
- A server can suggest positional audio to its users. rumble goes on ignoring that.

## 7. Risks

- **Little use:** few games, and all players need them. This is the main question, D-1.
- No real game can be tried here. Whether a certain mod works shows only when somebody plays.
- The units and axes are what the game says. One that does not use metres has wrong distances, with upstream too.
- The filters of another head do not suit everybody equally well (section 2a). Other sets could be offered later, the file format allows it.
- The block can be read while the game is writing it, so that a position is mixed from two moments. The next reading corrects it 20 ms later, and the ramps
  hide it. Upstream lives with the same.
- Upstream and rumble at the same time share the block. When upstream ends it removes it; rumble looks again each second.

## 8. Decisions

**The owner's answers, 2026-12-28:** D-1 option 1, D-2 option 2, D-3 option 1, D-4 option 1, D-5 option 2, D-6 option 1, D-7 option 1.
The page, `mockups/positional-audio.html`, was approved too: a page of its own, "Sound profile" for the choice of the head, no slider for its size. A
recorded voice demonstrates the profiles, not the text-to-speech of the system.

**D-1. Is it worth it.**
1. **(recommended)** Yes, through Mumble Link only. No dependency, almost no unsafe code, nothing runs while it is off. But it helps only with the few games
   and mods above.
2. Only the listening half: hear others from their place, never send one's own. The context has to be told to the server all the same, and
   two such users would hear nothing of each other. Little is saved.
3. No, or not now: this plan stays, and the README says that it is left out on purpose.

**D-2. The permission in the Flatpak.** `--device=shm` lets rumble see, and change, the shared memory of all programs of the same user, not only of games.
1. **(recommended)** In the package, as Mumble's own Flatpak on Flathub has it. It works at once. The access to X11 that rumble already has is a hole of
   similar size.
2. Not in the package. Who wants it runs one command, which the settings page shows
   (`flatpak override --user --device=shm me.nico9889.rumble`). The sandbox stays tighter for all others, but the feature seems broken at first.

**D-3. Windows games on Linux (Proton).** Guild Wars 2, the best known game with Link, is only there.
1. **(recommended)** First without. rumble learns both layouts, and the helper becomes a step of its own once the rest works, if somebody plays such a game.
2. The helper now too: a small `.exe` beside rumble, and a guide on how to start it before the game in Steam. Tried here only with Wine and a pretended game.
3. Never: only games for Linux, and Windows on Windows.

**D-4. One switch or two.**
1. **(recommended)** One: "Positional audio", off at first. Who turns it on hears the others from their place and is heard from one's own.
2. Two: hearing, and besides it "Send my position". One can hear without being located. The context goes to the server in both cases.

**D-5. The name in the game: decided on 2026-12-28, option 2** (parity with upstream). Upstream also tells the server the *identity*: the name of the character, in some games more. Other users never see it, and
positions work without it. Only programs of the server's administrators use it, for example to sort players into the channels of their teams.
1. rumble does not send it: the user gains nothing from it and tells more than needed. It can be added when a server needs it.
2. **(chosen)** It is sent, as upstream, and the settings page says so.

**D-6. The method.** Added after the owner's question of 2026-12-28; section 2a.
1. **(recommended)** HRTF with an own convolution for headphones, with a choice of heads and the size of the head, and a plain shift for loudspeakers. No
   dependency. Filters of SADIE II are added to the program.
2. The same through the crate `hrtf`: less code of our own, one more dependency with what it brings, and filters to be found with a clear license.
3. Upstream's method: the least work, and without front and back.

**D-7. Voices far away.** Upstream makes everybody silent beyond 15 m.
1. **(recommended)** At first they get quieter down to 20 % and stay audible, so that nobody seems to have vanished. Who wants real distances sets it to 0.
2. As upstream: silent beyond 15 m. More like the real world, but friends in another place of the game cannot be heard.

## 9. Not included

Plugins, reading the memory of games, surround sound with more than two channels, echoes of rooms, change of pitch with speed, a map of the players, walls, positions for whispers from
another game.
