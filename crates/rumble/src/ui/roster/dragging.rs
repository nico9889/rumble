//! Dragging users and channels in the tree (`planning/WP-R23-dragging-in-the-tree.md`).
//!
//! A user goes into the channel they are dropped on. A channel goes into the one it is dropped on, or above or below it when
//! it is dropped on its edge, after a question. What the server is known to refuse is not offered; it refuses the rest itself,
//! which shows in the chat log.

use std::time::Duration;

use gpui::{div, prelude::*, px, AnyElement, App, Bounds, Context, DragMoveEvent, Entity, Pixels, Point, SharedString, Task, Window};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::{ActiveTheme, WindowExt};

use mumble_client::permissions::Permissions;

use super::RosterView;
use crate::net::ChannelEdit;
use crate::state::{Place, Roster, RowKind};
use crate::ui::roster_menu::{may, may_administer};

/// The part of a channel's row, at its top and at its bottom, that stands for the place beside it.
const EDGE: f32 = 0.25;
/// Dragging this close to the top or the bottom of the list scrolls it.
const SCROLL_ZONE: Pixels = px(28.);
const SCROLL_STEP: Pixels = px(6.);
const SCROLL_EVERY: Duration = Duration::from_millis(16);
/// The server drops the messages of a client that sends more than 5 at once or 1 a second (`messageburst`, `messagelimit`).
const EDITS_AT_ONCE: usize = 4;
const EDITS_EVERY: Duration = Duration::from_millis(1200);

/// What is being dragged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Dragged {
    pub kind: RowKind,
    /// Also tells whether a number that was given again is still the same user or channel.
    pub name: SharedString,
}

impl Dragged {
    fn is_present(&self, roster: &Roster) -> bool {
        let name = match self.kind {
            RowKind::Channel(id) => roster.channels.get(&id).map(|channel| &channel.name),
            RowKind::User(session) => roster.users.get(&session).map(|user| &user.name),
            RowKind::Listener { .. } => None,
        };
        name.is_some_and(|name| *name == *self.name)
    }

    /// Whether to offer `place`.
    fn may_go(&self, roster: &Roster, place: Place) -> bool {
        let Some(parent) = roster.parent_at(place).filter(|_| self.is_present(roster)) else { return false };
        let there = roster.permissions_in(parent);
        match self.kind {
            RowKind::Channel(id) => {
                let Some(channel) = roster.channels.get(&id) else { return false };
                let make = if channel.temporary { Permissions::MAKE_TEMP_CHANNEL } else { Permissions::MAKE_CHANNEL };
                may_administer(roster.permissions_in(id), Permissions::WRITE)
                    && (channel.parent == Some(parent) || may(there, make))
                    && roster.plan_move(id, place).is_some()
            }
            RowKind::User(session) => {
                let Some(user) = roster.users.get(&session).filter(|user| user.channel_id != parent) else { return false };
                if roster.my_session == Some(session) {
                    return may(there, Permissions::ENTER);
                }
                !user.is_superuser() && may_administer(roster.permissions_in(user.channel_id), Permissions::MOVE)
            }
            RowKind::Listener { .. } => false,
        }
    }

    /// The place that `row` stands for when the pointer is at `height` of it, from 0 to 1. `is_open` when the row of a channel
    /// has its contents right below it, where nothing can be put between.
    fn place_on(&self, roster: &Roster, row: RowKind, height: f32, is_open: bool) -> Option<Place> {
        let place = match (self.kind, row) {
            (RowKind::Channel(_), RowKind::Channel(id)) if height < EDGE => Place::Above(id),
            (RowKind::Channel(_), RowKind::Channel(id)) if height > 1.0 - EDGE && !is_open => Place::Below(id),
            _ => Place::Into(channel_of(roster, row)?),
        };
        self.may_go(roster, place).then_some(place)
    }
}

/// The channel that `row` is, or is in.
fn channel_of(roster: &Roster, row: RowKind) -> Option<u32> {
    match row {
        RowKind::Channel(channel_id) | RowKind::Listener { channel_id, .. } => Some(channel_id),
        RowKind::User(session) => roster.users.get(&session).map(|user| user.channel_id),
    }
}

/// Where the dragged row goes if it is dropped now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct DropTarget {
    /// The row below the pointer.
    row: RowKind,
    place: Place,
}

/// Something is dragged to the edge of the list, which scrolls until it is taken away from there.
pub(super) struct DragScroll {
    step: Pixels,
    pointer: Point<Pixels>,
    _task: Task<()>,
}

/// The name of what is dragged, beside the pointer.
struct DragLabel {
    name: SharedString,
    /// Where the pointer took hold of the row, whose top left corner the label would otherwise start from.
    pointer: Point<Pixels>,
}

impl Render for DragLabel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        div().pl(self.pointer.x + px(12.)).pt(self.pointer.y + px(8.)).child(
            div()
                .debug_selector(|| "roster-drag-label".to_string())
                .max_w(px(240.))
                .truncate()
                .px_2()
                .py_1()
                .rounded(theme.radius)
                .border_1()
                .border_color(theme.border)
                .bg(theme.popover)
                .text_color(theme.popover_foreground)
                .text_sm()
                .shadow_md()
                .child(self.name.clone()),
        )
    }
}

/// Lets `item`, the row of a channel or a user, be dragged.
pub(super) fn draggable<E: StatefulInteractiveElement>(item: E, dragged: Dragged, view: Entity<RosterView>) -> E {
    item.on_drag(dragged, move |dragged, pointer, _window, cx| {
        view.update(cx, |view, _| {
            view.drop_target = None;
            // The answer tells what to offer, while the pointer is still on its way.
            if let Some(channel_id) = channel_of(&view.roster, dragged.kind) {
                view.request_permissions(channel_id);
            }
        });
        let name = dragged.name.clone();
        cx.new(|_| DragLabel { name, pointer })
    })
}

/// Lets something be dropped on the row `kind`, and shows where it would go.
pub(super) fn drop_place(kind: RowKind, is_open: bool, indent: Pixels, row: AnyElement, view: Entity<RosterView>, cx: &App) -> AnyElement {
    let this = view.read(cx);
    let target = this.drop_target.filter(|_| cx.has_active_drag());
    let line = |cx: &App| div().absolute().left(indent).right_0().h(px(2.)).bg(cx.theme().drag_border);
    let mark = target.and_then(|target| match target.place {
        Place::Into(channel_id) => {
            (channel_of(&this.roster, kind) == Some(channel_id)).then(|| div().absolute().inset_0().bg(cx.theme().drop_target))
        }
        Place::Above(_) => (target.row == kind).then(|| line(cx).top_0()),
        Place::Below(_) => (target.row == kind).then(|| line(cx).bottom_0()),
    });
    div()
        .debug_selector(move || format!("roster-row-{kind:?}"))
        .relative()
        .w_full()
        .on_drag_move({
            let view = view.clone();
            move |event: &DragMoveEvent<Dragged>, _window, cx| {
                let dragged = event.drag(cx).clone();
                let (pointer, bounds) = (event.event.position, event.bounds);
                view.update(cx, |view, cx| view.drag_over(&dragged, kind, is_open, pointer, bounds, cx));
            }
        })
        .on_drop(move |dragged: &Dragged, window, cx| drop_on(dragged, kind, &view, window, cx))
        .child(row)
        .children(mark)
        .into_any_element()
}

fn drop_on(dragged: &Dragged, row: RowKind, view: &Entity<RosterView>, window: &mut Window, cx: &mut App) {
    let target = view.update(cx, |view, _| view.drop_target.take());
    let Some(place) = target.filter(|target| target.row == row).map(|target| target.place) else { return };
    match dragged.kind {
        RowKind::User(session) => view.update(cx, |view, cx| {
            let Some(channel_id) = view.roster.parent_at(place).filter(|_| dragged.may_go(&view.roster, place)) else { return };
            // To see the user arrive.
            view.set_collapsed(channel_id, false);
            if view.roster.my_session == Some(session) {
                view.net.move_to_channel(channel_id);
            } else {
                view.net.move_user_to_channel(session, channel_id);
            }
            cx.notify();
        }),
        RowKind::Channel(channel_id) => ask_to_move(dragged.clone(), channel_id, place, view.clone(), window, cx),
        RowKind::Listener { .. } => {}
    }
}

/// The question before a channel moves, which everyone on the server sees.
fn question(roster: &Roster, channel_id: u32, place: Place) -> Option<String> {
    let name = |id| roster.channel_display_name(id);
    let (moved, parent) = (name(channel_id)?, roster.parent_at(place)?);
    let beside = match place {
        Place::Into(_) => return Some(format!("Move {moved} into {}?", name(parent)?)),
        Place::Above(sibling) => format!("above {}", name(sibling)?),
        Place::Below(sibling) => format!("below {}", name(sibling)?),
    };
    Some(if roster.channels.get(&channel_id)?.parent == Some(parent) {
        format!("Move {moved} {beside}?")
    } else {
        format!("Move {moved} into {}, {beside}?", name(parent)?)
    })
}

fn ask_to_move(dragged: Dragged, channel_id: u32, place: Place, view: Entity<RosterView>, window: &mut Window, cx: &mut App) {
    let Some(title) = question(view.read(cx).roster(), channel_id, place) else { return };
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let (dragged, view) = (dragged.clone(), view.clone());
        alert
            .title(title.clone())
            .description("Everyone on the server sees the change. Its users and the channels in it move with it.")
            .button_props(DialogButtonProps::default().ok_text("Move").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                view.update(cx, |view, cx| view.move_channel(&dragged, channel_id, place, cx));
                true
            })
    });
}

impl RosterView {
    /// Something is dragged, and the pointer may be over the row `kind`. Every row on screen is told.
    fn drag_over(&mut self, dragged: &Dragged, kind: RowKind, is_open: bool, pointer: Point<Pixels>, bounds: Bounds<Pixels>, cx: &mut Context<Self>) {
        let target = if bounds.contains(&pointer) {
            let height = (pointer.y - bounds.top()) / bounds.size.height;
            dragged.place_on(&self.roster, kind, height, is_open).map(|place| DropTarget { row: kind, place })
        } else if self.drop_target.is_some_and(|target| target.row == kind) {
            None
        } else {
            return;
        };
        if target != self.drop_target {
            self.drop_target = target;
            cx.notify();
        }
    }

    /// Scrolls the list while the pointer drags something near its top or bottom.
    pub(super) fn scroll_while_dragging(&mut self, event: &DragMoveEvent<Dragged>, cx: &mut Context<Self>) {
        let (pointer, bounds) = (event.event.position, event.bounds);
        let step = if !bounds.contains(&pointer) {
            px(0.)
        } else if pointer.y < bounds.top() + SCROLL_ZONE {
            SCROLL_STEP
        } else if pointer.y > bounds.bottom() - SCROLL_ZONE {
            -SCROLL_STEP
        } else {
            px(0.)
        };
        match &mut self.drag_scroll {
            _ if step == px(0.) => self.drag_scroll = None,
            Some(scroll) if scroll.step == step => scroll.pointer = pointer,
            _ => {
                let dragged = event.drag(cx).clone();
                self.drag_scroll = Some(DragScroll { step, pointer, _task: Self::keep_scrolling(dragged, cx) });
            }
        }
    }

    fn keep_scrolling(dragged: Dragged, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |view, cx| loop {
            cx.background_executor().timer(SCROLL_EVERY).await;
            let goes_on = view.update(cx, |view, cx| cx.has_active_drag() && view.scroll_once(&dragged, cx));
            if !goes_on.unwrap_or(false) {
                return;
            }
        })
    }

    /// Returns whether the list may have to be scrolled further.
    fn scroll_once(&mut self, dragged: &Dragged, cx: &mut Context<Self>) -> bool {
        let Some((step, pointer)) = self.drag_scroll.as_ref().map(|scroll| (scroll.step, scroll.pointer)) else { return false };
        let list = self.scroll_handle.0.borrow().base_handle.clone();
        let (mut offset, before) = (list.offset(), list.offset().y);
        offset.y = (before + step).clamp(-list.max_offset().y.abs(), px(0.));
        if offset.y == before {
            return true;
        }
        list.set_offset(offset);
        // Another row is below the pointer now, although the pointer has not moved.
        let rows = self.visible_rows();
        let row_height = (list.bounds().size.height + list.max_offset().y.abs()) / rows.len().max(1) as f32;
        let at = (pointer.y - list.bounds().top() - offset.y) / row_height;
        let row = rows.get(at.max(0.0) as usize);
        let is_open = rows.get(at.max(0.0) as usize + 1).zip(row).is_some_and(|(next, row)| next.depth > row.depth);
        self.drop_target = row.and_then(|row| {
            let place = dragged.place_on(&self.roster, row.kind, at.fract(), is_open)?;
            Some(DropTarget { row: row.kind, place })
        });
        cx.notify();
        true
    }

    /// Moves the channel as things are now: they may have changed while the question was open.
    fn move_channel(&mut self, dragged: &Dragged, channel_id: u32, place: Place, cx: &mut Context<Self>) {
        let Some(edits) = self.roster.plan_move(channel_id, place).filter(|_| dragged.is_present(&self.roster)) else { return };
        if let Some(parent) = self.roster.parent_at(place) {
            self.set_collapsed(parent, false);
        }
        self.send_edits(edits, cx);
        cx.notify();
    }

    /// Sends the first changes, and the others one after the other, no faster than the server takes them.
    fn send_edits(&mut self, mut edits: Vec<(u32, ChannelEdit)>, cx: &mut Context<Self>) {
        let later = edits.split_off(edits.len().min(EDITS_AT_ONCE));
        for (id, edit) in edits {
            self.net.edit_channel(id, edit);
        }
        if later.is_empty() {
            self.later_edits = None;
            return;
        }
        let me = self.roster.my_session;
        self.later_edits = Some(cx.spawn(async move |view, cx| {
            for (id, edit) in later {
                cx.background_executor().timer(EDITS_EVERY).await;
                let is_connected = view.update(cx, |view, _| {
                    let is_connected = me.is_some() && view.roster.my_session == me;
                    if is_connected && view.roster.channels.contains_key(&id) {
                        view.net.edit_channel(id, edit);
                    }
                    is_connected
                });
                if !is_connected.unwrap_or(false) {
                    return;
                }
            }
        }));
    }
}

#[cfg(test)]
mod tests {
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;

    const ME: RowKind = RowKind::User(1);
    const BOB: RowKind = RowKind::User(2);

    /// "me" in the root, Bob in Games; Music is beside Games, and Chess in it.
    fn roster() -> Roster {
        let mut roster = Roster { my_session: Some(1), ..Default::default() };
        for (id, parent, name) in [(0, None, "Root"), (1, Some(0), "Games"), (2, Some(0), "Music"), (3, Some(1), "Chess")] {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent, name: Some(name.into()), ..Default::default() });
        }
        for (session, name, channel_id) in [(1, "me", 0), (2, "bob", 1)] {
            roster.apply_user_state(&UserState { session: Some(session), name: Some(name.into()), channel_id: Some(channel_id), ..Default::default() });
        }
        roster
    }

    fn dragged(kind: RowKind, name: &'static str) -> Dragged {
        Dragged { kind, name: name.into() }
    }

    #[test]
    fn a_user_goes_into_the_channel_of_the_row() {
        let mut roster = roster();
        let (me, bob) = (dragged(ME, "me"), dragged(BOB, "bob"));
        assert_eq!(me.place_on(&roster, RowKind::Channel(2), 0.1, false), Some(Place::Into(2)), "also at the edge");
        assert_eq!(me.place_on(&roster, BOB, 0.5, false), Some(Place::Into(1)));
        assert_eq!(me.place_on(&roster, RowKind::Channel(0), 0.5, true), None, "already there");
        assert_eq!(bob.place_on(&roster, RowKind::Channel(2), 0.5, false), None, "not without the right to move people");
        roster.apply_permissions(1, Permissions::MOVE);
        assert_eq!(bob.place_on(&roster, RowKind::Channel(2), 0.5, false), Some(Place::Into(2)));
        roster.apply_permissions(2, Permissions::TRAVERSE);
        assert_eq!(me.place_on(&roster, RowKind::Channel(2), 0.5, false), None, "not allowed to enter");
        assert_eq!(dragged(BOB, "carol").place_on(&roster, RowKind::Channel(2), 0.5, false), None, "somebody else has the number now");
    }

    #[test]
    fn a_channel_goes_into_or_beside_the_channel_of_the_row() {
        let mut roster = roster();
        let music = dragged(RowKind::Channel(2), "Music");
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.5, true), None, "not without the right to change it");
        roster.apply_permissions(2, Permissions::WRITE);
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.1, true), Some(Place::Above(1)));
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.9, true), Some(Place::Into(1)), "what is in it is below its row");
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.9, false), None, "it is below it already");
        assert_eq!(music.place_on(&roster, RowKind::Channel(3), 0.9, false), Some(Place::Below(3)));
        assert_eq!(music.place_on(&roster, BOB, 0.1, false), Some(Place::Into(1)));
        roster.apply_permissions(1, Permissions::TRAVERSE);
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.5, true), None, "no channel may be made there");
        assert_eq!(music.place_on(&roster, RowKind::Channel(1), 0.1, true), Some(Place::Above(1)), "it stays in the root");
    }

    #[test]
    fn the_question_names_the_place() {
        let roster = roster();
        let ask = |place| question(&roster, 2, place).unwrap();
        assert_eq!(ask(Place::Into(1)), "Move Music into Games?");
        assert_eq!(ask(Place::Above(1)), "Move Music above Games?");
        assert_eq!(ask(Place::Below(3)), "Move Music into Games, below Chess?");
    }

    /// The tree in a window; Games is collapsed, and Music may be changed.
    fn drawn(cx: &mut gpui::TestAppContext) -> (Entity<RosterView>, &mut gpui::VisualTestContext) {
        use std::{cell::RefCell, rc::Rc};
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        // Nothing is saved.
        let file = std::env::temp_dir().join("rumble-roster-drag-test/settings.toml");
        cx.update(|cx| cx.set_global(crate::state::SettingsStore::at(file)));
        let holder: Rc<RefCell<Option<Entity<RosterView>>>> = Rc::default();
        let options = crate::net::VoiceOptions { aec_enabled: false, ..Default::default() };
        let net = Rc::new(crate::net::NetworkBridge::spawn(None, options, None).0);
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let view = cx.new(|cx| {
                    let mut view = RosterView::new(net, Rc::new(None), false, false, cx);
                    view.roster = roster();
                    view.roster.apply_permissions(2, Permissions::WRITE);
                    view.set_collapsed(1, true);
                    view
                });
                *holder.borrow_mut() = Some(view.clone());
                gpui_component::Root::new(view, window, cx)
            })
        };
        let view = holder.borrow_mut().take().unwrap();
        cx.run_until_parked();
        (view, cx)
    }

    /// With the mouse: a user is dropped on a channel, a channel on the edge of another one.
    #[gpui::test]
    async fn rows_are_dragged_with_the_mouse(cx: &mut gpui::TestAppContext) {
        use gpui::{point, Modifiers, MouseButton};
        let (view, cx) = drawn(cx);
        let row = |cx: &mut gpui::VisualTestContext, kind: &'static str| cx.debug_bounds(kind).expect("the row is drawn");
        let target = |cx: &mut gpui::VisualTestContext| view.read_with(cx, |view, _| view.drop_target.map(|target| target.place));

        let (me, games) = (row(cx, "roster-row-User(1)"), row(cx, "roster-row-Channel(1)"));
        cx.simulate_mouse_down(me.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(me.center() + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.debug_bounds("roster-drag-label").is_some());
        assert_eq!(target(cx), None, "over its own row");
        cx.simulate_mouse_move(games.center(), MouseButton::Left, Modifiers::default());
        assert_eq!(target(cx), Some(Place::Into(1)));
        cx.simulate_mouse_up(games.center(), MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| !view.is_collapsed(1)), "the channel opens to show who arrives");
        assert!(view.read_with(cx, |view, _| view.selected().is_none()), "the drag is not a click");
        assert!(cx.debug_bounds("roster-drag-label").is_none());

        let (music, games) = (row(cx, "roster-row-Channel(2)"), row(cx, "roster-row-Channel(1)"));
        cx.simulate_mouse_down(music.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(music.center() + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
        let edge = point(games.center().x, games.top() + px(2.));
        cx.simulate_mouse_move(edge, MouseButton::Left, Modifiers::default());
        assert_eq!(target(cx), Some(Place::Above(1)));
        cx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)), "a channel moves after a question only");
    }

    /// The list scrolls while a row is held at its edge, and the row that comes below the resting pointer is the target.
    #[gpui::test]
    async fn the_list_scrolls_below_a_resting_pointer(cx: &mut gpui::TestAppContext) {
        use gpui::{point, size, Modifiers, MouseButton};
        let (view, cx) = drawn(cx);
        view.update(cx, |view, cx| {
            for id in 10..40 {
                view.roster.apply_channel_state(&ChannelState { channel_id: Some(id), parent: Some(0), name: Some(format!("Room {id}")), ..Default::default() });
            }
            cx.notify();
        });
        cx.simulate_resize(size(px(300.), px(420.)));
        let (me, list) = (cx.debug_bounds("roster-row-User(1)").unwrap(), cx.debug_bounds("roster-list").unwrap());
        let edge = point(me.center().x, list.bottom() - px(4.));
        cx.simulate_mouse_down(me.center(), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(me.center() + point(px(5.), px(0.)), MouseButton::Left, Modifiers::default());
        cx.simulate_mouse_move(edge, MouseButton::Left, Modifiers::default());
        for _ in 0..400 {
            cx.executor().advance_clock(SCROLL_EVERY);
            cx.run_until_parked();
        }
        let last = cx.debug_bounds("roster-row-Channel(39)").expect("scrolled to the end");
        assert!(last.contains(&edge), "{last:?} {edge:?}");
        assert_eq!(view.read_with(cx, |view, _| view.drop_target.map(|target| target.place)), Some(Place::Into(39)));
        cx.simulate_mouse_up(edge, MouseButton::Left, Modifiers::default());
    }
}
