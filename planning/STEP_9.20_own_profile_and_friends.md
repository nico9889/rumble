# STEP 9.20: Own profile and friends (WP-R06, WP-R07)

Status: done on 2026-12-22, in two builds. Wave 4 of `WP-R04-parity-waves.md`. The first build brought avatar, registration,
friends and identity export; the second the comment with its editor (`WP-R07-rich-text-editor.md`).

## First build

- **Own menu.** The row of the local user has a group of its own, between separators: "Choose avatar…", "Remove avatar"
  (only with an avatar) and "Register…" (only with a certificate, when not registered, and after the server said that
  the root channel allows it). SuperUser gets no avatar entries, because the server drops that avatar silently.
- **Avatar.** `chat::fit_image` decodes the picked file off the interface thread, turns it upright, reduces it to 1024
  pixels and to the server's image limit, and writes a new PNG or JPEG. Nothing hidden in the original file, such as the
  place where a photo was taken, is sent. An animation keeps its first frame. Files over 64 MB are refused.
- **Server limits.** `Roster::image_limit` (`Roster::limits` since the second build) follows `ServerConfig`. Zero means no limit; an avatar then stays within
  128 KB, the default of servers.
- **Registration.** A dialog says that it cannot be undone and points to "Export…". Enter chooses "Cancel" there, as in
  every confirmation of `gpui-component`. The log confirms the registration.
- **Friends.** "Friend" in the menu of any user with a certificate, with a star in the user list and in the Talking UI.
  The name a friend had when added appears muted beside a different current name, unless there is a nickname.
  Stored in `LocalUserPrefs::friend_name`; the server is not told.
- **Identity export.** "Export…" writes a PKCS #12 file without a password, readable only by the current user, that the
  official client imports too.

## Found while testing

The server stores only the avatar a user sends **after** registering. One chosen before was lost at the next connection,
so rumble sends it again as soon as the registration is confirmed. The second build does the same with the comment.

## Checks of the first build

- 715 tests pass. Clippy reports only the known `enum_variant_names` in `chat/model.rs`.
- Tried against the official server with the real file chooser: a 12 megapixel photo with a turned camera, a file that
  is not an image, removing the avatar, registering with an avatar already set, a friend who came back with another name.
- Not checked: Wayland, a screen reader, the dark theme.

## Second build

- **"Comment…"** in the own menu opens `ui::comment_dialog`. It waits for the present comment when the server only
  announced it, says when the server will forget the comment (not registered, or SuperUser), and asks before changes are
  discarded. An empty text removes the comment; an unchanged one is not sent.
- **Editor** (`ui::rich_text_editor`, reusable): "Display" with bold, italic, underline, strikethrough, colour, link, image
  and "Clear formatting", and "Source" with a preview. Ctrl+B, I, U and L as in the original client, Ctrl+Enter saves.
  An image shows at the height of the line in "Display", and larger in the preview.
- **Model** (`chat::rich_text`): text, formatting and images apart from the text field, with its own undo, because the
  field's undo knows only plain text. Everything that reads or writes HTML is there and tested without a window.
- A text with headings, lists or tables opens in "Source"; going to "Display" asks first.
- Without `allow_html` there is only plain text. The server then joins the lines into one.
- `state::ServerLimits` holds text limit, image limit and `allow_html`, and decides as the server does.
- **Filter:** underline, and bold, italic, underline and strikethrough written as CSS, as the original client writes them.
  Fixed spaces are kept.
- **Colours** that senders choose are made readable on the bubble or log they stand on, in every message. What is saved
  stays as chosen.
- `ui::pick_image` is what avatar and editor share: file chooser, clipboard, fitting to the limit.

Found while testing: a dialog focuses its first button when nothing else is focused **after** it was opened. Here that was
"Bold", and a typed space pressed it.

### Checks of the second build

- 748 tests pass, some of them with the real text field. Clippy reports only the known `enum_variant_names`.
- Tried against the official server: writing, formatting, colour, link with a refused and an accepted address, a pasted
  image, saving, opening again after a new connection, a text over the limit, headings and lists, removing the comment,
  SuperUser, a server without `allow_html`, registering with a comment already set.
- Not checked: Wayland, a screen reader, the dark theme, how the original client shows the comment.
