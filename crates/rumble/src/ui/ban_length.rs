//! How long a ban lasts: a choice of usual lengths, or a number with its unit.

use std::time::Duration;

use gpui::{div, prelude::*, App, Context, Entity, EventEmitter, SharedString, Subscription, Window};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::searchable_list::SearchableListItem;
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::{h_flex, v_flex, IndexPath};

use crate::net::LONGEST_BAN;

const MINUTE: u64 = 60;
const HOUR: u64 = 60 * MINUTE;
const DAY: u64 = 24 * HOUR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BanLength {
    /// The end that the ban already has.
    Unchanged,
    Forever,
    For(Duration),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Choice {
    Length(BanLength),
    /// As many of the chosen unit as the user writes.
    Other,
}

/// A line of a list of choices.
#[derive(Clone)]
struct Line<T> {
    label: SharedString,
    value: T,
}

impl<T> Line<T> {
    fn new(label: impl Into<SharedString>, value: T) -> Self {
        Self { label: label.into(), value }
    }
}

impl<T: Clone + PartialEq + 'static> SearchableListItem for Line<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.clone()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

type Lines<T> = Entity<SelectState<Vec<Line<T>>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LengthEvent {
    Changed,
    /// Enter in the number.
    Confirmed,
}

pub(crate) struct LengthPicker {
    choice: Lines<Choice>,
    amount: Entity<InputState>,
    /// In seconds.
    unit: Lines<u64>,
    _subscriptions: [Subscription; 3],
}

impl EventEmitter<LengthEvent> for LengthPicker {}

impl LengthPicker {
    /// `present_end` describes when the ban ends now, which is then the first choice.
    pub fn new(present_end: Option<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let usual = |label, seconds| Line::new(label, Choice::Length(BanLength::For(Duration::from_secs(seconds))));
        let mut choices: Vec<_> = present_end.map(|end| Line::new(end, Choice::Length(BanLength::Unchanged))).into_iter().collect();
        choices.extend([
            Line::new("Forever", Choice::Length(BanLength::Forever)),
            usual("1 hour", HOUR),
            usual("1 day", DAY),
            usual("1 week", 7 * DAY),
            usual("30 days", 30 * DAY),
            Line::new("Other", Choice::Other),
        ]);
        let units = vec![Line::new("Minutes", MINUTE), Line::new("Hours", HOUR), Line::new("Days", DAY), Line::new("Weeks", 7 * DAY)];
        let days = units.iter().position(|unit| unit.value == DAY).map(|row| IndexPath::default().row(row));
        let choice = cx.new(|cx| SelectState::new(choices, Some(IndexPath::default()), window, cx));
        let amount = cx.new(|cx| InputState::new(window, cx).default_value("1"));
        let unit = cx.new(|cx| SelectState::new(units, days, window, cx));
        let subscriptions = [
            cx.subscribe(&choice, |_, _, _: &SelectEvent<_>, cx| Self::changed(cx)),
            cx.subscribe(&unit, |_, _, _: &SelectEvent<_>, cx| Self::changed(cx)),
            cx.subscribe(&amount, |_, _, event: &InputEvent, cx| match event {
                InputEvent::Change => Self::changed(cx),
                InputEvent::PressEnter { .. } => cx.emit(LengthEvent::Confirmed),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
        ];
        Self { choice, amount, unit, _subscriptions: subscriptions }
    }

    fn changed(cx: &mut Context<Self>) {
        cx.emit(LengthEvent::Changed);
        cx.notify();
    }

    fn choice(&self, cx: &App) -> Choice {
        self.choice.read(cx).selected_value().copied().unwrap_or(Choice::Length(BanLength::Forever))
    }

    /// The length as chosen, or what is wrong with the number.
    pub fn length(&self, cx: &App) -> Result<BanLength, &'static str> {
        if let Choice::Length(length) = self.choice(cx) {
            return Ok(length);
        }
        let unit = self.unit.read(cx).selected_value().copied().unwrap_or(DAY);
        let amount = self.amount.read(cx).value().trim().parse::<u32>().ok().filter(|amount| *amount > 0);
        let amount = amount.ok_or("The duration has to be a whole number greater than zero.")?;
        let duration = Duration::from_secs(u64::from(amount) * unit);
        if duration > LONGEST_BAN { Err("A ban lasts at most 68 years. Choose \u{201c}Forever\u{201d} instead.") } else { Ok(BanLength::For(duration)) }
    }

    #[cfg(test)]
    pub fn choose(&mut self, label: &str, amount: &str, window: &mut Window, cx: &mut Context<Self>) {
        let labels = ["Forever", "1 hour", "1 day", "1 week", "30 days", "Other"];
        let row = labels.iter().position(|known| *known == label).expect("a length of the list");
        let unchanged = self.choice.update(cx, |choice, cx| {
            choice.set_selected_index(Some(IndexPath::default()), window, cx);
            choice.selected_value() == Some(&Choice::Length(BanLength::Unchanged))
        });
        let row = IndexPath::default().row(row + usize::from(unchanged));
        self.choice.update(cx, |choice, cx| choice.set_selected_index(Some(row), window, cx));
        self.amount.update(cx, |field, cx| field.set_value(amount.to_string(), window, cx));
    }
}

impl Render for LengthPicker {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let other = self.choice(cx) == Choice::Other;
        v_flex().gap_1().child(Select::new(&self.choice).accessibility_label("Duration")).when(other, |el| {
            el.child(
                h_flex()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(Input::new(&self.amount).aria_label("Amount")))
                    .child(div().flex_1().min_w_0().child(Select::new(&self.unit).accessibility_label("Unit"))),
            )
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[gpui::test]
    async fn another_length_is_a_number_with_its_unit(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let (picker, cx) = cx.add_window_view(|window, cx| LengthPicker::new(Some("Until tomorrow".into()), window, cx));
        assert_eq!(picker.read_with(cx, |picker, cx| picker.length(cx)), Ok(BanLength::Unchanged));
        let mut length = |label, amount| {
            picker.update_in(cx, |picker, window, cx| {
                picker.choose(label, amount, window, cx);
                picker.length(cx).ok()
            })
        };
        assert_eq!(length("Forever", ""), Some(BanLength::Forever));
        assert_eq!(length("1 hour", ""), Some(BanLength::For(Duration::from_secs(HOUR))));
        assert_eq!(length("Other", "3"), Some(BanLength::For(Duration::from_secs(3 * DAY))));
        for wrong in ["0", "-1", "", "99999"] {
            assert_eq!(length("Other", wrong), None, "{wrong}");
        }
    }
}
