# STEP 9.23: Writing messages (WP-R10)

Status: first build done on 2026-12-22; the second one (suggestions for emoji and users) follows. Wave 12 of
`WP-R04-parity-waves.md`.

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
