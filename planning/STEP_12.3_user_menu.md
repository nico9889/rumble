# STEP 12.3: the "User" menu, exporting the chat, narrow bubbles

## The menu

A menu between "Server" and "Settings" with what the user can do about themselves, as "Self" in the official client (`qmSelf` in
`MainWindow.ui`). Until now these were only in the context menu of the user's own row.

- Entries: Mute, Deafen, Priority speaker; Comment…, Choose avatar…, Remove avatar; Register…, Information. Upstream's "Audio Statistics" is
  in the panel that "Information" opens. "Recording" waits for the recording itself.
- An entry that can't be used now is grey, as in the "Server" menu. Mute and Deafen work without a connection too: they are kept for the next
  server.
- `ui/app_menu.rs`: one action, `ActOnMyself(UserEntry)`, for all of them. What is offered comes from `roster_menu::user_menu`, as for the
  row, and `roster_actions::act_on_myself` does it for both. The menu is built again only when something it shows has changed, because the
  roster changes many times a second while people talk.

## Exporting the chat

"Export chat…" in the context menu of the log, above "Clear", writes the whole log to a text file: a line per message or notice, with the date
and the time. Images become "[image]", and links keep their text only, as when a message is copied.

## The header of a narrow bubble

Name, channel and time went past the edge of a bubble that was narrower than they are. Now the channel is cut off first, then the name, and the
time stays. A tooltip on the header tells all of it, with the date.

## Checks

1050 tests pass, 3 of them new. Seen live under X11 with the official server: Mute and "Remove avatar" from the menu, an exported file, a narrow
window with the tooltip. Not tried under Wayland.
