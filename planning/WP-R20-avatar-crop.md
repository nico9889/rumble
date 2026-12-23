# WP-R20: choosing the visible part of an avatar

**Status: done**, see `STEP_12.2_avatar_crop_and_text_chat.md`. Answers in section 5. Asked for on 2026-12-23; `WP-R06-own-profile-and-friends.md` had left it out.

## 1. How it is today

- "Choose avatar…" opens the file chooser. The image is turned upright, made to fit 1024 pixels and the server's limit, and sent at once
  (`ui/pick_image.rs`, `chat/fit_image.rs`). Of an animation only the first frame remains.
- rumble shows the middle of an avatar in a circle. A face at the edge of a photo is cut off, and the user sees it only afterwards.

## 2. What the user sees

- After the file is chosen, the dialog "Set your avatar" shows the image, with a circle and everything outside it dimmed.
- The image is moved by dragging and made larger with the mouse wheel or a slider. The circle never leaves the image.
- With the keyboard: arrows move, plus and minus change the size, Enter confirms, Escape cancels.
- "Use this part" sends what is in the circle, "Use the whole image" sends all of it, "Cancel" changes nothing. At the start the circle covers the middle, as today: who is content with that presses Enter.

## 3. How it is built

- **librumble and librumble-bot: nothing.** The server receives an image, as before.
- **`chat/fit_image.rs`:** the reading and the turning become a step of their own, which gives an upright image. `fit_image` takes an
  optional square to cut out before it makes the image smaller, so that no quality is lost on what is cut away.
- **`ui/avatar_dialog.rs`** (new): the dialog. The arithmetic of position, size and limits is in pure functions with tests.
- The dialog shows a reduced copy of a large photo. The cut is made on the original, off the interface thread.
- No new dependency. Images in messages and comments stay as they are.

## 4. Steps

1. The square in `fit_image`, with tests on a turned photo and on a square at the edge.
2. The dialog, with mouse and keyboard, and its tests.
3. Review with `beautiful-rust:rust-review`, a live check with the official server, the log.

## 5. Decisions of the owner

**Answers (2026-12-23):** the first of both, but cutting is **not required**: Mumble takes images of any shape, so the dialog also has a
button that sends the whole image.

**D-1. What is sent.**
1. **(recommended)** Only the chosen square. Everyone sees the same part, in the official client too, and the rest of the photo stays private.
2. The whole image, with the choice kept in rumble. Others would still see the middle of it, because the protocol cannot say more.

**D-2. When the dialog appears.**
1. **(recommended)** After every choice of a file. It is also the preview that is missing today, at the price of one more key.
2. Only for images that are not square. Square ones are sent at once, as today, without a preview and without a way to enlarge a part.
