# WP-R10: writing messages (wave 12, STEP 9.23)

**Status: accepted** (owner, 2026-12-22): D-1, D-2 and D-3 as recommended; D-4 the second option. No workaround for emoji that
the system font cannot show: updating the libraries below will fix it, without code of ours to maintain.

Wave 12 of `WP-R04-parity-waves.md`, section 3.1: help with formatting in the message box and the two message dialogs, and
emoji suggestions while typing. It comes before wave 7. Reading the original showed four smaller gaps in the same box, which
are proposed here too.

**Sources.** Upstream `master` read on 2026-12-22: `CustomElements.cpp` (the message box), `MainWindow.cpp`,
`TextMessage.cpp`, `RichTextEditor.cpp`, `Markdown.cpp`. In rumble: `chat/markdown.rs`, `chat/rich_text.rs`, `ui/chat.rs`,
`ui/roster_actions.rs`, `ui/rich_text_editor.rs`. Nothing was tried live yet.

**Already settled, not asked again:** what is shown of others' HTML (`WP-R07`, D-3); no patched `gpui` and no bundled emoji
font (`STEP_5.6b_image_and_emoji_root_cause.md`); the list may stand along the message box instead of at the cursor (owner).

## 1. How it works today

| | Original | rumble |
| --- | --- | --- |
| Message box | Markdown, no help | the same |
| Message to a user or another channel | the editor of the comment | Markdown, no help |
| Image pasted or dropped | sent at once | not possible |
| Earlier messages | Ctrl+Up and Ctrl+Down | no |
| Completing a user's name | Tab, if the text starts with `@` | no |
| Emoji suggestions | no | no |

Three defects found while reading:
- **A message that is too long is lost.** The box is emptied, then the server refuses the message. The server's limits are
  already known (`state::ServerLimits`), but only the comment uses them. The two dialogs do the same.
- **Bold and italic do not combine.** `***word***` becomes bold between two asterisks, as in the original.
- **The two dialogs close even when the connection has dropped**, and the text goes with them.

## 2. Message box

- **Formatting shown while typing.** The text stays Markdown, and what will be bold looks bold; the asterisks stay, muted.
  Code gets a background, links the colour of links, a heading is bold. A style of the field cannot change size or font
  (`WP-R07`, section 2), so headings do not grow and code is not monospaced until sent.
- **One reader for both.** `chat::markdown` gives the parts it recognizes with their place in the text. The HTML and the
  styles of the field both come from there, so what looks bold is what is sent bold.
- **Formatting bar** above the text: bold, italic, strikethrough, code, link, list, quote. A button in the box shows or hides
  it, and rumble remembers the choice. Each command writes the Markdown around the selection, and removes it when it is
  already there. Ctrl+B, Ctrl+I and Ctrl+L work with the bar hidden too.
- **Bold and italic together** are added to the Markdown.
- **Undo** needs nothing new: the text holds everything, unlike in the comment's editor.
- **Images** from the clipboard, a dropped file or a button. The image waits above the text, small, with a button to remove
  it, and Enter sends it with the text. It is made smaller to fit the server, as for the comment. Where the server does not
  allow HTML, rumble says that images cannot be sent.
- **Too long:** Enter does not send, the text stays and a line above the box says by how much it exceeds the limit.
- **Earlier messages** with Ctrl+Up and Ctrl+Down, for this run of rumble only: nothing is written to disk. What was being
  written comes back at the end.
- **Without formatting on the server** (`allow_html`) the bar is hidden and the text shows no styles.

Enter, Shift+Enter and Ctrl+Enter (send exactly as written) stay as they are.

## 3. Suggestions while typing

One list along the top edge of the box, for two things:
- **Emoji:** `:` and at least two letters at the start of a word, for instance `:hea`. Each row has the emoji and its name.
  A complete name (`:heart:`) is replaced without the list. `10:30`, `https://` and code start nothing.
- **Users:** `@` and the beginning of a name, at any place in the text. The name is written without the `@`, as in the
  original. Nobody is notified: Mumble has no mentions.

**Keys.** With the list open, Up and Down choose, Enter or Tab insert, Escape closes it until the next word. The first row
is chosen at once, so `:hea` and Enter gives a heart, and a second Enter sends. With the list closed all the keys do what they
do today. A screen reader is told the chosen row and how many there are.

**Order.** Names that begin with the letters, then names that contain them. At most eight rows.

**Names.** From the crate `emojis` 0.9.1 (D-3): the names GitHub uses, Unicode 17, no other new crate (`phf` is already in our
build). Emoji are sent as ordinary characters, so every client understands them.

**Fedora.** Its emoji font still cannot be drawn: zed-industries/zed#66365 is open and in no release of `gpui`, and
zed-industries/gpui#745 states that it does not cover this. Checked on 2026-12-22. Until then the chosen emoji is an
empty space there (D-4).

## 4. Messages to a user or to another channel

Both dialogs get the editor chosen in D-1, the check of the length, and stay open with the text when the message cannot be
sent. The question before discarding a written text comes from the comment dialog.

## 5. Order of work

**First build: writing.**
1. Markdown reader that gives parts and places; bold with italic. The present tests stay as they are and must pass.
2. Styles in the box, formatting bar, shortcuts.
3. Length check, images, earlier messages.
4. The two dialogs.

**Second build: suggestions.**
1. The list and its keys, alone, with tests that Enter still sends.
2. Emoji names; users.

Each build: `rust-review` of its diff, live check on the official server, release build. Tests to write besides the
present ones: every style falls on the text that is sent with it, commands applied twice give back the text, no text is lost
when sending fails, times and addresses do not open the list, input methods keep working while the list is open.

librumble does not change, so librumble-bot does not either.

**Not included:** "Paste and send" (Ctrl+Shift+V, which many programs use to paste without formatting), a window to browse all
emoji, colour and underline in the message box (Markdown has neither; the dialogs have both with option 1 of D-1), tables.

## 6. Decisions for the owner

**D-1. Which editor where.**
1. **(recommended)** Markdown with visible formatting in the message box, the comment's editor in the two dialogs. As the
   original, with help added. The box stays quick, and who wants colours has the dialogs. In the dialogs asterisks then stay
   asterisks: formatting is done with the bar.
2. Markdown with visible formatting in all three. One way of writing messages, but no colour or underline anywhere.
3. The comment's editor in all three. No asterisks to be seen, but Markdown stops working in the box, and with it lists,
   quotes, code and headings, which that editor cannot show.

**D-2. Images in the message box.**
1. **(recommended)** They wait above the text and leave with Enter. A wrong paste can be removed.
2. They are sent at once, as in the original. One step less, but a wrong paste is already public.

**D-3. Where the emoji names come from.**
1. **(recommended)** The crate `emojis` (MIT or Apache-2.0, with Unicode's data licence). Kept up to date by others, and small.
2. A table of our own in the repository. No new dependency, but we update it with each Unicode version.

**D-4. Emoji where the system font cannot be drawn, as on Fedora.**
1. (recommended) Suggestions now, and a setting "Show emoji as names", off by default. With it on, `:heart:` stays a word in the
   box and becomes the character only when sent, and others' emoji are shown by name in the chat. It is useful until `gpui`
   draws them, and changes nothing in `gpui`.
2. **(chosen)** Suggestions now, without the setting. On Fedora the chosen emoji is an empty space, for the writer too.
3. No emoji until `gpui` draws them. The second build then has only the users' names.
