//! "Registered users" in the Server menu: whose names belong to a certificate.
//!
//! A change is sent at once, and the server's answer shows what became of it (`planning/WP-R12-moderation.md`, D-3).

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, Subscription, Window};
use gpui_component::button::{Button, ButtonVariant, ButtonVariants};
use gpui_component::dialog::{DialogButtonProps, DialogId};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::table::{Column, ColumnSort};
use gpui_component::{h_flex, v_flex, ActiveTheme, Disableable, WindowExt};

use crate::identity::format_local;
use crate::net::{NetworkBridge, RegisteredUser, RegistrationChange};
use crate::state::Roster;
use crate::ui::records_table::{Cell, Record, RecordOpened, Records, RecordsPanel};
use crate::ui::roster::RegisteredUsersArrived;
use crate::ui::{colors, RosterView};

const WIDTH: f32 = 640.0;
const RENAME_WIDTH: f32 = 420.0;

pub fn open_registered_users(roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    net.request_registered_users();
    let list = cx.new(|cx| UserList::new(roster, net, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        // Enter in the search must not close the list.
        dialog.title("Registered users").w(px(WIDTH)).child(list.clone()).on_ok(|_, _window, _cx| false)
    });
}

struct UserList {
    panel: Entity<RecordsPanel<RegisteredUser>>,
    net: Rc<NetworkBridge>,
    _subscriptions: [Subscription; 3],
}

impl UserList {
    fn new(roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let columns = vec![
            Column::new("name", "Name").width(px(220.0)),
            Column::new("seen", "Last seen").width(px(160.0)),
            Column::new("channel", "Last channel").width(px(200.0)),
        ];
        let records = Records::new(columns, Some((0, ColumnSort::Ascending)), "No registered users");
        let panel = cx.new(|cx| RecordsPanel::new("Registered users", records, roster.clone(), window, cx));
        let subscriptions = [
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe_in(&panel, window, |list, _, _: &RecordOpened, window, cx| list.rename(window, cx)),
            cx.subscribe(&roster, |list, view, RegisteredUsersArrived(users), cx| {
                let records = users.iter().cloned().map(|user| record(user, view.read(cx).roster())).collect();
                list.panel.update(cx, |panel, cx| panel.set_records(records, cx));
            }),
        ];
        Self { panel, net, _subscriptions: subscriptions }
    }

    fn rename(&self, window: &mut Window, cx: &mut Context<Self>) {
        let panel = self.panel.read(cx);
        let selected = panel.selected(cx);
        let ([user], true) = (selected.as_slice(), panel.is_ready(cx)) else { return };
        let user = RegisteredUser::clone(user);
        let (panel, net) = (self.panel.clone(), self.net.clone());
        let title = format!("Rename {}", user.name);
        let dialog = cx.new(|cx| RenameDialog::new(user, panel, net, window, cx));
        let content = dialog.clone();
        let id = window.open_dialog(cx, move |window_dialog, _window, _cx| {
            // The field decides what Enter does.
            window_dialog.title(title.clone()).w(px(RENAME_WIDTH)).child(content.clone()).on_ok(|_, _window, _cx| false)
        });
        dialog.update(cx, |dialog, cx| {
            dialog.id = Some(id);
            dialog.name.update(cx, |name, cx| name.focus(window, cx));
        });
    }

    fn remove(&self, window: &mut Window, cx: &mut Context<Self>) {
        let users = self.panel.read(cx).selected(cx);
        let title = match users.as_slice() {
            [] => return,
            [user] => format!("Remove the registration of {}?", user.name),
            users => format!("Remove the registrations of {} users?", users.len()),
        };
        let ids: Vec<u32> = users.iter().map(|user| user.id).collect();
        let (panel, net) = (self.panel.clone(), self.net.clone());
        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let (panel, net, ids) = (panel.clone(), net.clone(), ids.clone());
            alert
                .title(title.clone())
                .description("Others can then take the name. Rights given to the user alone are lost.")
                .button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true))
                .on_ok(move |_, _window, cx| {
                    if panel.read(cx).is_connected(cx) {
                        panel.update(cx, |panel, cx| panel.clear_refusal(cx));
                        net.change_registration(RegistrationChange::Remove(ids.clone()));
                    }
                    true
                })
        });
    }
}

fn record(user: RegisteredUser, roster: &Roster) -> Record<RegisteredUser> {
    let seen = user.last_seen.map_or(Cell::number("Unknown", i64::MIN), |seen| Cell::number(format_local(seen), seen.timestamp()));
    let channel = user.last_channel.and_then(|id| roster.channel_display_name(id)).unwrap_or_default().to_string();
    let cells = vec![Cell::text(user.name.clone()), seen, Cell::text(channel)];
    let id = user.id;
    Record::new(user, id, cells)
}

impl Render for UserList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.panel.read(cx).is_ready(cx);
        let selected = self.panel.read(cx).selected(cx).len();
        v_flex().gap_3().child(self.panel.clone()).child(
            h_flex()
                .justify_end()
                .gap_2()
                .child(Button::new("rename-user").label("Rename…").disabled(!ready || selected != 1).on_click(cx.listener(|list, _, window, cx| list.rename(window, cx))))
                .child(Button::new("remove-user").label("Remove…").disabled(!ready || selected == 0).on_click(cx.listener(|list, _, window, cx| list.remove(window, cx)))),
        )
    }
}

struct RenameDialog {
    id: Option<DialogId>,
    user: RegisteredUser,
    panel: Entity<RecordsPanel<RegisteredUser>>,
    net: Rc<NetworkBridge>,
    name: Entity<InputState>,
    _subscriptions: [Subscription; 2],
}

impl RenameDialog {
    fn new(user: RegisteredUser, panel: Entity<RecordsPanel<RegisteredUser>>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(user.name.clone()));
        let subscriptions = [
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe_in(&name, window, |dialog, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => cx.notify(),
                InputEvent::PressEnter { .. } => dialog.save(window, cx),
                InputEvent::Focus | InputEvent::Blur => {}
            }),
        ];
        Self { id: None, user, panel, net, name, _subscriptions: subscriptions }
    }

    /// The new name, or why it cannot be sent.
    fn new_name(&self, cx: &App) -> Result<String, &'static str> {
        let panel = self.panel.read(cx);
        if !panel.is_connected(cx) {
            return Err("The connection has ended since you opened this window.");
        }
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return Err("The name can't be empty.");
        }
        // The server refuses it without a word.
        let taken = |other: &RegisteredUser| other.id != self.user.id && other.name.to_lowercase() == name.to_lowercase();
        if panel.values(cx).any(taken) {
            return Err("Another registered user has this name.");
        }
        Ok(name)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(name) = self.new_name(cx) else { return };
        if name != self.user.name {
            self.panel.update(cx, |panel, cx| panel.clear_refusal(cx));
            self.net.change_registration(RegistrationChange::Rename { id: self.user.id, name });
        }
        self.close(window, cx);
    }

    fn close(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(id) = self.id {
            window.close_dialog_by_id(id, cx);
        }
    }
}

impl Render for RenameDialog {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = self.new_name(cx).err();
        v_flex()
            .gap_3()
            .child(Input::new(&self.name).aria_label("Name"))
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(Button::new("cancel").label("Cancel").on_click(cx.listener(|dialog, _, window, cx| dialog.close(window, cx))))
                    .child(Button::new("save").primary().label("Rename").disabled(problem.is_some()).on_click(cx.listener(|dialog, _, window, cx| dialog.save(window, cx)))),
            )
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use gpui_component::Root;

    use super::*;
    use crate::net::VoiceOptions;

    fn user(id: u32, name: &str) -> RegisteredUser {
        RegisteredUser { id, name: name.into(), last_seen: None, last_channel: None }
    }

    #[gpui::test]
    async fn the_list_belongs_to_its_connection(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let net = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        type Made = (Entity<UserList>, Entity<RosterView>);
        let made: Rc<RefCell<Option<Made>>> = Rc::default();
        let (_root, cx) = {
            let (made, net) = (made.clone(), net.clone());
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _| view.roster_mut().my_session = Some(1));
                let list = cx.new(|cx| UserList::new(roster.clone(), net, window, cx));
                *made.borrow_mut() = Some((list.clone(), roster));
                Root::new(list, window, cx)
            })
        };
        let (list, roster) = made.borrow_mut().take().expect("the window was opened");
        let panel = list.read_with(cx, |list, _| list.panel.clone());
        assert!(!panel.read_with(cx, |panel, cx| panel.is_ready(cx)));

        roster.update(cx, |_, cx| cx.emit(RegisteredUsersArrived(vec![user(3, "bob"), user(4, "Amy")])));
        cx.run_until_parked();
        panel.update(cx, |panel, cx| panel.select([0], cx));
        let selected = |cx: &mut gpui::VisualTestContext| panel.read_with(cx, |panel, cx| panel.selected(cx).iter().map(|user| user.id).collect::<Vec<_>>());
        assert_eq!(selected(cx), [4], "sorted by name");
        roster.update(cx, |_, cx| cx.emit(RegisteredUsersArrived(vec![user(2, "aaron"), user(4, "Amy")])));
        cx.run_until_parked();
        assert_eq!(selected(cx), [4], "still the same user in a newer list");

        let dialog = cx.update(|window, cx| cx.new(|cx| RenameDialog::new(user(4, "Amy"), panel.clone(), net, window, cx)));
        let mut rename = |name: &str| {
            let name = name.to_string();
            dialog.update_in(cx, |dialog, window, cx| {
                dialog.name.update(cx, |field, cx| field.set_value(name, window, cx));
                dialog.new_name(cx).ok()
            })
        };
        assert_eq!((rename(" "), rename("Aaron"), rename("amy ")), (None, None, Some("amy".into())));

        roster.update(cx, |view, cx| {
            view.roster_mut().my_session = Some(2);
            cx.emit(RegisteredUsersArrived(Vec::new()));
        });
        cx.run_until_parked();
        assert_eq!(selected(cx), [4], "the list of another server does not take its place");
        assert!(!panel.read_with(cx, |panel, cx| panel.is_ready(cx)));
    }
}
