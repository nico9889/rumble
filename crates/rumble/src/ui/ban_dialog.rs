//! "Ban…" in the menu of a user: why, for how long, and what to ban.
//!
//! The server's own message for it bans for ever, and before Mumble 1.6 always the certificate together with the address.
//! For anything else rumble adds the ban to the server's list and kicks the user.

use std::net::IpAddr;
use std::rc::Rc;
use std::time::Duration;

use chrono::Utc;
use gpui::{div, prelude::*, px, App, Context, Entity, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogId;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::searchable_list::SearchableListItem;
use gpui_component::select::{Select, SelectEvent, SelectState};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, IndexPath, WindowExt};

use crate::net::{NetworkBridge, NewBan, StatsScope, LONGEST_BAN};
use crate::ui::roster::StatsArrived;
use crate::ui::{colors, RosterView};

const WIDTH: f32 = 440.0;

const HOUR: u64 = 60 * 60;
const DAY: u64 = 24 * HOUR;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Length {
    Forever,
    For(Duration),
    /// As many of the chosen unit as the user writes.
    Other,
}

/// A line of a list of choices.
#[derive(Clone)]
struct Choice<T> {
    label: &'static str,
    value: T,
}

impl<T: Clone + PartialEq + 'static> SearchableListItem for Choice<T> {
    type Value = T;

    fn title(&self) -> SharedString {
        self.label.into()
    }

    fn value(&self) -> &T {
        &self.value
    }
}

const LENGTHS: [Choice<Length>; 6] = [
    Choice { label: "Forever", value: Length::Forever },
    Choice { label: "1 hour", value: Length::For(Duration::from_secs(HOUR)) },
    Choice { label: "1 day", value: Length::For(Duration::from_secs(DAY)) },
    Choice { label: "1 week", value: Length::For(Duration::from_secs(7 * DAY)) },
    Choice { label: "30 days", value: Length::For(Duration::from_secs(30 * DAY)) },
    Choice { label: "Other", value: Length::Other },
];

/// In seconds.
const UNITS: [Choice<u64>; 4] = [
    Choice { label: "Minutes", value: 60 },
    Choice { label: "Hours", value: HOUR },
    Choice { label: "Days", value: DAY },
    Choice { label: "Weeks", value: 7 * DAY },
];

type Choices<T> = Entity<SelectState<Vec<Choice<T>>>>;

pub(crate) fn open_ban_dialog(window: &mut Window, cx: &mut App, session: u32, roster: Entity<RosterView>, net: Rc<NetworkBridge>) {
    let state = roster.read(cx).roster();
    let (Some(my_session), Some(user)) = (state.my_session, state.users.get(&session)) else { return };
    let target = Target { session, my_session, name: user.name.clone(), certificate: user.cert_hash.clone(), address: None };
    let title = SharedString::from(format!("Ban {}", user.name));
    // The answer has the address, for whoever may ban.
    net.request_user_stats(session, StatsScope::Everything);
    let dialog = cx.new(|cx| BanDialog::new(target, roster, net, window, cx));
    let content = dialog.clone();
    let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
        // The fields decide what Enter does.
        window_dialog.title(title.clone()).w(px(WIDTH)).child(content.clone()).on_ok(|_, _window, _cx| false)
    });
    dialog.update(cx, |dialog, cx| {
        dialog.id = Some(id);
        dialog.reason.update(cx, |reason, cx| reason.focus(window, cx));
    });
}

/// Who to ban, as they were when the dialog opened. They may leave while it is open, and the server gives their number to
/// the next one who comes.
struct Target {
    session: u32,
    /// The connection the dialog was opened in.
    my_session: u32,
    name: String,
    certificate: Option<String>,
    /// `None` until the server has told it.
    address: Option<IpAddr>,
}

/// How the ban is made.
#[derive(Debug, PartialEq, Eq)]
enum Request {
    /// With the server's own message.
    Whole { reason: String },
    /// Through the list. `None` for somebody who has left already.
    Listed { ban: NewBan, kick: Option<u32> },
}

struct BanDialog {
    id: Option<DialogId>,
    target: Target,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    reason: Entity<InputState>,
    length: Choices<Length>,
    amount: Entity<InputState>,
    unit: Choices<u64>,
    by_certificate: bool,
    by_address: bool,
    _subscriptions: Vec<Subscription>,
}

impl BanDialog {
    fn new(target: Target, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let first = Some(IndexPath::default());
        let reason = cx.new(|cx| InputState::new(window, cx).placeholder("Optional"));
        let length = cx.new(|cx| SelectState::new(LENGTHS.to_vec(), first, window, cx));
        let amount = cx.new(|cx| InputState::new(window, cx).default_value("1"));
        let unit = cx.new(|cx| SelectState::new(UNITS.to_vec(), Some(IndexPath::default().row(2)), window, cx));
        let mut subscriptions = vec![
            cx.subscribe(&roster, |dialog, _, StatsArrived { session, stats }, cx| {
                if *session == dialog.target.session && dialog.still_here(cx) {
                    let address = stats.client.as_ref().and_then(|client| client.address);
                    dialog.target.address = dialog.target.address.or(address);
                    cx.notify();
                }
            }),
            cx.observe(&roster, |_, _, cx| cx.notify()),
            cx.subscribe(&length, |_, _, _: &SelectEvent<_>, cx| cx.notify()),
            cx.subscribe(&unit, |_, _, _: &SelectEvent<_>, cx| cx.notify()),
        ];
        subscriptions.extend([&reason, &amount].map(|field| {
            cx.subscribe_in(field, window, |dialog, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => dialog.ban(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            })
        }));
        // An address is often shared by a home or a school, so it is the second choice.
        let by_certificate = target.certificate.is_some();
        Self { id: None, target, roster, net, reason, length, amount, unit, by_certificate, by_address: !by_certificate, _subscriptions: subscriptions }
    }

    fn still_here(&self, cx: &App) -> bool {
        let user = self.roster.read(cx).roster().users.get(&self.target.session);
        user.is_some_and(|user| user.name == self.target.name && user.cert_hash == self.target.certificate)
    }

    fn length(&self, cx: &App) -> Length {
        self.length.read(cx).selected_value().copied().unwrap_or(Length::Forever)
    }

    /// `None` is for ever.
    fn duration(&self, cx: &App) -> Result<Option<Duration>, &'static str> {
        match self.length(cx) {
            Length::Forever => Ok(None),
            Length::For(duration) => Ok(Some(duration)),
            Length::Other => {
                let unit = self.unit.read(cx).selected_value().copied().unwrap_or(DAY);
                let amount = self.amount.read(cx).value().trim().parse::<u32>().ok().filter(|amount| *amount > 0);
                let amount = amount.ok_or("The duration has to be a whole number greater than zero.")?;
                let duration = Duration::from_secs(u64::from(amount) * unit);
                if duration > LONGEST_BAN { Err("The server counts at most 68 years. Choose \u{201c}Forever\u{201d} instead.") } else { Ok(Some(duration)) }
            }
        }
    }

    /// The ban as chosen, or why it cannot be sent.
    fn request(&self, cx: &App) -> Result<Request, &'static str> {
        if self.roster.read(cx).roster().my_session != Some(self.target.my_session) {
            return Err("The connection has ended since you opened this window.");
        }
        if !self.by_certificate && !self.by_address {
            return Err("Choose what to ban.");
        }
        let duration = self.duration(cx)?;
        let reason = self.reason.read(cx).value().to_string();
        let still_here = self.still_here(cx);
        let everything = self.by_address && (self.by_certificate || self.target.certificate.is_none());
        if still_here && duration.is_none() && everything {
            return Ok(Request::Whole { reason });
        }
        let address = if self.by_address {
            Some(self.target.address.ok_or("The server hasn't told the address of this user yet.")?)
        } else {
            None
        };
        let certificate = self.target.certificate.clone().filter(|_| self.by_certificate);
        let ban = NewBan { address, certificate, name: self.target.name.clone(), reason, start: Utc::now(), duration };
        Ok(Request::Listed { ban, kick: still_here.then_some(self.target.session) })
    }

    fn ban(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.request(cx) {
            Ok(Request::Whole { reason }) => self.net.ban_user(self.target.session, reason),
            Ok(Request::Listed { ban, kick }) => self.net.add_ban(ban, kick),
            Err(_) => return,
        }
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }

    fn targets(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_certificate = self.target.certificate.is_some();
        let certificate = if has_certificate { "They can come back with a new certificate." } else { "This user has no certificate." };
        let address = match self.target.address {
            Some(address) => format!("{address}. It also shuts out others who share it, for instance at home or at school."),
            None => "It also shuts out others who share it, for instance at home or at school.".to_string(),
        };
        v_flex()
            .gap_2()
            .child(
                v_flex()
                    .gap_1()
                    .child(Checkbox::new("ban-certificate").label("Certificate").checked(self.by_certificate).disabled(!has_certificate).on_click(
                        cx.listener(|dialog, checked: &bool, _, cx| {
                            dialog.by_certificate = *checked;
                            cx.notify();
                        }),
                    ))
                    .child(hint(certificate, cx)),
            )
            .child(
                v_flex()
                    .gap_1()
                    .child(Checkbox::new("ban-address").label("Address").checked(self.by_address).on_click(cx.listener(|dialog, checked: &bool, _, cx| {
                        dialog.by_address = *checked;
                        cx.notify();
                    })))
                    .child(hint(address, cx)),
            )
    }
}

fn hint(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div().text_sm().text_color(cx.theme().muted_foreground).child(text.into())
}

fn field(label: &'static str, input: impl IntoElement) -> gpui::Div {
    v_flex().gap_1().child(div().text_sm().child(label)).child(input)
}

impl Render for BanDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.request(cx).err();
        let other = self.length(cx) == Length::Other;
        v_flex()
            .gap_3()
            .child(field("Reason", Input::new(&self.reason).aria_label("Reason")))
            .child(
                field("Duration", Select::new(&self.length).accessibility_label("Duration")).when(other, |el| {
                    el.child(
                        h_flex()
                            .gap_2()
                            .child(div().flex_1().min_w_0().child(Input::new(&self.amount).aria_label("Amount")))
                            .child(div().flex_1().min_w_0().child(Select::new(&self.unit).accessibility_label("Unit"))),
                    )
                }),
            )
            .child(self.targets(cx))
            .when(!self.still_here(cx), |el| el.child(hint(format!("{} has left. The ban counts when they come back.", self.target.name), cx)))
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|dialog, _, window, cx| dialog.close(window, cx))))
                    .child(Button::new("ban").danger().label("Ban").disabled(problem.is_some()).on_click(cx.listener(|dialog, _, window, cx| dialog.ban(window, cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::UserState;

    use super::*;
    use crate::net::{ClientDetails, UserStats, VoiceOptions};

    const BOB: u32 = 2;

    fn dialog<'a>(cx: &'a mut gpui::TestAppContext, certificate: Option<&str>) -> (Entity<BanDialog>, Entity<RosterView>, &'a mut gpui::VisualTestContext) {
        type Made = (Entity<BanDialog>, Entity<RosterView>);
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let net = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let made: Rc<RefCell<Option<Made>>> = Rc::default();
        let certificate = certificate.map(str::to_string);
        let (_root, cx) = {
            let made = made.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _| {
                    view.roster_mut().my_session = Some(1);
                    let bob = UserState { session: Some(BOB), name: Some("bob".into()), hash: certificate.clone(), ..Default::default() };
                    view.roster_mut().apply_user_state(&bob);
                });
                let target = Target { session: BOB, my_session: 1, name: "bob".into(), certificate, address: None };
                let dialog = cx.new(|cx| BanDialog::new(target, roster.clone(), net.clone(), window, cx));
                *made.borrow_mut() = Some((dialog.clone(), roster));
                Root::new(dialog, window, cx)
            })
        };
        let (dialog, roster) = made.borrow_mut().take().expect("the window was opened");
        (dialog, roster, cx)
    }

    fn tell_address(roster: &Entity<RosterView>, cx: &mut gpui::VisualTestContext) {
        let client = ClientDetails { address: "192.0.2.7".parse().ok(), ..Default::default() };
        let stats = UserStats { client: Some(client), ..Default::default() };
        roster.update(cx, |_, cx| cx.emit(StatsArrived { session: BOB, stats }));
    }

    #[gpui::test]
    async fn the_certificate_alone_goes_through_the_list(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Some("ab"));
        let request = |cx: &mut gpui::VisualTestContext| dialog.read_with(cx, |dialog, cx| dialog.request(cx));
        let Ok(Request::Listed { ban, kick }) = request(cx) else { panic!("not listed") };
        assert_eq!((ban.address, ban.certificate.as_deref(), ban.duration, kick), (None, Some("ab"), None, Some(BOB)));

        dialog.update(cx, |dialog, _| dialog.by_address = true);
        assert_eq!(request(cx), Ok(Request::Whole { reason: String::new() }), "the server does this by itself");

        dialog.update_in(cx, |dialog, window, cx| dialog.length.update(cx, |length, cx| length.set_selected_index(Some(IndexPath::default().row(1)), window, cx)));
        assert!(request(cx).is_err(), "the address is not known yet");
        tell_address(&roster, cx);
        let Ok(Request::Listed { ban, .. }) = request(cx) else { panic!("not listed") };
        assert_eq!((ban.address, ban.duration), ("192.0.2.7".parse().ok(), Some(Duration::from_secs(HOUR))));

        dialog.update(cx, |dialog, _| (dialog.by_address, dialog.by_certificate) = (false, false));
        assert!(request(cx).is_err());
    }

    #[gpui::test]
    async fn without_a_certificate_the_address_is_banned(cx: &mut gpui::TestAppContext) {
        let (dialog, _, cx) = dialog(cx, None);
        dialog.read_with(cx, |dialog, cx| assert_eq!(dialog.request(cx), Ok(Request::Whole { reason: String::new() })));
    }

    #[gpui::test]
    async fn who_has_left_is_banned_but_nobody_is_kicked(cx: &mut gpui::TestAppContext) {
        let (dialog, roster, cx) = dialog(cx, Some("ab"));
        roster.update(cx, |view, _| {
            view.roster_mut().apply_user_remove(BOB);
            // The number goes to somebody else.
            view.roster_mut().apply_user_state(&UserState { session: Some(BOB), name: Some("eve".into()), ..Default::default() });
        });
        tell_address(&roster, cx);
        dialog.read_with(cx, |dialog, cx| {
            assert!(matches!(dialog.request(cx), Ok(Request::Listed { kick: None, .. })));
            assert_eq!(dialog.target.address, None, "that was eve's");
        });
        roster.update(cx, |view, _| view.roster_mut().my_session = Some(9));
        dialog.read_with(cx, |dialog, cx| assert!(dialog.request(cx).is_err(), "another connection"));
    }

    #[gpui::test]
    async fn another_duration_is_a_number_with_its_unit(cx: &mut gpui::TestAppContext) {
        let (dialog, _, cx) = dialog(cx, Some("ab"));
        dialog.update_in(cx, |dialog, window, cx| dialog.length.update(cx, |length, cx| length.set_selected_index(Some(IndexPath::default().row(5)), window, cx)));
        let mut duration = |amount: &str| {
            let amount = amount.to_string();
            dialog.update_in(cx, |dialog, window, cx| {
                dialog.amount.update(cx, |field, cx| field.set_value(amount, window, cx));
                dialog.duration(cx).ok()
            })
        };
        assert_eq!(duration("3"), Some(Some(Duration::from_secs(3 * DAY))));
        assert_eq!((duration("0"), duration("-1"), duration(""), duration("99999")), (None, None, None, None));
    }
}
