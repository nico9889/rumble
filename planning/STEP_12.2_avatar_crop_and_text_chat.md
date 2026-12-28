# STEP 12.2: the visible part of an avatar, and a chat made of text

Planned in `WP-R20-avatar-crop.md` and `WP-R21-text-chat.md`.

## Avatar

- `ui/avatar_dialog.rs`: after the file is chosen, the image is shown under a circle. Dragging, the wheel, a slider or the keyboard choose the
  part. "Use the whole image" sends the image as it is, because Mumble takes any shape and cutting must not be required.
- What is sent is the square around the circle, not a circle: other clients show avatars as rectangles.
- `chat/fit_image.rs`: `preview` gives a reduced copy to show and the size of the image itself; `fit_image` cuts the `Part` out of the
  original before it makes anything smaller. The file is decoded again for that, off the interface thread, instead of keeping a large
  decoded photo in memory while the user chooses.
- The smallest part is 48 pixels wide, so a very small image has no zoom.

## Chat

- Appearance settings, group "Chat", "Messages": "Bubbles" (the default) or "Text" (`Settings::chat_layout`). It takes effect at once.
- `ui/chat.rs`, `render_text_message`: time, name, text. The channel is at the right edge instead of beside the name, so that the text begins
  near the name. A long name or channel is cut off.
- Both layouts share `message_head` (what a click on the name and the channel does) and `render_document`, so selection, links, images and
  the context menu are the same. The texts for copying and for screen readers did not change.

Since 2026-12-28, asked for by the owner:

- **Groups.** Messages in a row of the same person to the same place, each less than five minutes after the one before
  (`ChatMessage::continues`), show the name and the channel once, and the time only when the minute changes. What is left out still takes its
  room, so that the texts are below each other and no height changes when a message is added. In the bubbles, a later message
  of a group has no header; if its minute is another one, the time is beside the text.
- **Private messages in the text layout** stand on the theme's secondary colour, made visible against the log. A private bubble has a
  background of its own, different from the bubbles of others and from one's own (`colors::Bubbles`).
- **Selected text** is drawn above its background, which some themes have opaque. The background is the theme's, changed as far as needed to be
  seen and to leave the text readable on it (`colors::selection`); a test checks both in every theme.
- **Clicks**, in both layouts and in comments: two select a word, three the row, and dragging on goes by words or rows. Names such as
  `vendor/model-1.5` are one word, without the punctuation around them (`word_around`).
- **Copying** from one message, also with "Copy message", gives only its text. From several, each keeps its time, name and channel.

## Checks

- 1047 tests pass, 6 of them new: the arithmetic of the part, the dialog with mouse and keyboard, the cut, the reduced copy; the existing
  layout test now also switches to the text layout.
- Seen live under X11 with the official server, in the light and the dark theme: a part and a whole image sent as avatar, messages with an
  image and of several lines, the setting. Not tried under Wayland.

## Version of the builds

The version counts only the first new feature after a release, so two builds with nothing but features between them had the same one, and
GNOME Software did not see the second as an update. `scripts/build-flatpak.sh` now adds the number of commits to a build that is not a
release, as in `1.1.10-dev.302`. `appstreamcli vercmp` orders these as they were built, and after the earlier builds without a number.

## Icons of the users

The icons in the rows of the users and of the listeners are at the right edge too, as those of the channels since STEP 12.1. The name that the
user gave to somebody stays beside the name. Long names are cut off instead of pushing the icons out.

The last column belongs to the comment or the description, in every row, and stays empty without one. The lock of a channel and the
muted or deafened state of a user come right before it, so that the same icons are below each other.
