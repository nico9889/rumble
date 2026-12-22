# WP-R07: rich text editor

**Status: accepted** (2026-12-22, section 6).

The owner asked for this proposal before wave 4 (`WP-R06`): the comment must keep HTML as in the original client, colours
included, and it must be decided how much to filter.

## 1. What the original client does

- An editor with two tabs. **"Display"** shows the formatted text while it is written, **"Source Text"** shows its HTML.
- A toolbar with bold, italic, underline, colour, link and image. No lists, headings or strikethrough, although they can be
  written in the source.
- A chosen image becomes part of the text, made smaller to fit the server's limit.
- If the server does not allow HTML (`allow_html`), the toolbar is hidden and the source cannot be edited.
- **The server** does not choose tags. It either keeps the HTML as it is or, without `allow_html`, removes all of it and
  leaves plain text. So filtering is up to whoever reads.

## 2. What there is to build on

**The text field rumble already uses** (`Textarea` of `gpui-component` 1.1.0). It is not a rich text editor, but it accepts
styles on parts of the text and small elements inside a line. Tried on 2026-12-22 in a separate program, under Xvfb:

| Tried | Result |
| --- | --- |
| Bold, italic, underline, strikethrough, colour, and two together | shown while editing, also across a line break |
| An image inside the text | shown, and comes back with Ctrl+Z after deleting everything |
| Writing inside a bold word | stays bold |
| Writing right after a bold word | not bold: the editor must decide it |
| Deleting formatted text, then Ctrl+Z | the text comes back, **its formatting does not**: the editor must restore it |
| Size of the text (headings), lists | not possible: a style has no size, and a line has no indentation of its own |

**Ready editors on crates.io**, read on 2026-12-22 and not run:

| Editor | For | Against |
| --- | --- | --- |
| `gpdoc` 0.4.0 (MIT) | made for our exact `gpui`; colour, underline, lists, headings, images, its own undo | first published on 2026-11-22, one owner, breaking changes in each release so far; about 15 new crates of its own plus others; no HTML; nothing for screen readers found in its view |
| `gpui-kit-markdown-editor` 0.7.0 (Apache-2.0) | built on our components, tables and lists, toolbar | **no text colour**; its format is Markdown; by default it loads images from the network |
| `gpui-kit-block-editor`, `gpui-flowtext`, `damirror`, `lotype` | | made for older components, for shared documents, or a few days old |

## 3. The proposed editor

- **Two tabs, "Display" and "Source"**, as in the original.
- **Toolbar:** bold, italic, underline, strikethrough, colour, link, image, "Clear formatting". Lucide icons with a name
  for screen readers and a tooltip. Ctrl+B, Ctrl+I, Ctrl+U, Ctrl+L as in the original; Ctrl+Enter saves.
- **Colour:** a few ready colours and a free choice.
- **Images** chosen from a file or pasted, prepared as the avatar is (`WP-R06`): turned, made smaller, without the
  photo's hidden data.
- **Nothing is lost silently.** If the text holds something "Display" cannot show for editing (headings, lists, tables), it
  opens in "Source", with the result below it. Passing to "Display" then says what would be lost and asks.
- **Length** against the server's limit, counted as the server does, that is without the images. Above it "Save" is
  disabled and says why.
- **Without `allow_html`** there is only plain text: no toolbar, no "Source".
- **One place:** the text with its formatting, the HTML writer and the undo of formatting are a module without interface,
  tested alone. The visible editor can be replaced later, for instance by `gpdoc`, without touching them.

**The risk** is undo: the field remembers the text, not the formatting. This is the first task. If it cannot be made
reliable, work stops there and the choice comes back to the owner.

## 4. Filtering

**On reading,** nothing changes in principle: rumble shows only what it knows, and never loads anything from the network.
It is a list of what is allowed; everything else loses its tag and keeps its text. Never accepted: scripts, style sheets,
forms, images that are not inside the message, links outside the allowed schemes. Limits on nesting and images stay.

Today **underline is dropped**, and so is bold or italic written as a style (`font-weight`, `font-style`), which other
programs use. Both are added, and serve the chat and the channel descriptions too.

**Colours** are shown as chosen, but made lighter or darker when they could not be read on the present theme
(`ui::colors::readable_on`). Black text from a light theme stays readable in a dark one, and nobody can hide text by giving
it the colour of the background. What is saved is the chosen colour.

## 5. Order of work

Wave 4 becomes two builds:
1. **STEP 9.20, first build:** avatar, registration, friends, "Export…". It does not wait for the editor.
2. **STEP 9.20, second build:** the editor and the comment.

Tasks of the second: text model with undo; HTML writer, with tests that writing and reading give the same text; filter
additions; toolbar and dialogs; the comment dialog; `rust-review`, live check, release build.

**Not included:** emoji suggestions, which stay in wave 12. The same field offers the list for them.

## 6. Decisions of the owner

**Answers (2026-12-22):**
- **D-1:** the first, in the comment dialog this wave introduces.
- **D-2, D-4:** the first.
- **D-3:** not a new question. It was settled in STEP 5 (`STEP_5_log_and_text_chat.md`, `PLAN.md`): `chat::sanitize` has an
  explicit list of tags, tables are left out because no Mumble client produces them, and lists were added after STEP 9.
  That filter stays. Only the additions of section 4 are made.

The options as they were proposed:

**D-1. Which editor.**
1. **(recommended)** Our own, on the text field rumble already uses, with the original's toolbar. No new dependency, and it
   behaves like every other field. Headings and lists can be written only in "Source".
2. The ready editor `gpdoc`. It also edits headings and lists directly, but it is one month old, changes often, would hold
   back every update of `gpui` until it follows, and showed no support for screen readers. It would need a trial first.
3. Markdown with a toolbar and a preview. The least work, but colours would need HTML tags in the middle of the text.

**D-2. What is sent from "Source".**
1. **(recommended)** The HTML as written, as the original does. A table made elsewhere survives, and users of the original
   client see it. The preview shows what rumble users see.
2. Only what rumble itself can show. Everyone sees the same, but what rumble does not know is deleted on saving.

**D-3. How much rumble shows of the HTML of others.**
1. **(recommended)** Text formatting: bold, italic, underline, strikethrough, colour, headings, lists, quotes, code, links and
   embedded images.
2. That, and also text size, background colour and alignment. Closer to the original, but someone could fill the chat with
   huge letters, so sizes would need a limit.
3. That, and also tables. The most faithful, and a piece of work of its own.

**D-4. Where the editor arrives first.**
1. **(recommended)** Only in the comment. It is tried where a mistake costs little; the private and channel messages and the
   main box follow in wave 12, where it is decided how it lives with the Markdown used there today.
2. In the comment and in the private and channel message dialogs, which are the same kind of window.
