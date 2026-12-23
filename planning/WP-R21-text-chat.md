# WP-R21: a chat made of text, without bubbles

**Status: done**, see `STEP_12.2_avatar_crop_and_text_chat.md`. Answers in section 5. A user asked for it on 2026-12-23.

## 1. How it is today

- Each message is a bubble at most half as wide as the chat, with a header (name, channel, time) above the text. One's own are at the
  right, the others at the left (`ui/chat.rs`, `render_message`).
- Notices are already a line of text without a bubble (`render_system_message`).
- Upstream's log is text only: the time, the name, the message, one after the other.

## 2. What the user sees

- In the Appearance settings, a new group "Chat" with "Messages": "Bubbles" or "Text". It takes effect at once, also on the messages
  already there.
- "Text" uses the full width, everything at the left, without backgrounds. Its form is D-1.
- What works on a message today works in both: selecting across messages, copying, links, images, the context menu, a click on the
  name or the channel, and what a screen reader says.

## 3. How it is built

- **librumble and librumble-bot: nothing.**
- **`state/settings.rs`:** `chat_layout`, `Bubbles` if absent.
- **`ui/chat.rs`:** name, channel and menu of a message move to functions that both layouts use; the text layout is a second function
  beside the bubble. The body is drawn by `render_document` as today, so selection and images need no second version.
- The colours of names and links are checked against the background of the log, as they are now against the bubbles.
- A change of layout measures the list again.

## 4. Steps

1. The shared parts moved out of `render_message`, without a visible change.
2. The setting and the text layout, with tests of width, selection and a change of layout with messages present.
3. Review with `beautiful-rust:rust-review`, a live check in a light and a dark theme, the log.

## 5. Decisions of the owner

**Answers (2026-12-23):** the first of all three.

**D-1. The form of a message in the text layout.**
1. **(recommended)** One line, as in Mumble and IRC: time, name, and the message right after it. A long message continues below its own
   beginning, so that times and names stay readable in a column of their own at the left. Images are below the text.
2. As in Discord: the name and the time on a line, the message below, and messages of the same person in a row share one name. Airier, but
   it takes about as much room as the bubbles, only without their backgrounds.

**D-2. One's own messages in the text layout.**
1. **(recommended)** At the left like the others, with the name in the theme's main colour.
2. Exactly like the others, with nothing that sets them apart.

**D-3. The layout at the first start.**
1. **(recommended)** Bubbles, as today. Who wants text chooses it once.
2. Text, as upstream has it. Who already uses rumble would find the chat changed after the update.
