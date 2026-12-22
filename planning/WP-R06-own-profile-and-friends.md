# WP-R06: own profile and friends (wave 4, STEP 9.20)

**Status: decisions taken** (2026-12-22, section 6). The comment waits for the editor of `WP-R07-rich-text-editor.md`,
which the owner asked to see first. No code before the owner's go on that proposal.

Wave 4 of `WP-R04-parity-waves.md`: setting one's own comment and avatar, registering oneself, friends. Resetting the
comment or avatar of others and registering others are wave 8.

**Sources.** Upstream `master` read on 2026-12-22: `murmur/Messages.cpp` (`msgUserState`), `murmur/Server.cpp`
(`isTextAllowed`, `setTexture`, `setComment`), `mumble/MainWindow.cpp`, `mumble/ServerHandler.cpp`, `mumble/UserModel.cpp`,
`mumble/Database.cpp`.

## 1. What the server does

- **Comment, avatar, registration** are three fields of a `UserState` about oneself: `comment`, `texture`, `user_id` (any
  value means "register"). An empty comment or avatar removes it.
- **Who keeps them.** The server stores the comment and avatar of a **registered** user. For everyone else they last until
  they disconnect. The SuperUser cannot have an avatar: the server drops it without an answer.
- **Limits.** `ServerConfig` carries `message_length` (by default 5,000 characters) and `image_message_length` (by default
  128 KiB). A comment may exceed the first only through its images. An avatar must fit in the second. Beyond that comes a
  `PermissionDenied` "text too long".
- **Registering** needs a certificate, `SelfRegister` in the root, and not being registered yet. A client cannot undo it, and
  the name is tied to the certificate from then on.
- **Friends** do not exist for the server. Upstream keeps them on the computer: certificate hash and the name at that time.

## 2. What the user sees

- **The commands about oneself** are a group of their own in the menu of one's row, between two separators.
- **"Comment…"** opens a dialog with the rich text editor of `WP-R07`, "Save" and "Cancel". Saving an empty text removes the
  comment. Without registration the dialog says that the server forgets it.
- **"Choose avatar…"** opens the system's file chooser. **"Remove avatar"** is present only if there is one.
- **"Register…"**, present only when it can work. It asks for confirmation and says that the name stays tied to the present
  certificate, and that only an administrator can change it.
- **"Friend"** with a check mark in the menu of every other user who has a certificate. A friend's row has a star, also in
  the Talking UI. If a friend uses another name, that new name is what the row shows, and the name
  they had when added is beside it in muted text. The current name is never hidden.

The accessible name of a row also says "friend".

## 3. How it is built

- **Editing a comment someone wrote elsewhere:** see `WP-R07`, section 3. The comment stays HTML and is not turned into
  Markdown.
- **The current comment may not be here yet** (announced by hash, see `state::Blob`): the dialog waits for it instead of
  opening empty, which would invite overwriting it.
- **Avatar.** The file is read and decoded outside the interface thread, after the checks of `chat::sanitize::check_image`.
  It is turned as the photo's orientation says and written again as PNG or JPEG. This also drops what a phone hides in a photo, such as the place where it was taken; upstream sends the file as it is.
- **Limits** are kept from `ServerConfig`, which rumble ignores today. "Save" is disabled above the limit, with the reason.
- **Result.** The server sends the new state back, and only that changes what rumble shows.
- **Friends** are a new field of `LocalUserPrefs`, which is already keyed by certificate and saved in the settings.
- **Choosing the menu entries** stays in the pure functions of `ui/roster_menu.rs`, with their tests.

No new dependency and no change in librumble, so librumble-bot has nothing to follow.

## 4. Tasks

1. Bridge: own comment, avatar and registration; `ServerConfig` limits in the state; `tokio::io::duplex` tests.
2. The editor: tasks in `WP-R07`, section 5, as a second build.
3. Avatar preparation: orientation, size, format, metadata gone; tests with files just inside and outside the limits.
4. The file chooser, the registration dialog, "Export…" for identities.
5. Friends: setting, menu entry, star, name, accessible name.
6. Menu entries with their tests.
7. `beautiful-rust:rust-review` of the diff, a live check against the official server, the STEP log, a release build.

**Checked by the owner on a real server:** the comment and avatar as the official client shows them, a phone photo as
avatar, registering with a test identity.

## 5. Not included

- Choosing the visible part of an avatar. rumble shows the middle of the image in a circle.
- A list of friends who are not connected, and importing upstream's friends.
- Global shortcuts for the comment and avatar, which upstream has.

## 6. Decisions of the owner

**Answers (2026-12-22):**
- **D-1:** the first, as a group set apart by a separator.
- **D-2:** the first, with a rich text editor. The comment keeps HTML as in the original client, for colours above all.
- **D-3, D-4, D-6:** the first.
- **D-5:** a star, and the old name as muted text beside the current one, so that the new name is always visible.

The options as they were proposed:

**D-1. Where the commands about oneself are.**
1. **(recommended)** In the menu of one's own row, where Mute, Deafen and Information already are.
2. There, and also in a new "Self" menu in the menu bar, as upstream. Easier to find, but the same commands are in two
   places.

**D-2. Where the comment is edited.**
1. **(recommended)** In a dialog, like the private message. It has room for the preview, and a draft cannot be lost by
   selecting another row. The chat cannot be used while it is open.
2. In the details panel. The chat stays usable, but the panel follows the selected row, so the draft must be kept aside and
   brought back.

**D-3. Comment and avatar without registration.** The server forgets them when one disconnects.
1. **(recommended)** Leave it so, as upstream, and say it in the comment dialog.
2. rumble remembers them for each server and sends them again at every connection. More convenient, but they are kept on
   disk, and it must be decided what wins if the comment was changed from another client.

**D-4. An avatar that is too large** (over 1024 pixels, or over the server's limit).
1. **(recommended)** rumble makes it smaller until it fits. A phone photo just works.
2. rumble refuses it and says the limits. The image is never altered in quality, but one needs another program to shrink it.

**D-5. What a friend is.**
1. **(recommended)** A star and the remembered name, as upstream. Notices when a friend connects can come with wave 11, which
   designs all notifications.
2. Also a line in the chat when a friend connects, in this wave.
3. No friends: nicknames already mark the people one knows.

**D-6. A copy of the certificate before registering.** The registration is lost with the certificate, and rumble can import
an identity but not export it.
1. **(recommended)** Add "Export…" to the identities in the settings in this wave, and name it in the registration dialog. A
   small addition: rumble already writes this file format.
2. Only warn in the dialog, and add the export later.
