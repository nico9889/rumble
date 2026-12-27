//! A field for a number of the settings, the same in the Settings window and in the audio wizard.
//!
//! `gpui_component::setting::SettingField::number_input` does not fit: its buttons step the shown number by 1 without
//! limits and without telling anybody, because it gives its `InputState` neither step nor range (read in its source).

use std::ops::RangeInclusive;
use std::rc::Rc;

use gpui::{prelude::*, App, Context, Entity, SharedString, Subscription, Window};
use gpui_component::input::{InputEvent, InputState, NumberInput};
use gpui_component::Disableable;

type WriteSetting = Rc<dyn Fn(f64, &mut App)>;

/// While the user types, each number within the range is applied and the rest is left alone: it may be the beginning of a
/// number, as the 6 of 64000. Leaving the field or pressing Enter corrects it. So the setting is valid at any moment, also
/// if the window closes with an unfinished number in the field.
pub(crate) struct NumberField {
    input: Entity<InputState>,
    range: RangeInclusive<f64>,
    /// The setting when the field last showed or changed it.
    value: f64,
    disabled: bool,
    read: Rc<dyn Fn(&App) -> f64>,
    write: WriteSetting,
    _subscription: Subscription,
}

impl NumberField {
    /// `read` and `write` are the setting. `write` only gets numbers within `range`, and may round them.
    pub(crate) fn new(
        range: RangeInclusive<f64>,
        step: f64,
        read: impl Fn(&App) -> f64 + 'static,
        write: impl Fn(f64, &mut App) + 'static,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // With a range the buttons and the arrow keys stay within it. They report a change like typing does.
        let input = cx.new(|cx| InputState::new(window, cx).step(step).min(*range.start()).max(*range.end()));
        let subscription = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, window, cx| this.on_input(event, window, cx));
        let value = read(cx);
        let this = Self { input, range, value, disabled: false, read: Rc::new(read), write: Rc::new(write), _subscription: subscription };
        // Not `default_value`: that text would only be there from the second time the field is drawn.
        this.show_value(window, cx);
        this
    }

    pub(crate) fn set_disabled(&mut self, disabled: bool) {
        self.disabled = disabled;
    }

    fn on_input(&mut self, event: &InputEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.disabled {
            // It may still lose the focus it had, and shows a value that is not the user's to change.
            return;
        }
        let typed = self.input.read(cx).value().trim().parse::<f64>().ok().filter(|typed| typed.is_finite());
        match event {
            InputEvent::Change => {
                if let Some(typed) = typed.filter(|typed| self.range.contains(typed)) {
                    self.apply(typed, cx);
                }
            }
            InputEvent::Blur | InputEvent::PressEnter { .. } => {
                if let Some(typed) = typed {
                    self.apply(typed.clamp(*self.range.start(), *self.range.end()), cx);
                }
                self.show_value(window, cx);
            }
            InputEvent::Focus => {}
        }
    }

    fn apply(&mut self, value: f64, cx: &mut Context<Self>) {
        if value != self.value {
            (self.write)(value, cx);
            self.value = (self.read)(cx);
        }
    }

    fn show_value(&self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.value.to_string();
        if self.input.read(cx).value() != text {
            self.input.update(cx, |input, cx| input.set_value(SharedString::from(text), window, cx));
        }
    }
}

impl Render for NumberField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let current = (self.read)(cx);
        if current != self.value || self.disabled {
            // Changed elsewhere, or locked, perhaps with an unfinished number in it.
            self.value = current;
            self.show_value(window, cx);
        }
        NumberInput::new(&self.input).disabled(self.disabled).w_full()
    }
}

/// `value` as the number a person would write: 0.3 and not 0.30000001192092896, which is what a plain conversion shows.
pub(crate) fn as_written(value: f32) -> f64 {
    value.to_string().parse().unwrap_or(f64::from(value))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui::{div, Focusable, TestAppContext, VisualTestContext};
    use gpui_component::Root;

    use super::*;

    /// The setting, and all the values it was given.
    #[derive(Clone)]
    struct Setting(Rc<RefCell<Vec<f64>>>);

    impl Setting {
        fn given(&self) -> Vec<f64> {
            self.0.borrow()[1..].to_vec()
        }
    }

    struct Form(Entity<NumberField>);

    impl Render for Form {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    fn open(cx: &mut TestAppContext, range: RangeInclusive<f64>, initial: f64, stored: fn(f64) -> f64) -> (Setting, Entity<NumberField>, &mut VisualTestContext) {
        cx.update(gpui_component::init);
        let setting = Setting(Rc::new(RefCell::new(vec![initial])));
        let holder = Rc::new(RefCell::new(None));
        let (_, cx) = cx.add_window_view({
            let (setting, holder) = (setting.clone(), holder.clone());
            move |window, cx| {
                let (read, write) = (setting.clone(), setting);
                let field = cx.new(|cx| {
                    let read = move |_: &App| *read.0.borrow().last().unwrap();
                    NumberField::new(range, 1.0, read, move |value, _| write.0.borrow_mut().push(stored(value)), window, cx)
                });
                *holder.borrow_mut() = Some(field.clone());
                let form = cx.new(|_| Form(field));
                // Only a field of the active window notices that it loses the focus.
                window.activate_window();
                Root::new(form, window, cx)
            }
        });
        let field: Entity<NumberField> = holder.borrow_mut().take().unwrap();
        (setting, field, cx)
    }

    /// Focuses the field and types `text` in place of what it has.
    fn retype(field: &Entity<NumberField>, text: &str, cx: &mut VisualTestContext) {
        cx.update(|window, cx| field.read(cx).input.clone().update(cx, |input, cx| input.focus(window, cx)));
        cx.run_until_parked();
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input(text);
        cx.run_until_parked();
    }

    fn text(field: &Entity<NumberField>, cx: &mut VisualTestContext) -> String {
        field.read_with(cx, |field, cx| field.input.read(cx).value().to_string())
    }

    #[gpui::test]
    fn typing_is_not_rewritten_and_only_valid_numbers_are_applied(cx: &mut TestAppContext) {
        let (setting, field, cx) = open(cx, 8_000.0..=192_000.0, 40_000.0, |v| v);
        assert_eq!(text(&field, cx), "40000");

        retype(&field, "64000", cx);
        assert_eq!(text(&field, cx), "64000");
        assert_eq!(setting.given(), [64_000.0], "6, 64, 640 and 6400 are not bitrates");
    }

    #[gpui::test]
    fn enter_and_leaving_the_field_correct_the_number(cx: &mut TestAppContext) {
        let (setting, field, cx) = open(cx, 8_000.0..=192_000.0, 40_000.0, |v| v);

        retype(&field, "7", cx);
        assert_eq!((text(&field, cx).as_str(), setting.given()), ("7", vec![]), "it may be the beginning of a number");
        cx.simulate_keystrokes("enter");
        assert_eq!((text(&field, cx).as_str(), setting.given()), ("8000", vec![8_000.0]));

        retype(&field, "999999", cx);
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(text(&field, cx), "192000");
        assert_eq!(setting.given().last(), Some(&192_000.0));

        retype(&field, "", cx);
        cx.update(|window, cx| {
            assert!(field.read(cx).input.focus_handle(cx).is_focused(window));
            window.blur(cx);
        });
        cx.run_until_parked();
        assert_eq!(text(&field, cx), "192000", "an empty field gets the setting back");
    }

    /// A setting stored as an `f32` or an integer does not hold exactly what was typed.
    #[gpui::test]
    fn a_rounded_setting_does_not_change_the_text_while_typing(cx: &mut TestAppContext) {
        let (setting, field, cx) = open(cx, 0.0..=1.0, 0.5, |v| as_written(v as f32));
        retype(&field, "0.35", cx);
        assert_eq!(text(&field, cx), "0.35");
        assert_eq!(setting.given().last(), Some(&0.35));

        let (setting, field, cx) = open(cx, 1.0..=1000.0, 20.0, f64::trunc);
        retype(&field, "10.5", cx);
        assert_eq!(text(&field, cx), "10.5");
        cx.simulate_keystrokes("enter");
        assert_eq!((text(&field, cx).as_str(), setting.given().last()), ("10", Some(&10.0)));
    }

    #[gpui::test]
    fn a_change_from_elsewhere_is_shown(cx: &mut TestAppContext) {
        let (setting, field, cx) = open(cx, 1.0..=100.0, 20.0, |v| v);
        setting.0.borrow_mut().push(30.0);
        field.update(cx, |_, cx| cx.notify());
        cx.run_until_parked();
        assert_eq!(text(&field, cx), "30");
        assert_eq!(setting.given(), [30.0], "showing it does not write it");
    }

    #[gpui::test]
    fn a_locked_field_shows_the_setting_and_does_not_write(cx: &mut TestAppContext) {
        let (setting, field, cx) = open(cx, 10.0..=100.0, 20.0, |v| v);
        retype(&field, "7", cx);
        field.update(cx, |field, cx| {
            field.set_disabled(true);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(text(&field, cx), "20", "the unfinished number is gone");

        cx.simulate_input("5");
        cx.simulate_keystrokes("up enter");
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!((text(&field, cx).as_str(), setting.given()), ("20", vec![]));
    }
}
