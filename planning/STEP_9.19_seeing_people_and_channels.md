# STEP 9.19: seeing people and channels

Wave 3 of `WP-R04-parity-waves.md`, planned in `WP-R05-seeing-people-and-channels.md`.

## What changed

- **librumble pin** `5e2f5f9` (`WP-L09`): `BlobUpdate` reads what a message says about an avatar, comment or description.
- **`state::Blob`** keeps what those messages add up to: absent, announced, requested, loaded, unusable. A hash is asked for
  once. A value that cannot be shown is not asked for again.
- **Avatars** of any size are shown. They are asked for when a row comes on screen, or when somebody in the Talking UI
  speaks. They are checked like chat images, read once, and dropped out of sight above 64 MiB of decoded images.
- **Rows** show an icon for a comment or a description, and a lock on a channel one may not enter. "Join" is not offered
  there.
- **The details panel** (`ui/details.rs`) at the right of the chat: "Information" for a user, "Description" for a channel.
- **`net::UserStats`**: the server's answer in rumble's own types, made in the bridge.
- **`DocumentView`** draws a formatted text outside the chat log, with its own selection and copy. `MessageColors` became
  `MessageLook`, because it also carries the largest image size.
- **The channel list and the panel keep their width** when the window changes; the chat takes the difference.

## Found on the way and fixed

- **A message could crash rumble.** Reading HTML is recursive and had no depth limit: about 25,000 nested tags, which fit
  into a message that a server passes on by default, overflowed the stack. Tags nested deeper than 64 are now read as plain
  text. Descriptions made this worse: they stay on the server.
- **Paragraphs ran together.** Each `<p>` of a message is now a line of its own. The official client writes comments that way.

## Known limits

- Parsing thousands of nested tags is slow, because of the HTML parser itself: the time grows with the square of the depth
  (0.13 s for 8 KiB of `<div>` in a debug build). A hostile message can still make the window stop for a while.
- Avatars on screen are not bounded: many images of 4096 by 4096 pixels at once would take much memory.

## Checks

- 700 tests pass, 32 of them new. Clippy reports only the known `enum_variant_names`.
- Live, under Xvfb against the official server: avatar and comment above the 128-byte limit, long and short descriptions,
  the lock as an ordinary user and not as administrator, information as both, statistics unfolded, following the
  selection, the user leaving, closing, selecting and copying text.
- Not checked: Wayland, real avatars and comments of the official client, a screen reader, a server with many users, and
  the icons in a dark theme.
