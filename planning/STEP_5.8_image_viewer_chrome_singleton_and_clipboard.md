# STEP 5.8 — Image viewer: chrome, singleton, save/copy

Explicit `/grill-me` session, triggered by three real bugs reported by the user on the image viewer
of STEP 5 ("full screen" was not, no decorations/closability, multiple dialogs), then
broadened (with a Telegram reference image) into a complete rework of the viewer.

## Original bugs and cause

- **Not full screen**: `open()` always opened `WindowBounds::Windowed` with dimensions
  `clamp(320..1280, 240..900)` centered — the module comment said "Full-screen" but it never
  was.
- **No decorations/close/minimize**: on Wayland `gpui` uses *client-side* decorations by
  default — it is the app that has to draw its own title bar, as `RumbleWindow` already does with
  `TitleBar`. `ImageViewer::render` drew no UI of this kind.
- **Multiple dialogs**: `open()` always called `cx.open_window(...)` unconditionally, no
  state remembered an already open viewer.

## Key decisions (with direct verification of the `gpui` 0.2.2 sources, not by assumption)

- **Not native OS fullscreen** (`WindowBounds::Fullscreen`): that mode does not reliably support
  minimization. Instead: a `Windowed` window sized to the current display
  (`window.display(cx)`, same monitor as the main window), `titlebar: None`,
  `window_decorations: Some(WindowDecorations::Client)`, `WindowBackgroundAppearance::Transparent` background
  for the 80% black backdrop (`rgba(0x000000cc)`) — confirmed supported on both Wayland and X11.
- **Buttons drawn by us**, not native decorations: `Window::minimize_window()`/`zoom_window()`/
  `remove_window()` are callable from inside the window itself (verified by reading
  `platform.rs`/`window.rs`), exactly the mechanism of the Telegram reference.
- **Single recyclable viewer**: `Global` `ImageViewerState { handle: Option<WindowHandle<ImageViewer>> }`
  — `WindowHandle` is `Copy` (it derives from `AnyWindowHandle: Copy, Clone, PartialEq, Eq, Hash`), not a
  reference; `.update()` returns `Result`, so a handle to an already closed window fails cleanly
  instead of panicking — no violation of Rust principles. Different image → recycle
  (`ImageViewer::set_image`, zoom/pan reset); same image already shown → no action
  (`reuse_action`, tested pure logic); dead handle → opens a new window.
- **Image centered on open**: `centered_pan` (tested pure logic) — the old window was
  almost the size of the image so pan=(0,0) looked centered by coincidence; now the
  window is as big as the display, it must really be computed.
- **Out of scope, explicitly confirmed**: thumbnail filmstrip and previous/
  next navigation of the Telegram reference — `rumble` has no concept of a gallery, every image in chat
  is independent.

## Context menu (new) — chat and viewer

`gpui_component::menu::ContextMenuExt` (never used before in this codebase) on both places:
the image element in `ui::chat` and the root of `ui::image_viewer::ImageViewer`, through a single
shared module `ui::image_actions` (no duplication between the two places).

- **Save image**: `App::prompt_for_new_path` (native XDG portal, verified working on
  Wayland/X11 via `ashpd`), starting folder `directories::UserDirs::picture_dir()` with fallback
  to home, suggested name `image.<ext>` (`ImageMime::extension()`, new, tested) — images
  arrive as `data:` URIs with no name of their own.
- **Copy image**: new dependency **`arboard = "3.6"`** (default features, X11/XWayland only).
  Verified **twice** that `gpui` does not solve this case on its own: neither in the published `0.2.2` nor
  in `git` HEAD of `zed-industries/zed` — `write_to_clipboard` still offers only text mimes on
  both Linux backends (read `wayland/client.rs`/`x11/client.rs` both in the vendored version
  and on GitHub `main`); the image infrastructure exists (`read_image`, `set_image`) but is not
  connected to the write path. `arboard` bypasses `gpui`'s clipboard entirely, license
  `MIT OR Apache-2.0`, pure Rust Linux dependencies (`x11rb`), no new system library
  in the devcontainer. Decoding to RGBA8 via the `image` crate (already a dependency) before writing to the
  clipboard, since `arboard::ImageData` wants raw pixels, not the encoded blob.
- New "download" icon (`assets/icons/rumble/download.svg`, Lucide style like `mic.svg`/
  `volume-2.svg`): `gpui-component`'s `IconName` has no suitable save/download icon (checked
  the whole enum). `IconName::WindowClose`/`WindowMaximize`/`WindowMinimize`/`Copy` instead already exist,
  reused directly.

## See also STEP 5.9

During this session the user asked to verify whether the `git` version of `gpui`/
`gpui-component` solved the clipboard gap (it does not, see above) and nonetheless decided to
plan the migration as a separate STEP — see `PLAN.md`'s STEP 5.9. An open note was also recorded there,
reported by the user without direct re-verification in this session: the emoji bug
(STEP_5.6b) does not appear to be fixed even in the latest `gpui` (verified by the user on Zed Editor
itself).

## Post-live-verification correction: real fullscreen, not `Windowed` on the display

The first round (above) opened `WindowBounds::Windowed` sized to the display's bounds, on the
assumption — never verified — that real OS fullscreen broke minimization. Tried live,
the window did not cover the screen. Real cause (read in the `gpui` sources, not hypothesized): **Wayland
does not allow a client to position its own window at absolute coordinates** (a limitation of the
`xdg_shell` protocol, not of `gpui`) — `Windowed(bounds)` can at most request a *size*, never
a *position*, so the compositor placed the window wherever it wanted. Re-reading
`platform/linux/wayland/window.rs` also revealed that the initial assumption was unfounded:
`minimize()` and `toggle_fullscreen()` are two independent `xdg_toplevel` requests, no conflict
in the code. Fix: `WindowBounds::Fullscreen` (which internally calls `Window::toggle_fullscreen`, see
`window.rs:1002`), the only correct way to get real screen coverage on Wayland. The
"maximize" button now calls `window.toggle_fullscreen()` instead of `zoom_window()` (native
maximize, a state different from fullscreen), with an icon that changes based on `window.is_fullscreen()`.

Related: the image centering (`centered_pan`) read `Window::viewport_size()` synchronously
right after `open_window` — but the Wayland `configure` that confirms the real fullscreen size
arrives asynchronously, so that read could still be the pre-fullscreen one.
Moved to the first `render()` (which always runs after the layout has settled), via a flag
`centered: bool` that prevents re-centering on every frame during a drag.

## Trackpad gesture zoom (pinch): not supported, verified upstream

Reported by the user as not working. Verified with a direct search across the entire source of
`gpui` 0.2.2 (`grep` for "pinch"/"magnif"/"gesture", zero results on any platform, including
`NSEvent.magnification` on the macOS side) and in the Wayland protocol (no binding to
`zwp_pointer_gesture_pinch_v1`/`wp_pointer_gestures`): **the real pinch gesture (two fingers moving
apart) generates no event in `gpui`**, on any backend — it is not a `rumble` bug, there is
nothing to implement on the application side. It does not appear to have been added to `git` HEAD either (quick search on
`zed-industries/zed`, no results for "magnify"/"pinch" in `gpui_linux`). Zoom with the
*mouse wheel/two-finger scroll* (a gesture different from pinch) is instead already handled by `on_scroll_wheel` since
the very first viewer of STEP 5, with no changes in this round — it does not require the Ctrl key, any vertical
scroll zooms.

## Post-live-verification correction, second round: `Maximized` not `Fullscreen`, centered zoom

The first correction (above) replaced `Windowed` with `WindowBounds::Fullscreen`, but live the window
stayed always as big as the screen — the "Maximize" button only changed the transparency of the
background, not the size. Real cause: real OS fullscreen is by design exclusive ownership of the
screen by the compositor — it blocks interactive resize/drag, not what a window
that must still behave like a normal window needs (the user correctly suggested the comparison with Telegram/Qt6, which
manages to fill the screen while remaining resizable). Verified in
`window.rs:1002` that `WindowBounds::Maximized(_)` calls `platform_window.zoom()` — the same
`xdg_toplevel::set_maximized()` request already used (and then mistakenly removed) by the first "Maximize" button.
Switched to `Maximized`; the restore size is now deliberately 75% of the display instead of
being identical (bug of the first round: it made maximized/restored indistinguishable). The button's icon and
tooltip follow `Window::is_maximized()`.

Second, independent bug: zoom (wheel or two-finger scroll) made the image grow starting from
a fixed top-left corner (`pan` was never recomputed when `zoom` changed),
visibly shifting the image's center toward the bottom right on each zoom-in. New `zoom_around_center`
(tested pure logic) recomputes `pan` so the image's center stays still while its dimensions
change — same bug present since the original viewer of STEP 5, only barely visible before STEP 5.8
made the starting centering correct.

## Post-live-verification correction, third round: per-render centering, resize/move when restored

Two residual defects after the second round. **Image not centered when maximized, shifted
toward the top left**: real cause — the same asynchronous race already isolated for fullscreen also applies
to `Maximized` (`Window::zoom()` is still an `xdg_toplevel` request, confirmed by the compositor
asynchronously). The `centered: bool` flag computed the centering only once at the first `render()`,
which could still see the pre-maximization dimensions. Resolved by changing the model: `pan` is no longer
a cached absolute position, but an **offset from the viewport center** (`pan_delta`, `(0,0)` = at the
center), recomputed from scratch on every `render()` with `window.viewport_size()` read at that exact
moment (`compute_pan`, tested pure logic) — immune by construction to any compositor timing, with no need
to guess "when" the window has settled. Useful side effect:
`zoom_around_center` is no longer needed — with this model the image's center is always
`viewport_center + pan_delta`, independent of zoom, so zooming keeps the center still
by construction.

**Window neither resizable nor movable when restored**: `window_decorations: Client` means
it is the app, not the compositor, that has to draw the active resize zones and a drag area —
nothing was drawn. `gpui_component` already has exactly this mechanism
(`window_border()`, in `window_border.rs`) used automatically by `Root` for the main window;
here used directly as a wrapper in `ImageViewer`'s `render()` instead of switching to `Root`, because
`Root` would change the type of the window's root view from `ImageViewer` to `Root`, breaking all the
`WindowHandle<ImageViewer>::update` calls of the singleton recycling. For moving: the
dark background (the only "title bar" of this borderless window) now calls `Window::start_window_move()`
on mouse-down, the same mechanism — verified by reading `title_bar.rs` — used by `gpui_component::TitleBar`
itself; a drag that starts on the image instead calls `cx.stop_propagation()` to remain panning
and not move the window (same pattern already in use in `ui::chat` to avoid starting text
selection together with the click on an image).

## Post-live-verification correction, fourth round: regression on the buttons, and a non-regression

Making *the whole* background draggable (third round) was a real regression: the minimize/
maximize/close buttons were positioned on top of it (`absolute().top_4().right_4()`), and `Window::start_window_move()`
captures the pointer for the compositor's interactive handling — the mouse-up that the button expected
to register the click no longer arrived. Draggable area restricted to an upper strip
(`TOP_BAR_HEIGHT = px(56.)`, slightly taller than the buttons), placed next to the button row in a flex layout
instead of two separate `absolute()` ones — the two zones can no longer overlap by construction,
nothing to verify about stacking order.

## Post-live-verification correction, fifth round: `window_border` lies about the size when maximized

The buttons remained unclickable, but only when the window was maximized (when restored they already worked
after the fourth round). Real cause, different from the initial hypothesis: `window_border()`'s `resize_edge`
reads `Window::window_bounds().get_bounds()` to know how big the window is — and for
`WindowBounds::Maximized(bounds)`, `get_bounds()` always returns `bounds`, which the enum itself
documents as "the restore size of the window" (confirmed by reading `platform.rs`), **never** the
real full-screen size. When maximized that size is the one chosen in the second round for restoring
(75% of the display) — smaller than the real screen. `resize_edge` compares
the click position with that wrong (smaller) size: a click near the *real* edge of the
screen (where the buttons are, top right) turned out to be "beyond" the reported width/height,
read as an attempt to resize, and triggered `start_window_resize()` — the same pointer capture
mechanism already seen with `start_window_move()` in the fourth round, this time triggered by `gpui_component`
itself, not by our code.

Fix: `window_border()` wraps the content only when `!window.is_maximized()`. Resizing by
dragging the edges makes no sense when maximized anyway (every operating system requires restoring first), so
skipping the wrapper in that state removes nothing real.

Also reported: on closing the viewer `ERROR : window not found` appears in the log. **It is not a
`rumble` bug** — verified in `gpui`'s source (`gpui_util-0.2.2/src/util.rs`'s `ResultExt::log_err`,
`Error` level; the empty target comes from how that function derives the target from the source file path
looking for `"crates/"`, absent in the path of a package downloaded from crates.io). Exact origin:
the `on_request_frame` callback that `Window::new` registers internally (`window.rs:1017-1052`) — if the
compositor requests a frame for a window just as it is being removed, the internal attempt
to update it fails and is logged, but handled correctly (no crash, no loss of
state). Not preventable by `rumble` (internal to `Window::new`'s closures); visible in our output
only because `tracing-subscriber` 0.3 enables the bridge to the `log` crate by default.

## Tests

8 new tests, final state (166 → 174): `ImageMime::extension()` (1), `reuse_action` — same image/
different image/only different bytes (3), `compute_pan` — centering at zero delta, delta applied on top of
the center, delta unchanged as zoom varies, symmetric overflow for an image larger than the
viewport (4). The intermediate functions `centered_pan`/`zoom_around_center` of the first two rounds
were replaced by `compute_pan` in the third, not added to it. Real window chrome (resize/move/
maximize), clipboard and save dialog not automatically testable (hardware/OS, same
exemption as `SoundEngine`/`cpal`) — verified with a real build in the devcontainer
(`cargo build`, binary confirmed on disk) plus the existing tests of the package, no new clippy
warnings (only the pre-existing `enum_variant_names` at `chat/model.rs:27` remains).
