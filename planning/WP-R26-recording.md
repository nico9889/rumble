# WP-R26: recording of conversations (STEP 13)

**Status: done**, see `STEP_13_recording.md`. The owner took the recommended option of every decision (2026-12-28).

One can record what is said, in one file or with a file for each person. The server and everybody on it are told, as with the official client.

**Sources.** Read on 2026-12-28. Upstream `v1.5.857`: `VoiceRecorder.cpp`, `VoiceRecorderDialog.cpp`, `AudioOutput.cpp` (`mix`), `AudioInput.cpp`,
`Audio.cpp` (`RecordUser`), `Messages.cpp`, `MainWindow.cpp`, `Settings.h`, and the server's `murmur/Messages.cpp`. librumble `ea39d7f`.
`xdg-desktop-portal` (`xdp-documents.c`). In rumble: `audio/jitter.rs`, `audio/mixer.rs`, `net/connection/voice_link.rs`, `net/voice.rs`,
`state/roster.rs`, `state/notices.rs`, `tray.rs`, `ui/main_window.rs`. Nothing was tried live yet.

## 1. How it is today

- rumble does not record, and does not show that others do. The sound `Recording.ogg` is there, unused.
- **librumble needs no change.** `UserState.recording` and `ServerConfig.recording_allowed` reach rumble already, which does not read them.
  `handshake.rs` names the first only to count memory. So there is no WP-L15.

## 2. What upstream does

- A window with start, stop and the time; "Downmix" (one file) or "Multichannel" (**a file for each user**, not one file with many channels);
  format, folder and a file name with `%user`, `%date`, `%time`, `%host`. It has no timer and no other condition to start.
- WAV with 24 bits, Ogg Vorbis, AU, FLAC, and Opus or MP3 if its library has them. Always one channel, stereo is mixed down.
- **What is recorded:** each voice with the volume the listener gave that user, lowered while a priority speaker talks, before the overall volume
  and before positional audio. Users one has muted for oneself are left out. Whispers one receives are in it. One's own voice is recorded as it is
  sent, and not played. With the overall volume at zero nothing is recorded.
- **Alignment:** each block has the time since the start. A gap above 100 ms is filled with silence. A file begins with a person's first word, but the
  silence before it is written too, so all files start at the same moment.
- **Telling:** `UserState { recording: true }` to the server, which passes it to everybody. The others get a line in the log, those in the same or a
  linked channel only, and a mark beside the name everywhere. Entering a channel names those who record there.
- **A server that forbids it** says so in its configuration, and the entry is disabled. One that starts anyway is **kicked**.
- Losing the connection ends the recording. Closing the window while it runs throws away what is not written yet.

## 3. What the user sees

- **Starting:** "Record…" in the menu "Server", see D-4. Disabled with the reason while not connected or where the server forbids it.
- **While it runs, always visible:** a red mark with the time and a "Stop" button in the title bar; a red mark on the tray icon, "Recording" in
  its text and "Stop recording" in its menu, also with the window closed; the mark beside one's own name.
- **When it stops:** a line in the chat with the folder and a button that opens it. If it stops by itself (disk full, folder gone, server refuses), a
  line and a notification say why.
- **Others who record:** a mark beside their name in the tree and in the details, "Anna started recording." in the chat, with a sound, and a line when
  one enters a channel where somebody records. A new row, "Somebody records", on the Notifications page; the desktop notification is on at first.
- Quitting or disconnecting finishes the files first.

## 4. How it is built

**The order that protects the others.** rumble tells the server first and keeps nothing until the server has passed it on, which it does to the
sender too. A server that forbids recording without having said so kicks before anything is on the disk. No answer within five
seconds: no recording, and the reason is shown. "Stopped" is told after the last sample is taken.

**Taking the sound** (`audio/recording.rs`, new):
- `JitterBuffer::render_into` hands each speaker's block to a tap, after the gain and before anything positional. One's own voice is taken from the
  packets on their way to the encoder (`VoiceLink::send_outgoing`), so it is what the others get.
- The tap writes blocks of fixed size (who, when, 20 ms of stereo in 16 bits) into an `rtrb` ring allocated at the start: 2048 blocks, about 8 MB, which is
  4 s with ten people talking at once. No allocation, no lock, no waiting. Without a recording it costs one comparison.
- If the disk does not keep up and the ring is full, blocks are dropped and counted, their time becomes silence, and the user is told.

**Time.** All speakers of one block have the same position, counted in blocks, so they are exactly aligned among themselves. The count is
compared with the clock and corrected where they are more than 100 ms apart, as after a change of device. One's own voice takes its position from the
clock at the start of each speech and is continuous from there. While playback stands still (no output device, echo test) the others' voices are
missing, as they are for the listener.

**Writing** (`recording/`, new, a thread of its own): sorts the blocks by person, fills the gaps, mixes if one file is wanted, encodes, writes at least once
a second. At the end all files are filled up to the same length. A person is known by certificate, else by name, so who returns goes on in
the same file; the names come from the connection through a channel of its own.

**Formats.**

| | Size for an hour | After a crash | Needs |
| --- | --- | --- | --- |
| Opus in Ogg (`.opus`) | about 30 MB of speech for a person at 64 kb/s, 45 MB mixed at 96 kb/s; silence almost nothing | readable up to the last second | libopus, there already; the Ogg container is about 150 lines |
| WAV, 16 bits | 690 MB for each file, silence too | readable up to the last header, rewritten every few seconds | nothing |
| FLAC | about half of WAV with speech, silence almost nothing | readable | `flacenc` |

- All in stereo, 48 kHz.
- WAV ends at 4 GB, after about six hours. Then all files go on in a second part, at the same moment, so that the parts stay aligned.
- Hours of silence before somebody's first word cost nothing to write: a hole in the file for WAV, a ready-made silent packet for Opus.

**File names are not trusted.** User and server names come from others: separators, control characters and marks that reverse text are
replaced, names that Windows reserves and names that differ only in upper and lower case are told apart, the length is limited. The
rules are the same on every system. An existing file is never overwritten.

**Reconnection:** see D-5. A new connection has to be told again; until its server has confirmed, there is silence.

**With positional audio** (other session): the tap comes before the position is applied, as upstream. Both change the loop in `render_into`; this one
adds a single call there.

## 5. Steps

1. **Others who record:** flag, mark, lines, sound, row on the Notifications page. Useful alone.
2. Writers for the formats, file names, alignment. No interface, all with tests.
3. The tap and the thread, with `alloc_count` around a tick.
4. Telling the server, waiting for the confirmation, refusal, reconnection.
5. Interface: start, title bar, tray, settings, end and errors.
6. Flatpak folder (D-2), live checks, `beautiful-rust:rust-review`, log `STEP_13_recording.md`, README, pull request.

**Checks.** Tests: alignment with speakers who start and stop at different times, a returning user, a device that stands still, a full ring, a broken
file cut at any byte, hostile names, a refusing server, no sample before the confirmation. Each Opus file is decoded again and its length and delay
compared with what went in. Live: a local server with scripted clients that send tones of different pitch, on it with recording allowed and forbidden;
the connection cut in between; the program killed while it writes. Files are read with an independent program.

## 6. Risks

- The pull request of positional audio changes the same loop. Kept small here, `main` merged often.
- Whether the Flatpak finds the Documents folder by its translated name, and keeps a chosen folder after a restart, has to be tried. The portal's source
  says that it does keep it.
- Windows can be built and tested only as far as Wine goes; the folder dialog remains for a real one.
- In many places the law asks for the consent of those recorded. rumble tells everybody through the protocol; it cannot know whether they agree. The start
  dialog says that everybody on the server is told.

## 7. Decisions

Accepted on 2026-12-28: option 1 of each. The window of D-4 must be one that can be dragged, so it is a window of its own and not a dialog.
Formats other than Opus and WAV are not wanted: whoever needs one converts the file.

**D-1. Formats.**
1. **(recommended)** Opus at first, WAV as the other choice. Small files or uncompressed ones for editing, no new dependency.
2. Also FLAC, compressed without loss. Needs the crate `flacenc` (Apache-2.0, pure Rust), which brings `crc`, `crc-catalog` and `seq-macro`, probably also a
   second version of crates already there.
3. Only WAV.

**D-2. Where the files go at first.** The folder can always be changed.
1. **(recommended)** `Rumble` in the Documents folder. The Flatpak gets one more permission, for that folder only
   (`--filesystem=xdg-documents/Rumble:create`). Any other folder goes through the file dialog of the desktop.
2. No new permission: the first recording in the Flatpak asks for a folder. Elsewhere as in 1.

**D-3. File names.**
1. **(recommended)** Fixed. One file: `2026-12-28 21-30-05 Server.opus`. A file for each person: a folder with that name, and in it `Anna.opus`,
   `Marco.opus`.
2. A pattern to edit with `%user`, `%date`, `%time` and `%host`, as upstream.

**D-4. How it starts.**
1. **(recommended)** "Record…" opens a small dialog: one file or one for each person, format, folder, "Start recording". It keeps the last choices and
   reminds that everybody is told.
2. At once with one click, with the choices on a page of the settings. Faster, but easier to start by mistake, which everybody is told.

**D-5. The connection drops and rumble connects again by itself.**
1. **(recommended)** The recording goes on in the same files, with silence in between. Disconnecting oneself, or being kicked, ends it.
2. It ends, as upstream. After a short drop at night half of the evening is missing.

**D-6. What goes into the files.**
1. **(recommended)** What one hears, as upstream: with the volume set for each user, without those one has muted for oneself. The overall volume does
   not count.
2. What was sent: everybody at their own volume, also those one has muted. Better for editing, but one records people one has chosen not to hear.

## 8. Not included

A keyboard shortcut (upstream's opens the window), one file and separate ones at the same time, starting by itself, MP3, Vorbis and AU, recording only some
of the people.
