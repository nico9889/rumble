# STEP 9.28: finding and being notified

Wave 11 of `WP-R04-parity-waves.md`, the last one, planned in `WP-R15-finding-and-being-notified.md`. Done on 2026-12-22.

## What there is now

- **Search** in the tree: Ctrl+F or "Find…" in the Server menu. The tree shows only the channels and users whose name or nickname
  contains the text, with the channels above them. Up and Down move among them, Enter goes to one in the whole tree with its channels
  open, Escape goes back to where the search began.
- **"Hide empty channels"** in the Server menu, off at first and remembered.
- **"Notifications"** in the settings: 14 kinds of events, each with switches for the chat, a sound and a notification of the
  desktop; a volume for the sounds of rumble; quiet on a server with more than 20 users; whether notifications show the text
  of messages.
- **Desktop notifications**, only while no window of rumble is in front. A click brings rumble forward and selects the sender.
- New events: a friend connects, somebody whispers to the user (once for each conversation: again after a minute of silence).

## How

- `state/find.rs`: the search. `RowFilters` in `state/roster.rs`: matches and empty channels. `ui/roster/finder.rs`: the field.
- `state/notices.rs`: the kinds, their defaults and settings, and what a `RosterEvent` is about. `tell` in `main.rs` is the one place
  where a notice becomes a line, a sound or a notification. The sounds of push to talk and of the own mute are played at the key or
  button, as before, and ask the same settings.
- `notify.rs`: the first notification goes at once, those of the next 5 seconds are joined into one, under the most personal
  event and with "And 2 more". Texts are cut, put on one line and, on Linux, escaped.
- librumble and librumble-bot: nothing. No new dependency.

## Different from the plan

- Messages have no "Chat" switch: they are always in the chat. The own mute and push to talk have only "Sound", and refusals no
  "Desktop", because they answer what the user does.
- "Hide empty channels" also keeps channels that somebody listens to, whose rows would vanish, and the selected channel, so that an
  empty one that was found can be shown.
- The search does not look into channels hidden by hand, unless "Show hidden channels" is on.
- "Others being muted or kicked" also covers what the user does to others, and "People connecting or disconnecting" also new names.
- A desktop that does not read markup may show `&amp;` for `&`: gpui does not tell which kind it is.

## Checks

- 907 tests; clippy with only the known `enum_variant_names`; review of the diff with `beautiful-rust:rust-review`.
- On the official server 1.5.517, with a service that records the notifications: none while rumble has the keyboard; a private
  message with markup, which arrives as plain text; a burst of four joined into two; the click, which selects the sender; a friend
  connecting; a kick; the connection lost and made again; a whisper in the chat. The search, the empty channels and the settings page.
- Not checked: a real desktop (Fedora, Wayland), in particular whether a click brings the window in front; Windows and macOS; the
  sounds by ear; a screen reader.
