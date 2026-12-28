# STEP 13: recording of conversations

Planned in `WP-R26-recording.md`. librumble needed no change, and there is no new dependency.

## What there is

- **Others who record** have a red mark in the tree, the Talking UI and the details. A line tells who starts, stops, or records already when one
  connects. It has its row on the Notifications page and the sound `Recording.ogg`.
- **"Record…"** in the Server menu opens a window (`ui/recording.rs`): one file or one for each person, Opus or WAV, the folder. The choices are
  kept. It cannot be used without a connection, and says so where the server does not allow recording.
- **While it runs:** mark, time and "Stop" in the title bar, a red mark on the tray icon with "Stop recording" in its menu.
- **At the end** a line in the chat with a button that shows the files, and the reason if the user did not end it, which is also a notification.

## How it works

- `net/recorder.rs` decides when there is a recording. It asks the server to tell the others and keeps nothing until the server has
  confirmed; 5 s without an answer, or a server that forbids it, and there is none. It lives in `Carried`, so it survives a reconnection
  and asks the new connection again.
- `audio/tap.rs` copies the voices into a ring, in the network thread after volume and mute of each user (`JitterBuffer::render_into`)
  and before encoding for one's own. It does not allocate, lock or wait; what finds the ring full is counted and told at the end.
- `recording/` is the thread that writes: alignment, mix, Ogg and WAV files, safe names. The files are brought up to date every second. The end is the
  dropping of `Recording`, whatever the cause, so a cancelled connection completes the files too. Quitting waits for it, 10 s at most.
- Each block carries how many notices about people came before it. **Found live:** a voice that waited in the ring while its session ended was
  written after the notice, and one's own voice went on in a new file "User 3" after a reconnection.

## Limits worth knowing

- What is recorded is what one hears: nothing of the others while deafened, during an echo test or without a working output device.
- WAV goes on in a new part every 6 hours. 200 people at most get a file of their own.
- In the Flatpak the first folder is `Documents/Rumble`, with one more permission. If it is not there, recordings go to the data of the program,
  because the home folder of the sandbox does not last.

## Checked

- Tests: Ogg files decoded again, cut files, long silence, parts, hostile names, the ring, a whole connection with a reconnection in between.
- Live on 2026-12-28 with mumble-server 1.5.517 under Xvfb, scripted clients sending tones of different pitch, files read with ffmpeg and opusdec:
  one file and separate ones, the server killed and started again, rumble killed while writing (the WAV file is readable, half a second short),
  quitting, disconnecting, muted, deafened, another client that records, a server that forbids it, a full disk. The window can be dragged by
  its own title bar.
- **Not tried:** the installed Flatpak (that it names the Documents folder correctly was read in its source, 1.14.6), the folder dialog, the
  tray icon in a real panel, Windows.
