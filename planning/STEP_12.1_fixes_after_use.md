# STEP 12.1: fixes after use

Four reports from real use on 2026-12-23.

- **Talking UI, dark theme:** the names were black on black. The window has no `Root` of `gpui-component`, which sets the colour of the text
  and the font; the window now sets both. With the right font the bold names are bold too.
- **Image viewer:** a click beside the image closes it. Not after a drag, not when the click only closes the context menu, not on the
  second click of a double click that opened the viewer, and not on the strip at the top that moves the window.
- **Access rules** have a window of their own (`ui/access_rules.rs`), which can be moved and resized. The dialogs of `gpui-component` can do
  neither. There is one such window: opening the rules of another channel replaces them, after a question if something was changed. The
  same question comes when the window is closed.
- **Channels in the tree:** the icons after the name (closed, linked, description, hidden) are at the right edge in every row. A name that
  is too long is cut off instead of pushing them out. The rows of users are as before.

Planned from the same reports: `WP-R20-avatar-crop.md` and `WP-R21-text-chat.md`.
