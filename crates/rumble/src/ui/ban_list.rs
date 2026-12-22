//! "Ban list" in the Server menu: who may not connect to the server.
//!
//! A change is sent at once, and the server's answer shows what became of it (`planning/WP-R12-moderation.md`, D-3).

use std::rc::Rc;

use gpui::{div, prelude::*, px, App, Context, Entity, Subscription, Window};
use gpui_component::button::{Button, ButtonVariant};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::table::Column;
use gpui_component::{h_flex, v_flex, Disableable, WindowExt};

use crate::identity::format_local;
use crate::net::{Ban, BanChange, NetworkBridge};
use crate::ui::ban_editor::open_ban_editor;
use crate::ui::records_table::{Cell, Record, RecordOpened, Records, RecordsPanel};
use crate::ui::roster::BansArrived;
use crate::ui::RosterView;

const WIDTH: f32 = 800.0;

pub fn open_ban_list(roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut App) {
    net.request_ban_list();
    let list = cx.new(|cx| BanList::new(roster, net, window, cx));
    window.open_dialog(cx, move |dialog, _, _| {
        // Enter in the search must not close the list.
        dialog.title("Ban list").w(px(WIDTH)).child(list.clone()).on_ok(|_, _window, _cx| false)
    });
}

struct BanList {
    panel: Entity<RecordsPanel<Ban>>,
    roster: Entity<RosterView>,
    net: Rc<NetworkBridge>,
    _subscriptions: [Subscription; 3],
}

impl BanList {
    fn new(roster: Entity<RosterView>, net: Rc<NetworkBridge>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let columns = vec![
            Column::new("name", "Name").width(px(140.0)),
            Column::new("banned", "Banned").width(px(250.0)),
            Column::new("reason", "Reason").width(px(200.0)),
            Column::new("end", "Until").width(px(150.0)),
        ];
        let panel = cx.new(|cx| RecordsPanel::new("Bans", Records::new(columns, None, "No bans"), roster.clone(), window, cx));
        let subscriptions = [
            cx.observe(&panel, |_, _, cx| cx.notify()),
            cx.subscribe_in(&panel, window, |list, _, _: &RecordOpened, window, cx| list.edit(window, cx)),
            cx.subscribe(&roster, |list, _, BansArrived(bans), cx| {
                let records = bans.iter().cloned().map(record).collect();
                list.panel.update(cx, |panel, cx| panel.set_records(records, cx));
            }),
        ];
        Self { panel, roster, net, _subscriptions: subscriptions }
    }

    fn selected(&self, cx: &App) -> Vec<Ban> {
        self.panel.read(cx).selected(cx).into_iter().cloned().collect()
    }

    fn open_editor(&self, original: Option<Ban>, window: &mut Window, cx: &mut Context<Self>) {
        self.panel.update(cx, |panel, cx| panel.clear_refusal(cx));
        open_ban_editor(original, self.roster.clone(), self.net.clone(), window, cx);
    }

    fn edit(&self, window: &mut Window, cx: &mut Context<Self>) {
        if let ([ban], true) = (self.selected(cx).as_slice(), self.panel.read(cx).is_ready(cx)) {
            self.open_editor(Some(ban.clone()), window, cx);
        }
    }

    fn remove(&self, window: &mut Window, cx: &mut Context<Self>) {
        let bans = self.selected(cx);
        let title = match bans.as_slice() {
            [] => return,
            [ban] if !ban.name().is_empty() => format!("Remove the ban of {}?", ban.name()),
            [_] => "Remove this ban?".to_string(),
            bans => format!("Remove {} bans?", bans.len()),
        };
        let (panel, net) = (self.panel.clone(), self.net.clone());
        window.open_alert_dialog(cx, move |alert, _window, _cx| {
            let (panel, net, bans) = (panel.clone(), net.clone(), bans.clone());
            alert
                .title(title.clone())
                .description("Whoever was kept out can connect again.")
                .button_props(DialogButtonProps::default().ok_text("Remove").ok_variant(ButtonVariant::Danger).show_cancel(true))
                .on_ok(move |_, _window, cx| {
                    if panel.read(cx).is_connected(cx) {
                        panel.update(cx, |panel, cx| panel.clear_refusal(cx));
                        net.change_bans(BanChange::Remove(bans.clone()));
                    }
                    true
                })
        });
    }
}

fn record(ban: Ban) -> Record<Ban> {
    let address = ban.address().map(|address| address.to_string());
    let banned = match (address, ban.certificate()) {
        (Some(address), Some(_)) => format!("{address} and certificate"),
        (Some(address), None) => address,
        (None, _) => "Certificate".to_string(),
    };
    let end = match (ban.duration(), ban.end()) {
        (_, Some(end)) => Cell::number(format_local(end), end.timestamp()),
        (None, None) => Cell::number("Forever", i64::MAX),
        (Some(_), None) => Cell::number("Unknown", i64::MIN),
    };
    let identity = (banned.clone(), ban.certificate().map(str::to_string), ban.start());
    let cells = vec![Cell::text(ban.name().to_string()), Cell::text(banned), Cell::text(ban.reason().to_string()), end];
    Record::new(ban, identity, cells)
}

impl Render for BanList {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ready = self.panel.read(cx).is_ready(cx);
        let selected = self.panel.read(cx).selected(cx).len();
        v_flex().gap_3().child(self.panel.clone()).child(
            h_flex()
                .gap_2()
                .child(Button::new("add-ban").label("Add…").disabled(!ready).on_click(cx.listener(|list, _, window, cx| list.open_editor(None, window, cx))))
                .child(div().flex_1())
                .child(Button::new("edit-ban").label("Edit…").disabled(!ready || selected != 1).on_click(cx.listener(|list, _, window, cx| list.edit(window, cx))))
                .child(Button::new("remove-ban").label("Remove…").disabled(!ready || selected == 0).on_click(cx.listener(|list, _, window, cx| list.remove(window, cx)))),
        )
    }
}
