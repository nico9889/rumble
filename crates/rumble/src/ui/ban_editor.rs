//! Adding a ban by hand, or changing one of the server's list.

use std::rc::Rc;

use chrono::Utc;
use gpui::{div, prelude::*, px, App, Context, Div, Entity, SharedString, Subscription, Window};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogId;
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, WindowExt};

use crate::identity::format_local;
use crate::net::{Ban, BanChange, NetworkBridge, NewBan};
use crate::ui::ban_length::{BanLength, LengthEvent, LengthPicker};
use crate::ui::{colors, RosterView};

const WIDTH: f32 = 460.0;

/// The server names a certificate by its SHA-1.
const CERTIFICATE_DIGITS: usize = 40;

/// Opens the editor of `original`, or of a new ban.
pub(crate) fn open_ban_editor(original: Option<Ban>, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    let title = if original.is_some() { "Edit ban" } else { "Add ban" };
    let editor = cx.new(|cx| BanEditor::new(original, roster, net, window, cx));
    let content = editor.clone();
    let id = window.open_dialog(cx, move |dialog, _window, _cx| {
        // The fields decide what Enter does.
        dialog.title(title).w(px(WIDTH)).child(content.clone()).on_ok(|_, _window, _cx| false)
    });
    editor.update(cx, |editor, cx| {
        editor.id = Some(id);
        editor.address.update(cx, |address, cx| address.focus(window, cx));
    });
}

struct BanEditor {
    id: Option<DialogId>,
    original: Option<Ban>,
    /// The connection the editor was opened in.
    my_session: Option<u32>,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    address: Entity<InputState>,
    certificate: Entity<InputState>,
    name: Entity<InputState>,
    reason: Entity<InputState>,
    length: Entity<LengthPicker>,
    _subscriptions: Vec<Subscription>,
}

impl BanEditor {
    fn new(original: Option<Ban>, roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let text = |read: fn(&Ban) -> String| original.as_ref().map(read).unwrap_or_default();
        let texts = [
            text(|ban| ban.address().map(|address| address.to_string()).unwrap_or_default()),
            text(|ban| ban.certificate().unwrap_or_default().to_string()),
            text(|ban| ban.name().to_string()),
            text(|ban| ban.reason().to_string()),
        ];
        let fields = texts.map(|text| cx.new(|cx| InputState::new(window, cx).default_value(text)));
        let present_end = original.as_ref().and_then(Ban::end).map(|end| format!("Until {}", format_local(end)).into());
        let length = cx.new(|cx| LengthPicker::new(present_end, window, cx));
        let mut subscriptions = vec![
            cx.observe(&roster, |_, _, cx| cx.notify()),
            cx.subscribe_in(&length, window, |editor, _, event, window, cx| match event {
                LengthEvent::Changed => cx.notify(),
                LengthEvent::Confirmed => editor.save(window, cx),
            }),
        ];
        subscriptions.extend(fields.iter().map(|field| {
            cx.subscribe_in(field, window, |editor, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => editor.save(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            })
        }));
        let my_session = roster.read(cx).roster().my_session;
        let [address, certificate, name, reason] = fields;
        Self { id: None, original, my_session, roster, net, address, certificate, name, reason, length, _subscriptions: subscriptions }
    }

    /// The ban as written, or why it cannot be sent.
    fn ban(&self, cx: &App) -> Result<NewBan, &'static str> {
        if self.my_session.is_none() || self.roster.read(cx).roster().my_session != self.my_session {
            return Err("The connection has ended since you opened this window.");
        }
        let text = |field: &Entity<InputState>| field.read(cx).value().trim().to_string();
        let address = Some(text(&self.address)).filter(|address| !address.is_empty()).map(|address| address.parse()).transpose();
        let address = address.map_err(|_| "The address has to be like 192.0.2.7, or 192.0.2.0/24 for a range. A range needs at least /8.")?;
        let certificate = text(&self.certificate).replace([':', ' '], "").to_lowercase();
        if !certificate.is_empty() && (certificate.len() != CERTIFICATE_DIGITS || !certificate.bytes().all(|digit| digit.is_ascii_hexdigit())) {
            return Err("The fingerprint of a certificate has 40 digits, from 0 to 9 and from a to f.");
        }
        let certificate = Some(certificate).filter(|certificate| !certificate.is_empty());
        if address.is_none() && certificate.is_none() {
            return Err("A ban needs an address or a certificate.");
        }
        let now = Utc::now();
        let present = self.original.as_ref();
        let (start, duration) = match self.length.read(cx).length(cx)? {
            BanLength::Unchanged => (present.and_then(Ban::start).unwrap_or(now), present.and_then(Ban::duration)),
            BanLength::Forever => (present.and_then(Ban::start).unwrap_or(now), None),
            BanLength::For(duration) => (now, Some(duration)),
        };
        Ok(NewBan { address, certificate, name: text(&self.name), reason: text(&self.reason), start, duration })
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(ban) = self.ban(cx) else { return };
        let new = Ban::from(ban);
        self.net.change_bans(match self.original.clone() {
            Some(old) => BanChange::Replace { old, new },
            None => BanChange::Add { ban: new, kick: None },
        });
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }
}

fn labeled(label: &'static str, input: impl IntoElement, hint: Option<&'static str>, cx: &App) -> Div {
    let hint = hint.map(|hint| div().text_sm().text_color(cx.theme().muted_foreground).child(hint));
    v_flex().gap_1().child(div().text_sm().child(label)).child(input).children(hint)
}

impl Render for BanEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let empty = self.address.read(cx).value().is_empty() && self.certificate.read(cx).value().is_empty();
        let ban = self.ban(cx);
        let ready = ban.is_ok();
        // Nothing is wrong yet with an editor that was only opened.
        let problem = ban.err().filter(|_| !(empty && self.original.is_none())).map(SharedString::from);
        let counted_from_now = self.original.is_some() && matches!(self.length.read(cx).length(cx), Ok(BanLength::For(_)));
        let field = |label, state: &Entity<InputState>, hint| labeled(label, Input::new(state).aria_label(label), hint, cx);
        v_flex()
            .gap_3()
            .child(field("Address", &self.address, Some("Add /24 to an IPv4 address for a range of 256.")))
            .child(field("Certificate", &self.certificate, Some("The SHA-1 fingerprint.")))
            .child(field("Name", &self.name, None))
            .child(field("Reason", &self.reason, None))
            .child(labeled("Duration", self.length.clone(), counted_from_now.then_some("Counted from now."), cx))
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|editor, _, window, cx| editor.close(window, cx))))
                    .child(Button::new("save").primary().label("Save").disabled(!ready).on_click(cx.listener(|editor, _, window, cx| editor.save(window, cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::Duration;

    use gpui_component::Root;

    use super::*;
    use crate::net::VoiceOptions;

    fn editor(cx: &mut gpui::TestAppContext, original: Option<Ban>) -> (Entity<BanEditor>, &mut gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let net = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let made: Rc<RefCell<Option<Entity<BanEditor>>>> = Rc::default();
        let (_root, cx) = {
            let made = made.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _| view.roster_mut().my_session = Some(1));
                let editor = cx.new(|cx| BanEditor::new(original, roster, net.clone(), window, cx));
                *made.borrow_mut() = Some(editor.clone());
                Root::new(editor, window, cx)
            })
        };
        let editor = made.borrow_mut().take().expect("the window was opened");
        (editor, cx)
    }

    #[gpui::test]
    async fn a_new_ban_needs_an_address_or_a_certificate(cx: &mut gpui::TestAppContext) {
        let (editor, cx) = editor(cx, None);
        let mut ban = |address: &str, certificate: &str| {
            editor.update_in(cx, |editor, window, cx| {
                for (field, text) in [(editor.address.clone(), address), (editor.certificate.clone(), certificate)] {
                    field.update(cx, |field, cx| field.set_value(text.to_string(), window, cx));
                }
                editor.ban(cx).ok()
            })
        };
        assert_eq!(ban("", ""), None);
        assert_eq!(ban("bob", ""), None);
        assert_eq!(ban("192.0.2.0/24", "").and_then(|ban| ban.address), "192.0.2.0/24".parse().ok());
        assert_eq!(ban("", "ab"), None, "too short");
        let written = ["AB"; 20].join(":");
        assert_eq!(ban("", &written).and_then(|ban| ban.certificate), Some("ab".repeat(20)), "as the server writes it");
    }

    #[gpui::test]
    async fn an_edited_ban_keeps_its_end_unless_another_is_chosen(cx: &mut gpui::TestAppContext) {
        let start = "2026-12-22T10:00:01Z".parse().unwrap();
        let original = NewBan { address: "192.0.2.7".parse().ok(), certificate: None, name: "bob".into(), reason: "spam".into(), start, duration: Some(Duration::from_secs(61)) };
        let (editor, cx) = editor(cx, Some(original.clone().into()));
        assert_eq!(editor.read_with(cx, |editor, cx| editor.ban(cx)), Ok(original.clone()), "also when it is no whole number of minutes");

        let mut choose = |label: &'static str| {
            editor.update_in(cx, |editor, window, cx| {
                editor.length.update(cx, |length, cx| length.choose(label, "", window, cx));
                editor.ban(cx).unwrap()
            })
        };
        assert_eq!(choose("Forever"), NewBan { duration: None, ..original });
        let ban = choose("1 hour");
        assert!(ban.start > start && ban.duration == Some(Duration::from_secs(3600)), "from now");
    }
}
