# WP-R11: channels (wave 7, STEP 9.24)

**Status: done** (2026-12-22, `STEP_9.24_channels.md`). The owner accepted all four decisions as recommended.

Wave 7 of `WP-R04-parity-waves.md`: add, edit and remove channels, link and unlink them. It also answers two notes: editing a
channel's description, which the owner missed on 2026-12-22, and the design note in `PLAN.md` about "Link" and "Unlink" as two
entries.

**Sources.** Upstream `master` read on 2026-12-22: `mumble/ACLEditor.cpp`, `MainWindow.cpp`, `ServerHandler.cpp`,
`Messages.cpp`, `UserModel.cpp`, `Channel.cpp`, `ACL.cpp`, `murmur/Messages.cpp`, `murmur/Server.cpp`. In rumble: `state/roster.rs`,
`state/chat.rs`, `ui/roster_menu.rs`, `ui/roster_actions.rs`, `ui/comment_dialog.rs`. Nothing was tried live yet.

## 1. How it works today

**In rumble** channels can only be looked at. Three defects found while reading:
- **A removed link stays.** The server announces a link, or its end, on one of the two channels only; the client has to apply it
  to both. rumble applies it to the one named. After the login both sides are known, so when a link ends one side remains and
  rumble goes on treating the channels as linked. Today this only affects which events make a sound.
- **Links to a removed channel stay** in the others. The server uses the ids of temporary channels again, so the link can come
  back to life on another channel.
- **The maximum number of users** of a channel is received and dropped.

**On the server**, what shapes the interface:
- **All or nothing.** A change with one refused field is refused whole. A name equal to a sibling's is refused, and the channel's
  own name counts as one: only changed fields may be sent.
- **Refusals do not say what they answer.** Creating channels too quickly gets no answer at all.
- **Adding** needs a certificate or a registration, and is impossible inside a temporary channel. Whether a channel is temporary
  cannot be changed later. Who adds a temporary channel is moved into it at once.
- **Removing** takes the sub-channels too. The users go to the parent channel, or further up if they may not enter it or it is
  full.
- **The root channel** cannot be renamed or removed. Its description, position and maximum can be edited.

## 2. What the user sees

The entries appear in a channel's menu only where the server allows them, as all administrative entries since wave 1.

- **"Add channel…"** adds a channel inside the clicked one. Fields: name, description, position, maximum users, temporary. Someone
  who may add only temporary channels finds that box ticked and fixed. A line under it says that the channel disappears when
  the last user leaves.
- **"Edit channel…"** has the same fields, except "temporary". The description has the editor of the comment, with images
  and links. While a long description is loading its field waits, so that it cannot be overwritten with nothing.
- **"Remove channel…"** asks first, and says how many sub-channels go with it and how many users are moved.
- **Position**: a number, as upstream. The hint says "Lower numbers come first. Channels with the same number are sorted by
  name."
- **Maximum users**: empty means the server's own limit, which upstream writes as 0.
- **Links**: see D-1 for the entries and D-3 for the tree.
- **Errors before sending**: empty name, a sibling with the same name, description too long. **After sending**: see D-2.
- **Someone else edits the channel meanwhile**: only the fields that the user changed are sent, so the other's changes stay. If the
  channel is removed, the dialog says so and keeps the text.

**Refusals in the chat log** get the wording they lack today: which permission is missing in which channel, that a certificate
is needed, and that a refused name may already be in use.

## 3. How it is built

- **`state::roster`**: `Channel` gets `max_users`. Links are kept on both sides; the removal of a channel takes its links along.
- **`net::bridge`**: commands to add, edit, remove, link and unlink. Edits are a struct of `Option` fields, so an unchanged
  field cannot be sent by mistake.
- **`ui::roster_menu`**: the new entries, as pure functions with a test for each condition.
- **`ui::channel_dialog`** (new): one dialog for adding and editing. The loading of a description comes from the comment dialog.
- **Unlinking** needs the right on one side only, and the server checks the side named in the message: rumble names the one where
  the user has it. Upstream always names one's own channel and can be refused without need.

librumble does not change: the messages are already there. librumble-bot does not either. No new crate.

## 4. Order of work

**First build: add, edit, remove.**
1. The three defects, with a test each that fails before the fix.
2. Commands, menu entries, the dialog, the question before removing.
3. The wording of refusals.

**Second build: links, and moving if D-4 says so.**

Each build: `rust-review` of its diff, live check on the official server as SuperUser and as a user with few rights, release
build.

## 5. Tests besides the live check

Only changed fields are sent; a description still loading is never sent; the root's name is never sent; a refusal and a missing
answer leave the text; every menu entry with and without its permission; links from both sides, in any order.

## 6. Not included

Password, groups and access rules (wave 9). Dragging users onto channels (`STEP_4_channel_tree_and_user_list.md`): they are
moved from their menu.

## 7. Decisions for the owner

**D-1. The entries for links.** Upstream always shows "Link", "Unlink" and "Unlink all", all three about one's *own* channel,
even in the menu of another. The owner noted that two entries make little sense.
1. **(recommended)** One entry that follows the state: "Link to my channel" or "Unlink from my channel". "Remove all links" only
   in the menu of a channel that has links, and it acts on that channel.
2. The three entries of upstream, each shown only when it can work.

**D-2. After "Save".**
1. **(recommended)** The dialog waits for the server and closes when the change is done. If the server refuses, it stays
   open with the text and the reason. After five seconds without an answer it says so.
2. It closes at once, as upstream. A refusal appears in the chat log and what was written is lost.

**D-3. Linked channels in the tree.** People in linked channels hear each other, and nothing shows it today. Upstream changes the
channel's icon and writes the name in italics.
1. **(recommended)** A link icon at the right of the row, next to those for the description and the lock, on the channels linked
   with one's own, also through others. Tooltip and accessible name: "linked with your channel".
2. The link icon in place of the channel's own at the left, closer to upstream.
3. Nothing in the tree, only in the menu.

**D-4. Moving a channel into another one.** Upstream does it by dragging, after a question. It was not in the list of this wave.
1. **(recommended)** A field "Inside" in "Edit channel…", with a list of the channels. Nothing moves by accident, and it works
   with the keyboard.
2. Dragging in the tree, with a question before moving, as upstream.
3. Not in this wave.
