//! "Choose avatar…": the user picks a file and may choose the part of it to send (`planning/WP-R20-avatar-crop.md`).

use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, img, prelude::*, px, App, Context, Entity, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, ScrollDelta,
    ScrollEvent, Subscription, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogId;
use gpui_component::slider::{Slider, SliderEvent, SliderState};
use gpui_component::{h_flex, v_flex, ActiveTheme, WindowExt};

use crate::chat::fit_image::{fit_image, preview, Part, Preview};
use crate::net::NetworkBridge;
use crate::ui::pick_image::{image_limit, pick_file, problem_text, read_file, room_for_image, work_on_image};
use crate::ui::RosterView;

const PROBLEM: &str = "Unable to set the avatar";
const WIDTH: f32 = 480.0;
/// The room in which the image is shown, in pixels.
const STAGE_WIDTH: f32 = 446.0;
const STAGE_HEIGHT: f32 = 320.0;
/// The circle that shows what others will see.
const CIRCLE: f32 = 280.0;
/// Wide enough to reach the corners of the stage from the circle.
const SHADE: f32 = 160.0;
/// Large enough to stay sharp when the image is enlarged.
const PREVIEW_SIDE: u32 = 1600;
const MAX_ZOOM: f32 = 8.0;
/// No smaller part can be chosen, in pixels of the image: it would only show the pixels.
const MIN_PART: f32 = 48.0;
/// How much a step of the wheel or a key enlarges.
const ZOOM_STEP: f32 = 1.1;
/// How far an arrow key moves the image, in pixels on the screen.
const KEY_STEP: f32 = 10.0;

/// The square part of an image that is chosen. Sizes and places are in pixels of the image.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Crop {
    width: f32,
    height: f32,
    /// 1 for the largest square that fits.
    zoom: f32,
    center: Point<f32>,
}

impl Crop {
    /// The middle, which is also what rumble shows of an image that is not square.
    fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width as f32, height as f32);
        Self { width, height, zoom: 1.0, center: Point { x: width / 2.0, y: height / 2.0 } }
    }

    fn max_zoom(&self) -> f32 {
        (self.width.min(self.height) / MIN_PART).clamp(1.0, MAX_ZOOM)
    }

    fn side(&self) -> f32 {
        self.width.min(self.height) / self.zoom
    }

    /// Pixels on the screen for one of the image.
    fn scale(&self) -> f32 {
        CIRCLE / self.side()
    }

    fn set_zoom(&mut self, zoom: f32) {
        self.zoom = zoom.clamp(1.0, self.max_zoom());
        self.move_to(self.center);
    }

    /// The part never leaves the image.
    fn move_to(&mut self, center: Point<f32>) {
        let half = self.side() / 2.0;
        self.center = Point { x: center.x.clamp(half, self.width - half), y: center.y.clamp(half, self.height - half) };
    }

    /// Moves the image under the circle by so many pixels on the screen.
    fn drag(&mut self, from: Point<f32>, by: Point<Pixels>) {
        let scale = self.scale();
        self.move_to(Point { x: from.x - f32::from(by.x) / scale, y: from.y - f32::from(by.y) / scale });
    }

    fn part(&self) -> Part {
        let (width, height) = (self.width as u32, self.height as u32);
        let side = (self.side().round() as u32).clamp(1, width.min(height));
        let start = |center: f32, length: u32| ((center - side as f32 / 2.0).round().max(0.0) as u32).min(length - side);
        Part { x: start(self.center.x, width), y: start(self.center.y, height), side }
    }
}

/// Lets the user pick a file, then what of it to send as their avatar.
pub(crate) fn choose_avatar(window: &mut Window, cx: &mut App, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let my_session = roster.read(cx).roster().my_session;
    pick_file(window, cx, PROBLEM, move |path, window, cx| {
        let read = move || {
            let file = read_file(&path)?;
            let preview = preview(&file, PREVIEW_SIDE).map_err(problem_text)?;
            Ok((Arc::new(file), preview))
        };
        work_on_image(window, cx, PROBLEM, read, move |(file, preview), window, cx| {
            let send = move |part: Option<Part>, window: &mut Window, cx: &mut App| {
                let (file, roster, net) = (file.clone(), roster.clone(), net.clone());
                let limit = image_limit(room_for_image(roster.read(cx).roster().limits));
                work_on_image(window, cx, PROBLEM, move || fit_image(&file, part, limit).map_err(problem_text), move |image, _, cx| {
                    // Whoever left while choosing did not mean the picture for the next server.
                    if roster.read(cx).roster().my_session == my_session {
                        net.set_my_avatar(image);
                    }
                });
            };
            open_avatar_dialog(preview, window, cx, send);
        });
    });
}

/// `send` gets the chosen part, or `None` for the whole image.
fn open_avatar_dialog(
    preview: Preview,
    window: &mut Window,
    cx: &mut App,
    send: impl Fn(Option<Part>, &mut Window, &mut App) + 'static,
) -> Entity<AvatarDialog> {
    let dialog = cx.new(|cx| AvatarDialog::new(preview, Rc::new(send), window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        let content = content.clone();
        window_dialog
            .title("Set your avatar")
            .w(px(WIDTH))
            .overlay_closable(false)
            .child(content.clone())
            // Enter.
            .on_ok(move |_, window, cx| {
                let (part, send) = content.read_with(cx, |dialog, _| (dialog.crop.part(), dialog.send.clone()));
                send(Some(part), window, cx);
                true
            })
    });
    dialog.update(cx, |dialog, cx| {
        dialog.id = Some(id);
        // The dialog itself would focus its first button, and Enter would press that.
        dialog.focus_handle.focus(window, cx);
    });
    dialog
}

type Send = Rc<dyn Fn(Option<Part>, &mut Window, &mut App)>;

struct AvatarDialog {
    id: Option<DialogId>,
    image: Arc<gpui::Image>,
    crop: Crop,
    /// Where the mouse and the center were when dragging began.
    dragging: Option<(Point<Pixels>, Point<f32>)>,
    zoom: Entity<SliderState>,
    focus_handle: FocusHandle,
    send: Send,
    _subscription: Subscription,
}

impl AvatarDialog {
    fn new(preview: Preview, send: Send, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let crop = Crop::new(preview.width, preview.height);
        let zoom = cx.new(|_| SliderState::new().min(1.0).max(crop.max_zoom().max(1.01)).step(0.01).default_value(1.0));
        let subscription = cx.subscribe(&zoom, |dialog, _, event: &SliderEvent, cx| {
            let (SliderEvent::Change(value) | SliderEvent::Release(value)) = event;
            dialog.crop.set_zoom(value.end());
            cx.notify();
        });
        let image = Arc::new(gpui::Image::from_bytes(gpui::ImageFormat::Png, preview.png));
        // gpui keeps the decoded image as long as somebody claims it.
        image.claim_asset(cx);
        cx.on_release(|dialog, cx| dialog.image.clone().release_asset(cx)).detach();
        Self { id: None, image, crop, dragging: None, zoom, focus_handle: cx.focus_handle(), send, _subscription: subscription }
    }

    fn enlarge(&mut self, factor: f32, window: &mut Window, cx: &mut Context<Self>) {
        self.crop.set_zoom(self.crop.zoom * factor);
        let zoom = self.crop.zoom;
        self.zoom.update(cx, |slider, cx| slider.set_value(zoom, window, cx));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let step = |x: f32, y: f32| Point { x: px(x * KEY_STEP), y: px(y * KEY_STEP) };
        // The circle goes where the arrow points, so the image goes the other way.
        let by = match event.keystroke.key.as_str() {
            "left" => step(1.0, 0.0),
            "right" => step(-1.0, 0.0),
            "up" => step(0.0, 1.0),
            "down" => step(0.0, -1.0),
            "+" | "=" => return self.enlarge(ZOOM_STEP, window, cx),
            "-" => return self.enlarge(1.0 / ZOOM_STEP, window, cx),
            _ => return,
        };
        cx.stop_propagation();
        self.crop.drag(self.crop.center, by);
        cx.notify();
    }

    fn on_wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.stop_propagation();
        let lines = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / 40.0,
        };
        self.enlarge(ZOOM_STEP.powf(lines), window, cx);
    }

    fn on_drag(&mut self, event: &MouseMoveEvent, _window: &mut Window, cx: &mut Context<Self>) {
        // The button may have been let go of outside the window.
        if event.pressed_button != Some(MouseButton::Left) {
            self.dragging = None;
        }
        if let Some((start, center)) = self.dragging {
            self.crop.drag(center, event.position - start);
            cx.notify();
        }
    }

    fn finish(&self, part: Option<Part>, window: &mut Window, cx: &mut Context<Self>) {
        (self.send)(part, window, cx);
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    /// The image below, dimmed outside the circle.
    fn stage(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let Crop { width, height, center, .. } = self.crop;
        let scale = self.crop.scale();
        let around_circle = |margin: f32| {
            let size = CIRCLE + 2.0 * margin;
            div().absolute().left(px((STAGE_WIDTH - size) / 2.0)).top(px((STAGE_HEIGHT - size) / 2.0)).size(px(size)).rounded_full()
        };
        div()
            .id("avatar-stage")
            .debug_selector(|| "avatar-stage".to_string())
            .track_focus(&self.focus_handle)
            .tab_index(0)
            .aria_label("Visible part of the image")
            .relative()
            .w(px(STAGE_WIDTH))
            .h(px(STAGE_HEIGHT))
            .overflow_hidden()
            .rounded(cx.theme().radius)
            .bg(cx.theme().muted)
            .cursor_grab()
            .on_key_down(cx.listener(Self::on_key))
            .on_scroll(cx.listener(Self::on_wheel))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|dialog, event: &MouseDownEvent, _, _| dialog.dragging = Some((event.position, dialog.crop.center))),
            )
            .on_mouse_move(cx.listener(Self::on_drag))
            .on_mouse_up(MouseButton::Left, cx.listener(|dialog, _, _, _| dialog.dragging = None))
            .child(
                img(self.image.clone())
                    .absolute()
                    .left(px(STAGE_WIDTH / 2.0 - center.x * scale))
                    .top(px(STAGE_HEIGHT / 2.0 - center.y * scale))
                    .w(px(width * scale))
                    .h(px(height * scale)),
            )
            .child(around_circle(SHADE).border(px(SHADE)).border_color(gpui::black().opacity(0.6)))
            .child(around_circle(0.0).border_2().border_color(gpui::white()))
    }
}

impl Render for AvatarDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = cx.theme().muted_foreground;
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(muted).child("Drag the image to choose a part, or use the whole image."))
            .child(self.stage(cx))
            .child(
                h_flex()
                    .gap_3()
                    .child(div().flex_none().text_sm().child("Zoom"))
                    .child(Slider::new(&self.zoom).accessibility_label("Zoom").disabled(self.crop.max_zoom() <= 1.0)),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|dialog, _, window, cx| dialog.close(window, cx))))
                    .child(
                        Button::new("whole")
                            .label("Use the whole image")
                            .debug_selector(|| "avatar-whole".to_string())
                            .on_click(cx.listener(|dialog, _, window, cx| dialog.finish(None, window, cx))),
                    )
                    .child(
                        Button::new("part")
                            .primary()
                            .label("Use this part")
                            .debug_selector(|| "avatar-part".to_string())
                            .on_click(cx.listener(|dialog, _, window, cx| dialog.finish(Some(dialog.crop.part()), window, cx))),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;

    use super::*;
    use crate::state::avatar_test_support::png;

    #[test]
    fn the_part_starts_in_the_middle_and_never_leaves_the_image() {
        let mut crop = Crop::new(400, 200);
        assert_eq!(crop.part(), Part { x: 100, y: 0, side: 200 });
        crop.move_to(Point { x: -50.0, y: 900.0 });
        assert_eq!(crop.part(), Part { x: 0, y: 0, side: 200 });
        crop.set_zoom(2.0);
        assert_eq!(crop.part(), Part { x: 50, y: 50, side: 100 }, "the center stays");
        crop.move_to(Point { x: 900.0, y: 900.0 });
        assert_eq!(crop.part(), Part { x: 300, y: 100, side: 100 });
        crop.set_zoom(1.0);
        assert_eq!(crop.part(), Part { x: 200, y: 0, side: 200 }, "a larger part is pushed back into the image");
    }

    #[test]
    fn a_small_image_is_not_enlarged_beyond_its_pixels() {
        let mut tiny = Crop::new(20, 1);
        tiny.set_zoom(5.0);
        assert_eq!(tiny.part(), Part { x: 10, y: 0, side: 1 });
        let mut small = Crop::new(96, 96);
        small.set_zoom(5.0);
        assert_eq!(small.part().side, 48);
        let mut odd = Crop::new(333, 1001);
        odd.set_zoom(3.3);
        odd.move_to(Point { x: 1e6, y: 1e6 });
        let Part { x, y, side } = odd.part();
        assert!(x + side <= 333 && y + side <= 1001);
    }

    #[test]
    fn the_image_follows_the_mouse() {
        let mut crop = Crop::new(560, 280);
        crop.drag(crop.center, Point { x: px(30.0), y: px(30.0) });
        assert_eq!(crop.center, Point { x: 250.0, y: 140.0 });
    }

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let _ = cx;
            div()
        }
    }

    #[gpui::test]
    async fn the_user_sends_a_part_or_the_whole_image(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let empty = cx.new(|_| Empty);
            Root::new(empty, window, cx)
        });
        cx.simulate_resize(gpui::size(px(900.), px(700.)));
        let sent: Rc<RefCell<Vec<Option<Part>>>> = Rc::default();
        let open = |cx: &mut gpui::VisualTestContext| {
            let sent = sent.clone();
            let preview = Preview { png: png(400, 200), width: 400, height: 200 };
            let dialog = cx.update(|window, cx| open_avatar_dialog(preview, window, cx, move |part, _, _| sent.borrow_mut().push(part)));
            cx.executor().advance_clock(std::time::Duration::from_secs(1));
            cx.run_until_parked();
            dialog
        };
        let none = gpui::Modifiers::default();

        open(cx);
        cx.simulate_keystrokes("enter");
        assert_eq!(sent.take(), [Some(Part { x: 100, y: 0, side: 200 })], "Enter takes the middle");
        cx.executor().advance_clock(std::time::Duration::from_secs(1));
        cx.run_until_parked();

        let dialog = open(cx);
        let stage = cx.debug_bounds("avatar-stage").expect("the image is shown").center();
        cx.simulate_mouse_down(stage, MouseButton::Left, none);
        cx.simulate_mouse_move(stage + gpui::point(px(70.), px(0.)), MouseButton::Left, none);
        cx.simulate_mouse_up(stage + gpui::point(px(70.), px(0.)), MouseButton::Left, none);
        cx.simulate_mouse_move(stage, None, none);
        dialog.read_with(cx, |dialog, _| assert_eq!(dialog.crop.part(), Part { x: 50, y: 0, side: 200 }));
        cx.simulate_keystrokes("right");
        dialog.read_with(cx, |dialog, _| assert!(dialog.crop.part().x > 50));
        cx.simulate_keystrokes("+");
        dialog.read_with(cx, |dialog, cx| {
            assert!(dialog.crop.zoom > 1.0 && dialog.crop.part().side < 200);
            assert!((dialog.zoom.read(cx).value().end() - dialog.crop.zoom).abs() < 0.02, "the slider follows");
        });
        let whole = cx.debug_bounds("avatar-whole").expect("the button is shown").center();
        cx.simulate_click(whole, none);
        assert_eq!(sent.take(), [None]);
        cx.run_until_parked();

        open(cx);
        cx.simulate_keystrokes("escape");
        assert!(sent.take().is_empty());
    }
}
