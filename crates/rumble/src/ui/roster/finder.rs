//! The search field above the tree, which then shows only what it finds.

use gpui::{prelude::FluentBuilder, App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement, ScrollStrategy, Styled, Subscription, Window, div, px};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::input::{Enter, Escape, Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_component::{h_flex, ActiveTheme, Icon, IconName, Sizable, WindowExt};

use super::RosterView;
use crate::state::{find, Matches, Row, RowKind};

pub(super) struct Finder {
    input: Entity<InputState>,
    /// What was found at last. `None` while the field is empty.
    matches: Option<Matches>,
    /// The row that was selected when the search began, for Escape.
    before: Option<RowKind>,
    _subscription: Subscription,
}

impl Finder {
    /// Forgets where the search began: on another connection the same number is another user.
    pub(super) fn forget_selection(&mut self) {
        self.before = None;
    }
}

impl RosterView {
    /// Opens the search field, or goes back to it.
    pub(crate) fn open_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // A dialog keeps the keyboard.
        if self.roster.channels.is_empty() || window.has_active_dialog(cx) {
            return;
        }
        let input = match &self.finder {
            Some(finder) => finder.input.clone(),
            None => {
                let input = cx.new(|cx| InputState::new(window, cx).placeholder("Channel or user"));
                let subscription = cx.subscribe(&input, |this, _, event: &InputEvent, cx| {
                    if matches!(event, InputEvent::Change) {
                        this.search(cx);
                        this.select_first_match();
                        cx.notify();
                    }
                });
                self.finder = Some(Finder { input: input.clone(), matches: None, before: self.selected, _subscription: subscription });
                input
            }
        };
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// What the tree is reduced to.
    pub(super) fn matches(&self) -> Option<&Matches> {
        self.finder.as_ref().and_then(|finder| finder.matches.as_ref())
    }

    /// Looks again for what is in the field, among the present channels and users.
    pub(super) fn search(&mut self, cx: &App) {
        let Some(finder) = &self.finder else { return };
        let text = finder.input.read(cx).value();
        let matches = find(&self.roster, &text, |user| self.effective_local_prefs(cx, user.session, user.cert_hash.as_deref()).nickname);
        if let Some(finder) = &mut self.finder {
            finder.matches = matches;
        }
    }

    /// The rows found, in the order of the tree.
    fn found_rows(&self) -> Vec<RowKind> {
        let Some(matches) = self.matches() else { return Vec::new() };
        self.visible_rows().into_iter().map(|row| row.kind).filter(|kind| matches.rows.contains(kind)).collect()
    }

    /// Selects the first row found, unless one of them is selected. Nothing is asked of the server yet, as this happens at each
    /// letter.
    fn select_first_match(&mut self) {
        let found = self.found_rows();
        if self.selected.is_none_or(|selected| !found.contains(&selected)) {
            self.selected = found.first().copied().or(self.selected);
        }
    }

    /// Selects the row found before or after the selected one, which stays if there is none.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let found = self.found_rows();
        let at = self.selected.and_then(|selected| found.iter().position(|kind| *kind == selected));
        let next = match at {
            None => 0,
            Some(at) if forward => at + 1,
            Some(at) => at.saturating_sub(1),
        };
        if let Some(kind) = found.get(next) {
            self.select(*kind);
            self.scroll_to(*kind);
        }
        cx.notify();
    }

    fn scroll_to(&self, kind: RowKind) {
        if let Some(ix) = self.visible_rows().iter().position(|row| row.kind == kind) {
            self.scroll_handle.scroll_to_item(ix, ScrollStrategy::Nearest);
        }
    }

    /// Shows `kind` in the whole tree, selected, with the channels above it open.
    pub(crate) fn reveal(&mut self, kind: RowKind, window: &mut Window, cx: &mut Context<Self>) {
        let channel = match kind {
            RowKind::Channel(id) => self.roster.channels.get(&id).and_then(|channel| channel.parent),
            RowKind::User(session) => self.roster.users.get(&session).map(|user| user.channel_id),
            RowKind::Listener { channel_id, .. } => Some(channel_id),
        };
        for id in self.roster.with_channels_above(channel) {
            self.collapsed.remove(&id);
        }
        self.finder = None;
        self.select(kind);
        self.scroll_to(kind);
        if !window.has_active_dialog(cx) {
            self.row_focus.focus(window, cx);
        }
        cx.notify();
    }

    /// Goes to the selected row, if it is one of those found.
    fn go_to_match(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(kind) = self.selected.filter(|kind| self.found_rows().contains(kind)) {
            self.reveal(kind, window, cx);
        }
    }

    /// Closes the search and goes back to where it began.
    fn close_finder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(finder) = self.finder.take() else { return };
        self.selected = finder.before.filter(|kind| self.visible_rows().iter().any(|row| row.kind == *kind));
        match self.selected {
            Some(kind) => {
                self.scroll_to(kind);
                self.row_focus.focus(window, cx);
            }
            None => self.list_focus.focus(window, cx),
        }
        cx.notify();
    }

    /// The search field, if it is open, above the present `rows` of the tree.
    pub(super) fn finder_element(&self, rows: &[Row], cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let finder = self.finder.as_ref()?;
        let nothing_found = finder.matches.as_ref().is_some_and(|matches| !rows.iter().any(|row| matches.rows.contains(&row.kind)));
        let muted = crate::ui::colors::status_text_on(cx.theme().muted_foreground, cx.theme().sidebar, cx);
        Some(
            div()
                .debug_selector(|| "roster-finder".to_string())
                .p_2()
                .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                    this.step(false, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                    this.step(true, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                    this.go_to_match(window, cx);
                    cx.stop_propagation();
                }))
                .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                    this.close_finder(window, cx);
                    cx.stop_propagation();
                }))
                .child(
                    h_flex()
                        .gap_1()
                        .child(Input::new(&finder.input).small().aria_label("Find a channel or user").prefix(Icon::new(IconName::Search).small()))
                        .child(
                            Button::new("roster-finder-close")
                                .ghost()
                                .small()
                                .icon(IconName::Close)
                                .tooltip("Close the search")
                                .on_click(cx.listener(|this, _, window, cx| this.close_finder(window, cx))),
                        ),
                )
                .when(nothing_found, |el| el.child(div().debug_selector(|| "roster-finder-nothing".to_string()).pt_2().px(px(4.)).text_sm().text_color(muted).child("No channel or user found"))),
        )
    }
}
