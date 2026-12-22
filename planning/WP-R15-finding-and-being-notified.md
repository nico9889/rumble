# WP-R15: finding and being notified (wave 11, STEP 9.28)

**Status: accepted** (owner, 2026-12-22): D-1 to D-5 as recommended. **Done** in STEP 9.28.

The last wave of `WP-R04-parity-waves.md`: finding people and channels, hiding empty channels, and choosing what each event does
(line in the chat, sound, desktop notification).

**Sources.** Upstream `master` read on 2026-12-22: `SearchDialog.cpp`, `Channel.cpp`, `Log.cpp`, `Log.h`, `Settings.cpp`. In
rumble: `state/roster.rs`, `state/chat.rs`, `sound/mod.rs`, `main.rs`, `ui/roster.rs`, `ui/app_menu.rs`. In gpui 0.3.0:
`App::show_system_notification` and its Linux part. Nothing was tried live yet.

## 1. How it is today

- There is no search. Hiding is per channel, by hand.
- Every event writes its line and plays its sound. Nothing can be turned off, and sounds have no volume of their own.
- When the window is behind others, only the sounds tell that something happened.

## 2. What the user sees

**Finding**
- A search field above the tree, opened with Ctrl+F or "Find…" in the Server menu, closed with Escape. See D-1.
- It looks for users and channels whose name contains the text, without minding upper and lower case. Also nicknames, which
  upstream does not search. Arrows move among the results, Enter goes to one: it is selected in the tree, with its channels opened.
- "Hide empty channels" in the Server menu, off at first. As upstream it keeps one's own channel, pinned channels, and every
  channel that contains one of these or somebody. "Show hidden channels" shows the channels hidden by hand, as today.

**Being notified**
- A new settings page, "Notifications", with one row for each kind of event and three switches: "Chat", "Sound", "Desktop".
- About fifteen kinds instead of upstream's 34, joined where nobody would choose differently: private messages, channel messages,
  friends connecting, people entering or leaving my channel, people connecting or disconnecting, being moved, being muted or
  kicked, others muted or kicked, my own mute and deafen, connection made or lost, refusals, listeners, whispers, push to talk.
- Desktop notifications come only while the rumble window is not in front, never for one's own actions or for people whose messages are
  ignored. A click brings rumble forward and selects the sender. Which are on at first: D-2.
- New events: a friend connects (promised in `WP-R06`), and somebody begins to whisper to me (promised in `WP-R14`; sound off at first).
- A volume for all of rumble's sounds, and "No sounds for people coming and going above 20 users", as upstream, with the number to
  choose.

## 3. Limits of the platform

- **The notifications need no new dependency:** gpui 0.3 sends them on each system.
- **Linux:** a notification once sent cannot be replaced or taken back, and each holds a thread until it is closed. So messages that
  arrive together are joined: one notification at once, then at most one every few seconds, saying how many more there are.
- The text of a Linux notification may be read as markup. rumble escapes it, or a message could draw links and formatting there.
- **Wayland:** whether a click may bring the window in front is up to the desktop. It may only mark it as asking for attention.
- The name and icon beside a notification need an installed application file. They come with packaging (STEP 10).
- **System tray:** gpui has none, cannot hide a window on Linux, and GNOME shows no tray icons without an extension. See D-4.

## 4. How it is built

- **librumble and librumble-bot: nothing.**
- `state/find.rs`: the search, a pure function from the roster and nicknames to matches. `RowFilters` learns to leave out empty
  channels and to show only matches with their channels.
- `state/notices.rs`: `Notice` (the kinds) and what each does. `SoundEvent` and the lines of `RosterEvent` go through it, in one
  place, instead of being played and written where they arise.
- `notify.rs`: joining, escaping, sending and answering clicks. The clock is a parameter, for the tests.
- Older settings files stay valid: a kind that is missing has its default.

**Tasks.** 1. Search. 2. Empty channels. 3. Kinds of events, settings page, volume and user limit. 4. Desktop notifications.
5. Friends and whispers.

**Tests.** Matches with nicknames and deep trees; own, pinned and occupied channels kept; each event giving exactly the chat line,
sound and notification chosen; none with the window in front, from oneself or from ignored people; joined bursts; escaped text;
old settings.

**Live check** on the official server 1.5.517, with a notification service in the cloud that records what it receives.
**For the owner:** notifications and the click on Fedora.

One build, `beautiful-rust:rust-review` of the diff, STEP log.

## 5. Not included

- Upstream's search by regular expression and with case.
- Searching the text of messages: upstream has none either.
- Reading events aloud (STEP 14), and upstream's window highlight: gpui does nothing for it on Wayland.
- A volume for each kind of sound: one for all is enough to begin with.

## 6. Decisions for the owner

**D-1. How the search shows its results.**
1. **(recommended)** The tree itself, reduced to what matches and the channels above it. Menus, double click and icons work as
   always, and clearing the field brings everything back.
2. A list under the field, in place of the tree, each result with its channel beside the name.
3. A window of its own, as upstream.

**D-2. Desktop notifications on at first.**
1. **(recommended)** Private messages, channel messages, being kicked or losing the connection, being moved by somebody, a friend
   connecting.
2. Only private messages and losing the connection.
3. Nearly everything, as upstream. On a busy server that is a notification for each person who comes and goes.

**D-3. The text of messages in notifications.** It can be seen on the lock screen and stays in the desktop's list.
1. **(recommended)** Shown, with a switch "Show the text of messages" to turn it off. Off, it says only who wrote.
2. Never shown: only who wrote.

**D-4. System tray and minimizing to it.**
1. **(recommended)** Not in this wave. It goes with packaging (STEP 10), which has to install the icon anyway, and gpui may offer it by
   then.
2. Now, on Linux only, with the new dependency `ksni`: an icon with mute, deafen and quit. It cannot hide the window, and is not
   visible on GNOME without an extension.

**D-5. Choosing one's own sound files,** as upstream.
1. **(recommended)** Not now: turning each sound on or off and one volume come first.
2. Yes, a file for each kind of event.
