# WP-R23: dragging users and channels in the tree

**Status: done** (2026-12-25, asked for by the owner). It was open since `STEP_4_channel_tree_and_user_list.md`; `WP-R11-channels.md` D-4 had chosen
the field "Inside" of "Edit channel…" for moving a channel, which stays as the way with the keyboard.

librumble and librumble-bot: nothing. The messages exist; where a row can be dropped is `rumble`'s own.

## What it does

- **A user**, oneself too, goes into the channel they are dropped on, at once, as upstream does by default (`ceUserDrag`). The rows of the users and
  listeners of a channel stand for it.
- **A channel** goes into the one it is dropped on, or beside it when it is dropped on the upper or lower quarter of its row. A question comes first, as
  upstream (`ceChannelDrag`): everyone on the server sees the change.
- Below an open channel with contents nothing can be dropped "beside" it, because its contents are there. Put it above the next one, or close it.
- The target is tinted, or a line shows the place. Nothing lights up where the server is known to refuse: the right to move people where the user is, to
  enter for oneself, to write in the channel, to add channels in the new parent; no temporary parent, not into itself. These rights are asked for
  when the drag begins. What only the server knows, it refuses with a line in the chat.
- The list scrolls when something is dragged to its top or bottom.

Not taken over from upstream: the setting "Ask / Do nothing / Move", and dragging listeners.

## Order (`state/channel_order.rs`)

Channels are sorted by position, then by name. Upstream adds 40 to the position of every channel after the place. The server drops, without a word, the
messages of a client that sends more than 5 at once and more than 1 a second, so with many channels upstream's order can end wrong. Here only those are
changed that must be, on the side that needs fewer changes, and from the fifth on they are sent 1.2 s apart.

If the positions are at the end of the numbers, the place is not offered.

## Checks

1070 tests pass, 9 of them new: every move among six channels ends where it should; the mouse in a drawn window; scrolling below a resting pointer.
Seen live under X11 with the official server 1.5: a user and a channel dragged into a channel, a channel dragged above another one with six changes (the
last two arrive after 1.2 and 2.4 s), scrolling in a low window, letting go outside the tree. Not tried under Wayland.
