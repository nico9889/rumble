# WP-R14: whisper and shout (wave 10, STEP 9.27)

**Status: done** (`STEP_9.27_whisper_and_shout.md`). Accepted by the owner on 2026-12-22: D-1, D-2 and D-3 as recommended.

Wave 10 of `WP-R04-parity-waves.md`: speaking to chosen people (whisper) or to another channel (shout) while a key is held,
without leaving one's own channel. With it, showing who whispers or shouts, and the shortcut for listening to a channel that
wave 6 left for this one.

**Sources.** Upstream `master` read on 2026-12-22: `mumble/MainWindow.cpp`, `GlobalShortcut.cpp`, `GlobalShortcutTarget.ui`,
`AudioInput.cpp`, `AudioOutput.cpp`, `ServerHandler.cpp`, `Settings.h`, `murmur/Messages.cpp`, `murmur/Server.cpp`, the last two
also at 1.5.517. In rumble: `state/shortcuts.rs`, `main.rs`, `net/voice.rs`, `net/bridge.rs`, `audio/levels.rs`,
`ui/roster.rs`, `ui/talking_ui.rs`, `ui/settings.rs`. Nothing was tried live yet.

**Already settled, not asked again:** shortcuts work only while the rumble window is in front. Global shortcuts are STEP 12 of
`PLAN.md`. This limits whispering more than push to talk: nobody can whisper from inside a game until then.

## 1. How it works

- The client tells the server who a target is (`VoiceTarget`, a number from 1 to 30 with users, channels, or both), then marks
  its voice packets with that number. 0 is normal speech.
- The server checks the Whisper permission in every channel it would reach, and leaves out those where it is missing
  **without telling anybody**. Voice for a number it does not know reaches nobody. SuperUser may not whisper.
- The voice arrives marked as whisper (to a user) or shout (to a channel). That is all the listener's client is told.
- A channel target can include linked channels, sub-channels, and be limited to the members of one group.
- Users are remembered by their certificate, so a target works on every server. A user without a certificate cannot be saved.
- Upstream's key speaks in every transmit mode, and several keys held together reach all their targets.

**Two flaws of upstream that rumble does not copy**
- A saved channel is only a number, valid on every server: the same key shouts into an unrelated channel of another server.
  rumble saves the server with the channel, and the key does nothing elsewhere.
- With continuous transmission or voice activation, the audio recorded just before the key is let go can be sent to one's
  own channel. That is the end of a whisper heard by everybody. rumble closes the whisper first and then goes on.

## 2. What the user sees

**Speaking**
- The Shortcuts settings have a second group, "Whisper and shout": one row for each key, with the target in words
  ("Whisper to Anna and Marco", "Shout to Lobby and its sub-channels"), the key, Edit and Remove. "Add…" opens a dialog.
- The dialog asks for the target first:
  - **The selected user or channel**: whoever is selected in the tree when the key goes down. One key for everybody.
  - **Users**: friends and the connected users who have a certificate.
  - **A channel**: one's own, the one above it, the root, or one of the server one is connected to. With "Linked channels
    too", "Sub-channels too" and "Only members of the group".
- The menu of a user has "Whisper key…" and the menu of a channel "Shout key…": the same dialog, already filled in.
- While the key is held, the line under the toolbar says "Whispering to Anna" or "Shouting to Lobby". If nobody can be reached
  it says "Nobody to whisper to" and **nothing is sent**, never to one's own channel instead. If rumble knows that the
  permission is missing, it says that.
- Muting oneself and push to mute win over the key. The key ends when the window loses the focus, as push to talk.

**Hearing**
- In the tree and in the Talking UI, whoever whispers or shouts to the user has an icon next to the name (D-1), also in the
  accessible name. The Talking UI shows them even when they are in another channel, which today it does not.
- "Whispers only from friends", a switch in the Voice settings, off by default, as upstream: other whispers are not played.
  Shouts always are.

## 3. How it is built

- **librumble and librumble-bot: nothing.** The message, the target number of a packet and the context of a received one are
  there already, and the bot does not whisper.
- **`state/whisper.rs`**: the saved target as a type (selection, users by certificate, channel with its server) and a pure
  function that turns it into sessions and channels of the present roster. It runs again when the roster or the selection
  changes while the key is held. Unknown people and channels are left out.
- **`net/voice_targets.rs`**: which number stands for which target on this connection. The same target keeps its number, a new
  one takes the number unused for longest, as upstream. It begins again with each connection.
- **`net/voice.rs`**: `drain_capture` learns the target. When it changes in the middle of speech, what is left is padded and sent
  as the last packet of the old target. No allocation is added per packet.
- **Hearing**: `HeardAs` gets `Shout`. `NetEvent::TalkingChanged` says how one is heard instead of only whether, and is sent also
  when somebody goes from speaking to whispering without a pause. Shouts are treated as speech for volumes, as today.
- **Shortcuts**: a list of its own in the settings, `ShortcutAction` stays as it is. The check for a key already in use covers
  both. Older versions of rumble ignore the list.

No new dependency.

## 4. Tasks

1. Hearing: context to the interface, icons in the tree and in the Talking UI, whispers only from friends.
2. Numbers of the targets and the change of target in the audio path.
3. Saved targets, their resolution, keys held together, the line under the toolbar.
4. Settings group, dialog, menu entries, key conflicts.
5. The other keys for channels, as in D-2.

**Tests.** Resolution of each kind of target, with people who leave and session numbers that are used again; the numbers after
30 targets; the end of a whisper going only to the old target in all three transmit modes; an unreachable target sending
nothing; focus lost while whispering; key conflicts; settings written and read again.

**Live check** on the official server 1.5: a scripted client receives rumble's packets and reports their context, for a
user, a channel, sub-channels, a group, and a channel without the permission. The cloud has no microphone, so I will try a
simulated one. If that does not work, sending is covered by tests only, and the log will say so.
**For the owner:** a whisper with another person, on Fedora.

One build, `beautiful-rust:rust-review` of the diff, STEP log.

## 5. Not included

- Upstream's targets "Subchannel #1" to "#8": they depend on the order of the channels, which administrators change.
- "Ignore positional audio": rumble sends no positions.
- Upstream's keys "Join channel" and "Link channel" that change what a whisper key does while both are held (see D-2).
- A sound when somebody starts to whisper: wave 11, with the other notifications.

## 6. Decisions for the owner

**D-1. The icons of who whispers and who shouts.** See the picture sent with the plan.
1. **(recommended)** A speaking head for a whisper, a megaphone for a shout (Lucide `speech` and `megaphone`).
2. A speech bubble for a whisper, a megaphone for a shout. The bubble may be taken for a text message.
3. A quiet loudspeaker for a whisper, a loud one for a shout. rumble already uses loudspeakers for a user's volume.

**D-2. Other keys for channels.**
1. **(recommended)** Also "Listen to a channel" (press to begin, press again to stop, as upstream) and "Join a channel", each with
   its own key. They use the same choice of a channel, so they cost little.
2. Only "Listen to a channel", which wave 6 had left for this wave.
3. Neither: only whisper and shout.

**D-3. Whispering without holding a key.**
1. **(recommended)** No, only while the key is held, as upstream. Nobody can forget a whisper on and talk to the wrong people.
2. Also "Whisper until I stop" in the menus, with a notice under the toolbar and a button to stop. With voice activation it
   would work from other windows too, until global shortcuts exist, but it is easy to forget on.
