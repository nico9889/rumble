# STEP 9.23: Writing messages (WP-R10)

Status: both builds done on 2026-12-22. Wave 12 of `WP-R04-parity-waves.md`.

## First build

- **The message box** is an entity of its own (`ui::message_box`). Its text stays Markdown; the field shows how it will look
  while it is written. `chat::markdown::read` gives the HTML and the formatting from the same scan, so that the two cannot
  disagree. A text of more than 20,000 bytes shows no formatting while it is written, because each change reads all of it.
- **Formatting bar**: bold, italic, strikethrough, code, link, list, quote. A button in the box shows or hides it
  (`show_formatting_bar`, off by default). Ctrl+B, Ctrl+I and Ctrl+L work without it. What a command does to the text is in
  `chat::markdown_edit`, without interface. Ctrl+Z takes a command back.
- **Images** are pasted, dropped on the box or chosen with a button. They wait above the text and leave with it.
- **Earlier messages** with Ctrl+Up and Ctrl+Down: the last 50, in memory only. What was being written comes back at the end.
- **Nothing is lost.** The server's limits are checked before sending; a text that is too long stays, with the reason.
- **A server without formatting** (`allow_html` off): no bar, no formatting shown, no images.
- **The two message dialogs** (`ui::message_dialog`) use the editor of the comment. They stay open with their text when the
  recipient leaves, the connection ends or the text is too long, and ask before a text is discarded.

**Deviation from the original's Markdown**: bold, italic and strikethrough may stand inside each other. The original gives
stray asterisks for `**bold *italic* text**`.

**Fixed on the way**: an image in the chat was wider than its message in a narrow window.

**Checked live** with the official server 1.5: formatting, link and its refused address, a pasted image, a text that is too
long, both dialogs, a recipient who leaves. Tests cover dropped files, the history and a server without formatting.
From the last key to the last change on the screen it takes about 50 ms in the release build.

**Not checked:** dropping files from a real file manager, Wayland, macOS and Windows.

## Second build

- **Suggestions while typing** (`chat::suggestions`, without interface): emoji after `:` and at least two characters, users
  after `@`. The list stands along the top edge of the field, over the messages, with at most eight rows: names that begin
  with the letters first, then the shorter ones.
- **Keys.** Up and Down choose, Enter or Tab insert, Escape closes the list until the next name. Shift+Enter and Ctrl+Enter do
  what they always do. A click inserts too, and the field keeps the keyboard.
- **A complete name** such as `:rocket:` becomes its emoji when its last `:` is typed. Ctrl+Z gives the name back.
- **What opens nothing:** `10:30`, `:30`, `https://`, email addresses, faces such as `:-p`, code.
- **Users** are offered by their name on the server, not by a local nickname that others don't know. The local user is not
  offered.
- **New crate:** `emojis` 0.9.1 (D-3). Nothing else in `Cargo.lock` changed.
- **Emoji that the system font cannot show** stay an empty space, without a workaround (D-4).

**Checked live** with the official server 1.5: emoji and user from the list, `:rocket:`, a time in the text, sending. Tests cover
Escape, Tab, going round the ends, the click and Ctrl+Z.

**Not checked:** a real screen reader (the chosen row is reported as the active one), input methods, Fedora, Wayland, macOS
and Windows.
