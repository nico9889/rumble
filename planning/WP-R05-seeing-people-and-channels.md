# WP-R05: seeing people and channels (wave 3, STEP 9.19)

**Status: Accepted and implemented** (2026-12-21); work log: `STEP_9.19_seeing_people_and_channels.md`. The owner's answers
are in section 6; sections 2 and 3 describe what was built.

Wave 3 of `WP-R04-parity-waves.md`: large avatars (B2), comments, channel descriptions, user information, a mark on the
channels one may not enter. Setting one's own comment or avatar is wave 4; editing a channel is wave 7.

**Sources.** Upstream `master` read on 2026-12-21: `murmur/Messages.cpp` (`msgAuthenticate`, `msgUserState`,
`msgUserStats`, `msgRequestBlob`), `murmur/Server.cpp` (`hashAssign`), `mumble/UserModel.cpp`, `mumble/UserInformation.cpp`,
`mumble/MainWindow.cpp`.

## 1. What the server does

- **Blobs.** An avatar of 128 bytes or more, and a comment or description of 128 UTF-16 units or more, is announced as a
  hash. The client asks with `RequestBlob` and gets a `UserState` or `ChannelState` with the content and no hash. Shorter
  ones arrive whole. An empty value means "removed". There is no answer when the content is gone.
- **Statistics.** `UserStats` is asked about one user:

  | Part | Who gets it |
  | --- | --- |
  | Certificate, version, system, address | oneself, or who has `Ban` in the root |
  | Bandwidth, idle time, packets good, late and lost | the same, or who is in the same channel |
  | Online time, ping | the same, or who may `Enter` the user's channel; otherwise the request is refused |

- **Entering.** `ChannelState` carries `is_enter_restricted` and `can_enter`. The server sends `can_enter` again when the
  access rules or one's tokens change. Servers before 1.4 send neither.

## 2. What the user sees

- **Avatars** of any size, in the roster and the Talking UI.
- **An icon on the row** of a user with a comment and of a channel with a description (`message-square-text`), with a
  tooltip. A click opens the details.
- **A closed lock on the channels one may not enter** (`lock`), with the tooltip "You can't enter this channel". The menu
  entry "Join" already disappears there.
- **A panel at the right of the chat** (D-1). It opens from the menu or from a row's icon, follows the selected row while it
  is open, and closes only when the user closes it, also when the person shown leaves.
- **"Information"** in the menu of every user, oneself included. It shows:
  - the avatar in its real proportions, the name, the nickname, whether the user is registered;
  - the comment, formatted like a chat message;
  - what the server says of the connection: online and idle time, version, system, address, certificate, bandwidth;
  - under "Connection statistics", closed at first: ping and packets, in total and recent. They refresh every 6 seconds
    while the panel is open, as upstream.

  A part the server did not send is left out, not shown empty. Without the permission to ask, only the first two show.
- **"Description"** in the menu of a channel that has one.

The accessible name of a row also says "has a comment", "has a description" and "can't enter".

## 3. How it is built

- **Blob state.** `Option<Arc<[u8]>>` cannot say "announced, not here yet". It becomes an enum: absent, announced (hash),
  requested (hash), loaded. A new hash discards what was loaded. Only a field in the "announced" state sends a request, so
  a server that never answers gets one request, not one per frame.
- **When to ask.** Avatars: for the rows on screen, gathered in one `RequestBlob`. On a server with hundreds of users this
  avoids loading them all. Comments and descriptions: when opened.
- **Decoding once.** `ui::decode_avatar` runs for every row on every repaint, and copies and hashes the bytes each time.
  Today that is hidden because almost no avatar arrives. The decoded image is kept with the user instead.
- **Untrusted images.** Avatars get the checks chat images already have (`chat/sanitize.rs`): size in bytes and
  dimensions, read from the header before decoding. Today avatars have none.
- **Memory.** When the avatars take more than 64 MiB decoded, the ones out of sight are dropped; they are asked for again
  when their row comes back.
- **Comments and descriptions** go through `chat::sanitize`, so nothing is loaded from the network. The chat's drawing
  functions are tied to its text selection by message number; the drawing of a document is separated from the chat list.
  That separation also serves waves 4, 7 and 12.
- **Statistics** are a type of rumble's own, made from `UserStats` in the bridge. What is absent on the wire is `None`. An
  answer about a user no longer in the panel is ignored. The question is asked only when the known permissions say that
  the server will answer, because a refusal arrives as a permission error in the chat.
- **Certificate.** Name or email, issuer, validity and fingerprint, with `x509-parser`, already a dependency. A certificate
  that cannot be read shows only the fingerprint.

No new dependency.

## 4. Tasks

1. librumble, if D-4 is accepted (`WP-L09`, additive): the blob rule.
2. Bridge: `RequestBlob` and `UserStats` in both directions, with `tokio::io::duplex` tests.
3. State: blobs, `can_enter`, `is_enter_restricted`; tests for hash, answer, removal, a new hash while waiting, and reuse
   of a session number.
4. Avatars: checks, decoding once, memory bound, requests for visible rows.
5. Icons and accessible names.
6. Drawing a document outside the chat; the details panel; menu entries with their tests.
7. `beautiful-rust:rust-review` of the diff, a live check against the official server, the STEP log, a release build.

**Checked by the owner on a real server:** real avatars and comments, the information of a user as administrator and as
ordinary user, the locks.

## 5. Not included

- Friends, own comment and avatar (wave 4).
- Avatars of clients before 1.2.2 (raw 600 by 60 images): no current client sends them.
- The recording mark and the list of codecs of upstream's window: CELT is gone, and Opus is always there.

## 6. Decisions of the owner (2026-12-21)

| Decision | Answer |
| --- | --- |
| D-1 | Option 3, the panel. It must be possible to close it, and it never closes by itself. |
| D-2 | Option 1, one icon. |
| D-3 | Option 1, only channels one may not enter. |
| D-4 | Option 1, in librumble (`WP-L09`), and librumble-bot aligned at once (`WP-B08`). |
| D-5 | Option 1, memory only in rumble. The library must also suit Near, which stores them on disk. |

The options as they were proposed:

**D-1. Where the information opens.**
1. **(recommended)** In a dialog inside the main window, like "Nickname…" and "Volume…". One place, closed with Esc, and
   the same form serves the editing of waves 4 and 7. The chat cannot be used while it is open.
2. In a separate window, like upstream. It can stay beside the chat, and several can be open. More windows to manage, and
   on Wayland the program cannot choose where they appear.
3. In a panel at the right of the chat, following the selected row. Always at hand, but it takes room from the chat, and
   the main window's layout changes.

**D-2. Comments already read.**
1. **(recommended)** One icon, always the same. Nothing to remember.
2. Two looks, unread and read, as upstream. It shows what changed, but rumble must save which comments were read, per
   server and user.

**D-3. Locks.**
1. **(recommended)** Only on the channels one may not enter.
2. Also an open lock on restricted channels one may enter, as upstream. It tells that the channel is private, at the price
   of more icons.

**D-4. The blob rule** ("absent, whole or hash", and which message is an answer), which librumble-bot already has.
1. **(recommended)** Put it in librumble as a small shared type, as for `Permissions`. It closes F-R1-A2 there and is the
   first step proposed in Mello-Bot/librumble#16, without deciding on the shared state model. The bot can adopt it later.
2. Write it in rumble only. Faster now, but the same rule exists twice.

**D-5. Keeping avatars.**
1. **(recommended)** In memory, for the current connection. Nothing is written about other people; they are asked for again
   at each connection.
2. Also on disk, as upstream. Less traffic at each connection, but it needs a limit, a cleaning rule and a way to empty it.
