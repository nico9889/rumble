# STEP 9.20: Own avatar, registration, friends, identity export (WP-R06, first build)

Status: done on 2026-12-22. Wave 4 of `WP-R04-parity-waves.md`, first of two builds. The comment dialog and its
editor (`WP-R07-rich-text-editor.md`) follow in the second build.

## What changed

- **Own menu.** The row of the local user has a group of its own, between separators: "Choose avatar…", "Remove avatar"
  (only with an avatar) and "Register…" (only with a certificate, when not registered, and after the server said that
  the root channel allows it). SuperUser gets no avatar entries, because the server drops that avatar silently.
- **Avatar.** `chat::fit_image` decodes the picked file off the interface thread, turns it upright, reduces it to 1024
  pixels and to the server's image limit, and writes a new PNG or JPEG. Nothing hidden in the original file, such as the
  place where a photo was taken, is sent. An animation keeps its first frame. Files over 64 MB are refused.
- **Server limits.** `Roster::image_limit` follows `ServerConfig`. Zero means no limit; an avatar then stays within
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
so rumble sends it again as soon as the registration is confirmed. The comment needs the same in the second build.

## Checks

- 715 tests pass. Clippy reports only the known `enum_variant_names` in `chat/model.rs`.
- Tried against the official server with the real file chooser: a 12 megapixel photo with a turned camera, a file that
  is not an image, removing the avatar, registering with an avatar already set, a friend who came back with another name.
- Not checked: Wayland, a screen reader, the dark theme.
