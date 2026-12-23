//! Full-screen image viewer with zoom/pan (PLAN.md STEP 5 "Immagini nel log", chrome/singleton/
//! context-menu reworked in STEP 5.8 after real-usage feedback — see `STEP_5.8_image_viewer_chrome_singleton_and_clipboard.md`).
//!
//! **Window shape**: `WindowBounds::Maximized`, not `Fullscreen` — two prior attempts got this wrong
//! (both corrected the same STEP after live testing, not shipped as separate STEPs):
//! 1. A borderless `Windowed` window sized to the display's bounds, on the assumption that setting
//!    `bounds` to a display's own bounds would make the window cover it. Wrong: Wayland's `xdg_shell`
//!    protocol gives clients **no way to set an absolute window position** at all, only a size hint the
//!    compositor is free to reposition — the window never actually covered the screen.
//! 2. Real OS fullscreen (`WindowBounds::Fullscreen`, `Window::toggle_fullscreen` under the hood — see
//!    `gpui`'s own `window.rs:1002`), on the assumption that it breaks minimizing. That specific
//!    assumption was actually wrong too (`minimize`/`toggle_fullscreen` are independent `xdg_toplevel`
//!    requests, no code-level conflict) — but real fullscreen brought a *different* real problem:
//!    exclusive, compositor-locked screen ownership that blocks interactive resize/drag, not what a
//!    normal top-level window (even a maximized-looking one) should do.
//!
//! `Maximized` (`Window::zoom_window()`/`is_maximized()`, a real `xdg_toplevel::set_maximized` request)
//! is what Qt-based viewers like Telegram's actually use: visually fills the screen, but the surface
//! stays an ordinary resizable/movable top-level window underneath. Decorations are off
//! (`window_decorations: Client`, `titlebar: None`) and the background transparent for the dark
//! backdrop regardless of maximized state; the drawn buttons call `Window::minimize_window`/
//! `zoom_window`/`remove_window` directly (verified callable from inside the window itself). The
//! restore size (un-maximized) is deliberately smaller than the display (75% of it) — equal sizes would
//! make maximized/restored indistinguishable, STEP 5.8's own second bug.
//!
//! **Resize/move when restored (un-maximized)**: `window_decorations: Client` means *this app*, not the
//! compositor, is responsible for resize-handle hit areas and a drag region — nothing drew either at
//! first, so a restored window had no way to be resized or moved (STEP 5.8's third bug). Wrapped in
//! `gpui_component::window_border()` **only while not maximized** (`render`'s `is_maximized` branch),
//! the same edge-hitbox/cursor/`Window::start_window_resize` machinery `RumbleWindow`'s own `Root`
//! wrapper already gives the main window (confirmed by reading `window_border.rs`) — used directly here
//! rather than switching to `Root` itself, since `Root` would make the window's actual root view type
//! `Root` instead of `ImageViewer`, breaking every `WindowHandle<ImageViewer>` recycle/update call
//! below. The maximized exclusion is load-bearing, not an optimization: `window_border`'s resize-edge
//! detection reads `Window::window_bounds().get_bounds()`, which for `WindowBounds::Maximized` is
//! documented (and verified) to return the *restore* size, never the true current maximized size —
//! while maximized that stale, smaller size made clicks near the *real* screen edges (exactly where the
//! chrome buttons live) misdetect as a resize-edge and swallow the click (STEP 5.8's fifth bug, a
//! regression from fixing the fourth). Resize-by-edge-drag is meaningless on a maximized window anyway
//! (every OS requires restoring first), so skipping the wrapper there costs nothing real.
//!
//! Dragging moves the window via `Window::start_window_move()`, mirroring
//! `gpui_component::TitleBar`'s own drag-region pattern — but **only from a dedicated top strip**
//! ([`TOP_BAR_HEIGHT`], laid out with flex alongside the button row so the two can never geometrically
//! overlap), not the whole background. Making the *entire* background draggable was a real regression,
//! not a design choice worth keeping: `start_window_move()` grabs the pointer for the compositor's own
//! interactive-move handling, which ate every click on the minimize/maximize/close buttons that were
//! absolutely-positioned on top of that background, since the button's own click handler never got the
//! matching mouse-up. The image itself (rendered separately, not part of this top strip) still pans on
//! drag via its own `on_mouse_down`, which calls `cx.stop_propagation()` so the root's own drag-pan
//! continuation logic (`on_mouse_move`/`on_mouse_up`) is what tracks it, not the window manager.
//!
//! **Pan/center model**: `pan_delta` is an offset *from the viewport's center*, not an absolute
//! top-left position — `(0, 0)` always means centered, regardless of the window's actual current size.
//! [`compute_pan`] re-derives the on-screen position fresh on every `render`, from
//! `Window::viewport_size()` read at that exact point. This is deliberate, not an oversight: an earlier
//! version computed an absolute centered position once (either at construction or on a "first render"
//! flag) and cached it — wrong both times, because Wayland's `configure` event confirming a window's
//! *real* post-maximize size arrives asynchronously, so whichever render happened to compute-and-cache
//! first could still see a stale (pre-maximize) size, permanently drifting the image toward the
//! top-left corner of the real, later-settled window. Recomputing from the delta every render is
//! immune to that race by construction — it's always correct once the true size is known, with no
//! "first render" or "am I settled yet" heuristic to get wrong. As a side effect, this also makes
//! zooming keep the image's own center point fixed for free (the center is always
//! `viewport_center + pan_delta`, independent of `zoom`), where an earlier version needed a dedicated
//! `zoom_around_center` adjustment to achieve the same thing.
//!
//! **Singleton**: at most one viewer window at a time, tracked in the [`ImageViewerState`] global (the
//! same pattern `state::LinkWarningPreference` already uses) as an `Option<WindowHandle<ImageViewer>>`
//! — a plain `Copy` ID into `gpui`'s window registry, not a live reference, so holding it across clicks
//! doesn't fight the borrow checker. Clicking a second image recycles the existing window
//! ([`ImageViewer::set_image`], resetting zoom/pan) rather than opening another; clicking the same
//! image already shown is a no-op; a dead handle (window already closed) falls through to opening a
//! fresh one.
//!
//! **A click beside the image closes the viewer**, except on the buttons and on the strip that moves the window
//! ([`ImageViewer::on_click_beside`]).


use gpui::{
    actions, div, img, point, prelude::*, px, size, AnyWindowHandle, App, Bounds, ClickEvent, Context, DisplayId, IntoElement, KeyBinding, MouseButton,
    ParentElement, Pixels, Point, Render, ScrollDelta, Size, Styled, Window, WindowBackgroundAppearance, WindowBounds, WindowDecorations,
    WindowOptions,
};
use gpui_component::menu::ContextMenuExt;
use gpui_component::{button::Button, window_border, Icon, IconName};

use crate::chat::Image as ChatImage;
use crate::ui::image_actions;
use crate::ui::single_window::SingleWindow;

const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 8.0;
const ZOOM_STEP: f32 = 0.1;
/// How far the mouse can move between press and release for a click, in pixels.
const MAX_CLICK_MOVE: f64 = 5.0;

/// Height of the draggable top strip / button row — a bit more than the buttons' own height, not the
/// whole background (see the "Resize/move when restored" module doc section for why the *whole*
/// background being draggable was a real regression, not just a design choice).
const TOP_BAR_HEIGHT: Pixels = px(56.);

/// Key context for [`CloseViewer`]'s "escape" binding — distinct from `ui::chat`'s own contexts so
/// the two never collide.
const VIEWER_CONTEXT: &str = "ImageViewer";

actions!(rumble_image_viewer, [CloseViewer]);

/// Registers the "Escape closes the viewer" keybinding — mirrors `ui::chat::init`'s pattern.
pub fn init(cx: &mut App) {
    cx.bind_keys([KeyBinding::new("escape", CloseViewer, Some(VIEWER_CONTEXT))]);
}

type ImageViewerState = SingleWindow<ImageViewer>;

struct ImageViewer {
    source: ChatImage,
    /// The window the image was opened from, which shows the problems: the viewer has no dialogs.
    opened_from: AnyWindowHandle,
    natural_size: (u32, u32),
    zoom: f32,
    /// Offset from the viewport's center (see module doc's "Pan/center model") — `(0, 0)` means
    /// centered, positive `x`/`y` moves the image right/down from center.
    pan_delta: Point<Pixels>,
    /// Mouse position and `pan_delta` at drag start, while a left-button drag on the image itself is
    /// in progress.
    dragging: Option<(Point<Pixels>, Point<Pixels>)>,
    focus_handle: gpui::FocusHandle,
    /// Whether the context menu was open when the mouse button went down: that click only closes the menu.
    menu_was_open: bool,
}

/// Opens `image` in the singleton fullscreen-like viewer, on the same display as `window` — reuses the
/// existing viewer window if one is already open (see module doc for the exact reuse rules).
pub fn open(image: &ChatImage, window: &mut Window, cx: &mut App) {
    let display = window.display(cx);
    let display_id = display.as_ref().map(|d| d.id());
    let display_bounds = display.as_ref().map(|d| d.bounds());

    let opened_from = window.window_handle();

    let updated = ImageViewerState::update_open(cx, |viewer, _window, cx| {
        viewer.opened_from = opened_from;
        if reuse_action(&viewer.source, image) == ReuseAction::Update {
            viewer.set_image(image.clone(), cx);
        }
    });
    if updated {
        return;
    }

    // A viewer still opening for an earlier click is replaced: the last image clicked wins.
    open_new_window(image.clone(), opened_from, display_id, display_bounds, cx);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReuseAction {
    /// The viewer already shows this exact image — leave zoom/pan alone.
    NoOp,
    /// A different image was requested — recycle the window for it.
    Update,
}

/// Pure decision logic for [`open`]'s reuse behavior, factored out so it's testable without a real
/// window (STEP 5.8's `/grill-me` session settled this: reset zoom/pan on a genuinely new image,
/// leave it alone if the same image is clicked again).
fn reuse_action(currently_shown: &ChatImage, requested: &ChatImage) -> ReuseAction {
    if currently_shown == requested {
        ReuseAction::NoOp
    } else {
        ReuseAction::Update
    }
}

/// Where the image should be drawn — `pan_delta` applied on top of centering the image's current
/// (zoomed) size within `viewport`. See the module doc's "Pan/center model" for why this is
/// recomputed fresh every render instead of cached. Deliberately unclamped: an image larger than the
/// viewport (zoomed in past the point where it no longer fits) centers with symmetric overflow on both
/// sides, which is what a zoom/pan viewer is expected to do, rather than pinning it to a corner.
fn compute_pan(natural_size: (u32, u32), zoom: f32, pan_delta: Point<Pixels>, viewport: Size<Pixels>) -> Point<Pixels> {
    let image_width = natural_size.0 as f32 * zoom;
    let image_height = natural_size.1 as f32 * zoom;
    let base_x = (f32::from(viewport.width) - image_width) / 2.0;
    let base_y = (f32::from(viewport.height) - image_height) / 2.0;
    point(px(base_x + f32::from(pan_delta.x)), px(base_y + f32::from(pan_delta.y)))
}

/// The restore size for when the chrome's "maximize" button un-maximizes — deliberately smaller than
/// the display (75% of it, or a fixed fallback with no display), not the display's own bounds: STEP
/// 5.8's own bug had these equal, making maximized/restored indistinguishable in size.
fn restore_bounds(display_id: Option<DisplayId>, display_bounds: Option<Bounds<Pixels>>, cx: &mut App) -> Bounds<Pixels> {
    let restore_size = match display_bounds {
        Some(bounds) => size(px(f32::from(bounds.size.width) * 0.75), px(f32::from(bounds.size.height) * 0.75)),
        None => size(px(1280.), px(800.)),
    };
    Bounds::centered(display_id, restore_size, cx)
}

fn open_new_window(
    image: ChatImage,
    opened_from: AnyWindowHandle,
    display_id: Option<DisplayId>,
    display_bounds: Option<Bounds<Pixels>>,
    cx: &mut App,
) {
    let bounds = restore_bounds(display_id, display_bounds, cx);

    ImageViewerState::open(
        cx,
        WindowOptions {
            app_id: Some(crate::app_identity::identifier()),
            window_bounds: Some(WindowBounds::Maximized(bounds)),
            titlebar: None,
            focus: true,
            show: true,
            display_id,
            window_background: WindowBackgroundAppearance::Transparent,
            window_decorations: Some(WindowDecorations::Client),
            ..Default::default()
        },
        move |window, cx| {
            let focus_handle = cx.focus_handle();
            let viewer = cx.new(|cx| ImageViewer::new(image, opened_from, focus_handle.clone(), cx));
            focus_handle.focus(window, cx);
            viewer
        },
    );
}

impl ImageViewer {
    /// The viewer claims the decoded image, so that gpui keeps it when its message goes, and forgets it when nothing shows
    /// it any more.
    fn new(source: ChatImage, opened_from: AnyWindowHandle, focus_handle: gpui::FocusHandle, cx: &mut Context<Self>) -> Self {
        let natural_size = (source.width.max(1), source.height.max(1));
        source.source.claim_asset(cx);
        cx.on_release(|viewer, cx| viewer.source.source.clone().release_asset(cx)).detach();
        Self { source, opened_from, natural_size, zoom: 1.0, pan_delta: point(px(0.), px(0.)), dragging: None, focus_handle, menu_was_open: false }
    }

    fn set_image(&mut self, source: ChatImage, cx: &mut Context<Self>) {
        source.source.claim_asset(cx);
        self.source.source.clone().release_asset(cx);
        self.natural_size = (source.width.max(1), source.height.max(1));
        self.zoom = 1.0;
        self.pan_delta = point(px(0.), px(0.));
        self.dragging = None;
        self.source = source;
        cx.notify();
    }

    fn close(window: &mut Window) {
        window.remove_window();
    }

    fn on_close_action(&mut self, _: &CloseViewer, window: &mut Window, _cx: &mut Context<Self>) {
        Self::close(window);
    }

    /// The image and the buttons keep their clicks for themselves.
    fn on_click_beside(&mut self, event: &ClickEvent, window: &mut Window, _cx: &mut Context<Self>) {
        // Not Space or Enter, and not the second click of a double click on the image in the chat, which opened the viewer.
        let ClickEvent::Mouse(mouse) = event else { return };
        let moved = (mouse.up.position - mouse.down.position).magnitude() > MAX_CLICK_MOVE;
        if mouse.down.click_count == 1 && !moved && !self.menu_was_open {
            Self::close(window);
        }
    }
}

impl Render for ImageViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let width = px(self.natural_size.0 as f32 * self.zoom);
        let height = px(self.natural_size.1 as f32 * self.zoom);
        let pan = compute_pan(self.natural_size, self.zoom, self.pan_delta, window.viewport_size());
        let is_maximized = window.is_maximized();
        let image_for_menu = self.source.clone();
        let image_for_save = self.source.clone();
        let opened_from = self.opened_from;

        let content =
            div()
                .id("image-viewer-root")
                .key_context(VIEWER_CONTEXT)
                .track_focus(&self.focus_handle)
                .on_action(cx.listener(Self::on_close_action))
                // An open menu has the focus.
                .capture_any_mouse_down(cx.listener(|viewer, _, window, _| viewer.menu_was_open = !viewer.focus_handle.is_focused(window)))
                .on_click(cx.listener(Self::on_click_beside))
                .size_full()
                .bg(gpui::rgba(0x000000cc))
                .overflow_hidden()
                .child(
                    div()
                        .id("image-viewer-image")
                        .absolute()
                        .left(pan.x)
                        .top(pan.y)
                        .child(img(self.source.source.clone()).w(width).h(height))
                        .on_mouse_down(MouseButton::Left, {
                            let view = view.clone();
                            move |event, _window, cx| {
                                cx.stop_propagation();
                                view.update(cx, |this, cx| {
                                    this.dragging = Some((event.position, this.pan_delta));
                                    cx.notify();
                                });
                            }
                        }),
                )
                .on_scroll({
                    let view = view.clone();
                    move |event, _window, cx| {
                        let lines = match event.delta {
                            ScrollDelta::Lines(l) => l.y,
                            ScrollDelta::Pixels(p) => f32::from(p.y) / 40.0,
                        };
                        view.update(cx, |this, cx| {
                            this.zoom = (this.zoom + lines * ZOOM_STEP).clamp(MIN_ZOOM, MAX_ZOOM);
                            cx.notify();
                        });
                    }
                })
                .on_mouse_move({
                    let view = view.clone();
                    move |event, _window, cx| {
                        view.update(cx, |this, cx| {
                            if let Some((start, start_delta)) = this.dragging {
                                this.pan_delta = point(
                                    start_delta.x + (event.position.x - start.x),
                                    start_delta.y + (event.position.y - start.y),
                                );
                                cx.notify();
                            }
                        });
                    }
                })
                .on_mouse_up(MouseButton::Left, {
                    let view = view.clone();
                    move |_event, _window, cx| {
                        view.update(cx, |this, cx| {
                            this.dragging = None;
                            cx.notify();
                        });
                    }
                })
                .child(
                    // Top strip, roughly the buttons' own height — this window's only "title bar",
                    // since it has no native decorations. Laid out with flex instead of two separately
                    // `absolute()`-positioned pieces specifically so the draggable part and the button
                    // row can never geometrically overlap: overlapping them (an earlier version had the
                    // *entire* background draggable) ate the buttons' clicks, since
                    // `Window::start_window_move()` grabs the pointer for the compositor's own
                    // interactive-move handling, which the button's own click never got to see.
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .h(TOP_BAR_HEIGHT)
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .id("image-viewer-drag-area")
                                .flex_1()
                                .h_full()
                                .on_mouse_down(MouseButton::Left, |_event, window, cx| {
                                    cx.stop_propagation();
                                    window.start_window_move();
                                }),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap_2()
                                .pr_4()
                                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                .child(
                                    Button::new("viewer-minimize")
                                        .icon(IconName::WindowMinimize)
                                        .tooltip("Minimize")
                                        .accessibility_label("Minimize")
                                        .on_click(|_, window, _cx| window.minimize_window()),
                                )
                                .child(
                                    Button::new("viewer-maximize")
                                        .icon(if is_maximized { IconName::WindowRestore } else { IconName::WindowMaximize })
                                        .tooltip(if is_maximized { "Restore" } else { "Maximize" })
                                        .accessibility_label(if is_maximized { "Restore" } else { "Maximize" })
                                        .on_click(|_, window, _cx| window.zoom_window()),
                                )
                                .child(
                                    Button::new("viewer-close")
                                        .icon(IconName::WindowClose)
                                        .tooltip("Close (Esc)")
                                        .accessibility_label("Close")
                                        .on_click(|_, window, _cx| ImageViewer::close(window)),
                                ),
                        ),
                )
                .child(
                    div().absolute().bottom_4().right_4().on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(
                        Button::new("viewer-save")
                            .icon(Icon::empty().path("icons/rumble/download.svg"))
                            .tooltip("Save image")
                            .accessibility_label("Save image")
                            .on_click(move |_, _window, cx| image_actions::save_image(image_for_save.clone(), opened_from, cx)),
                    ),
                )
                // `ContextMenu` only implements `ParentElement`/`Styled`, not `InteractiveElement` —
                // must be the last call in the chain, after every `.on_*`/`.child` above.
                .context_menu(move |menu, _window, _cx| image_actions::context_menu_items(menu, &image_for_menu, opened_from));

        // `window_border()`'s resize-edge hit-testing reads `Window::window_bounds().get_bounds()` —
        // which for `WindowBounds::Maximized` is documented (and verified) to return the *restore*
        // size, never the actual current maximized (screen-filling) size. While maximized that stale,
        // smaller size makes `resize_edge` false-positive near the *real* screen edges — exactly where
        // the minimize/maximize/close buttons live — swallowing their clicks into a bogus
        // `start_window_resize()`. Skipping the wrapper while maximized sidesteps this: dragging window
        // edges to resize is meaningless on a maximized window anyway (every OS requires restoring
        // first), so there's nothing lost by not rendering it in that state.
        if is_maximized {
            content.into_any_element()
        } else {
            window_border().child(content).into_any_element()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_image(width: u32, height: u32) -> ChatImage {
        crate::chat::model::test_support::image(width, height)
    }

    #[test]
    fn reuse_action_is_noop_for_the_same_image() {
        let image = sample_image(100, 100);
        assert_eq!(reuse_action(&image, &image.clone()), ReuseAction::NoOp);
    }

    #[test]
    fn reuse_action_updates_for_a_different_image() {
        let shown = sample_image(100, 100);
        let requested = sample_image(200, 50);
        assert_eq!(reuse_action(&shown, &requested), ReuseAction::Update);
    }

    #[test]
    fn reuse_action_updates_when_only_bytes_differ() {
        let shown = sample_image(100, 100);
        let mut requested = shown.clone();
        requested.source = std::sync::Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, vec![1u8; 4]));
        assert_eq!(reuse_action(&shown, &requested), ReuseAction::Update);
    }

    #[gpui::test]
    async fn the_decoded_image_stays_as_long_as_the_viewer_shows_it(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (first, second) = (sample_image(10, 10), sample_image(20, 20));
        let shown = first.clone();
        let (viewer, cx) = cx.add_window_view(|window, cx| ImageViewer::new(shown, window.window_handle(), cx.focus_handle(), cx));
        cx.run_until_parked();
        let cached = |image: &ChatImage, cx: &mut gpui::VisualTestContext| cx.cx.update(|cx| image.source.is_asset_cached(cx));
        assert!(cached(&first, cx));

        // The chat showed it too, and dropped the message.
        cx.update(|_, cx| {
            first.source.claim_asset(cx);
            first.source.clone().release_asset(cx);
        });
        assert!(cached(&first, cx));

        viewer.update(cx, |viewer, cx| viewer.set_image(second.clone(), cx));
        cx.run_until_parked();
        assert_eq!([cached(&first, cx), cached(&second, cx)], [false, true]);

        drop(viewer);
        cx.update(|window, _| window.remove_window());
        cx.run_until_parked();
        assert!(!cached(&second, cx));
    }

    #[gpui::test]
    async fn a_click_beside_the_image_closes_the_viewer(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_viewer, cx) = cx.add_window_view(|window, cx| {
            let focus_handle = cx.focus_handle();
            focus_handle.focus(window, cx);
            ImageViewer::new(sample_image(100, 100), window.window_handle(), focus_handle, cx)
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.run_until_parked();
        let none = gpui::Modifiers::default();
        let beside = point(px(100.), px(300.));
        let windows = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.windows().len()
        };

        cx.simulate_click(point(px(400.), px(300.)), none);
        assert_eq!(windows(cx), 1, "on the image");
        cx.simulate_mouse_down(beside, MouseButton::Left, none);
        cx.simulate_mouse_up(point(px(200.), px(300.)), MouseButton::Left, none);
        assert_eq!(windows(cx), 1, "the mouse moved");
        cx.simulate_keystrokes("space");
        assert_eq!(windows(cx), 1, "the keyboard");
        cx.simulate_mouse_down(beside, MouseButton::Right, none);
        cx.simulate_mouse_up(beside, MouseButton::Right, none);
        cx.run_until_parked();
        cx.simulate_click(point(px(100.), px(500.)), none);
        assert_eq!(windows(cx), 1, "it closed the menu");
        cx.simulate_click(beside, none);
        assert_eq!(windows(cx), 0);
    }

    #[test]
    fn compute_pan_centers_when_delta_is_zero() {
        let viewport = size(px(1000.0), px(800.0));
        let pan = compute_pan((200, 100), 1.0, point(px(0.0), px(0.0)), viewport);
        assert_eq!(pan, point(px(400.0), px(350.0)));
    }

    #[test]
    fn compute_pan_applies_delta_on_top_of_center() {
        let viewport = size(px(1000.0), px(800.0));
        let pan = compute_pan((200, 100), 1.0, point(px(30.0), px(-20.0)), viewport);
        assert_eq!(pan, point(px(430.0), px(330.0)));
    }

    #[test]
    fn compute_pan_scales_with_zoom_but_keeps_delta_fixed() {
        // Same delta, different zoom: the base (centering) term changes, the delta doesn't — this is
        // exactly what keeps the image's own center point fixed while zooming (see module doc).
        let viewport = size(px(1000.0), px(800.0));
        let delta = point(px(30.0), px(-20.0));
        let pan_at_1x = compute_pan((200, 100), 1.0, delta, viewport);
        let pan_at_2x = compute_pan((200, 100), 2.0, delta, viewport);
        assert_eq!(pan_at_1x, point(px(430.0), px(330.0)));
        assert_eq!(pan_at_2x, point(px(330.0), px(280.0)));
    }

    #[test]
    fn compute_pan_allows_symmetric_negative_overflow_for_an_oversized_image() {
        // Deliberately NOT clamped to the top-left corner (see `compute_pan`'s doc) — an image bigger
        // than the viewport should overflow evenly on both sides, not pin to a corner.
        let viewport = size(px(200.0), px(200.0));
        let pan = compute_pan((2000, 2000), 1.0, point(px(0.0), px(0.0)), viewport);
        assert_eq!(pan, point(px(-900.0), px(-900.0)));
    }
}
