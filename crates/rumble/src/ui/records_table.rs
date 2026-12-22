//! A list of what the server keeps (its bans, its registered users): sorted by any column, narrowed by a search.

use std::hash::{DefaultHasher, Hash, Hasher};

use gpui::{div, prelude::*, px, App, Context, Entity, EventEmitter, SharedString, Subscription, Window};
use gpui_component::input::{Input, InputEvent, InputState};
use gpui_component::table::{Column, ColumnSort, DataTable, TableDelegate, TableEvent, TableState};
use gpui_component::{h_flex, v_flex, ActiveTheme, SelectionKey};

use crate::ui::roster::ChannelNews;
use crate::ui::{colors, RosterView};

const TABLE_HEIGHT: f32 = 340.0;

/// What a column sorts by.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Order {
    Number(i64),
    /// In lower case.
    Text(String),
}

#[derive(Debug, Clone)]
pub(crate) struct Cell {
    text: SharedString,
    order: Order,
}

impl Cell {
    pub fn text(text: impl Into<SharedString>) -> Self {
        let text = text.into();
        Self { order: Order::Text(text.to_lowercase()), text }
    }

    pub fn number(text: impl Into<SharedString>, number: i64) -> Self {
        Self { text: text.into(), order: Order::Number(number) }
    }
}

pub(crate) struct Record<T> {
    pub value: T,
    /// The same for the same record in a newer list, so that it stays selected.
    key: u64,
    cells: Vec<Cell>,
}

impl<T> Record<T> {
    pub fn new(value: T, identity: impl Hash, cells: Vec<Cell>) -> Self {
        let mut hasher = DefaultHasher::new();
        identity.hash(&mut hasher);
        Self { value, key: hasher.finish(), cells }
    }

    fn matches(&self, search: &str) -> bool {
        self.cells.iter().any(|cell| cell.text.to_lowercase().contains(search))
    }
}

pub(crate) struct Records<T> {
    columns: Vec<Column>,
    /// `None` until the server has answered.
    records: Option<Vec<Record<T>>>,
    /// In lower case.
    search: String,
    /// `None` is the server's order.
    sort: Option<(usize, ColumnSort)>,
    /// Positions in `records`, as shown.
    shown: Vec<usize>,
    /// Shown instead of an empty list.
    nothing: &'static str,
}

impl<T: 'static> Records<T> {
    pub fn new(columns: Vec<Column>, sort: Option<(usize, ColumnSort)>, nothing: &'static str) -> Self {
        Self { columns, records: None, search: String::new(), sort, shown: Vec::new(), nothing }
    }

    pub fn set_records(&mut self, records: Vec<Record<T>>) {
        self.records = Some(records);
        self.arrange();
    }

    pub fn set_search(&mut self, search: &str) {
        self.search = search.trim().to_lowercase();
        self.arrange();
    }

    fn record(&self, row: usize) -> Option<&Record<T>> {
        self.records.as_ref()?.get(*self.shown.get(row)?)
    }

    fn arrange(&mut self) {
        let records = self.records.as_deref().unwrap_or_default();
        self.shown = (0..records.len()).filter(|index| records[*index].matches(&self.search)).collect();
        let Some((column, direction)) = self.sort else { return };
        let order = |index: &usize| records[*index].cells.get(column).map(|cell| &cell.order);
        match direction {
            ColumnSort::Default => {}
            ColumnSort::Ascending => self.shown.sort_by(|a, b| order(a).cmp(&order(b))),
            ColumnSort::Descending => self.shown.sort_by(|a, b| order(b).cmp(&order(a))),
        }
    }
}

impl<T: 'static> TableDelegate for Records<T> {
    fn columns_count(&self, _cx: &App) -> usize {
        self.columns.len()
    }

    fn rows_count(&self, _cx: &App) -> usize {
        self.shown.len()
    }

    fn column(&self, col_ix: usize, _cx: &App) -> Column {
        let sort = self.sort.filter(|(sorted, _)| *sorted == col_ix).map_or(ColumnSort::Default, |(_, sort)| sort);
        self.columns[col_ix].clone().sort(sort)
    }

    fn perform_sort(&mut self, col_ix: usize, sort: ColumnSort, _window: &mut Window, _cx: &mut Context<TableState<Self>>) {
        self.sort = Some((col_ix, sort));
        self.arrange();
    }

    fn render_td(&mut self, row_ix: usize, col_ix: usize, _window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        div().truncate().children(self.cell_label(row_ix, col_ix, cx))
    }

    fn cell_label(&self, row_ix: usize, col_ix: usize, _cx: &App) -> Option<SharedString> {
        self.record(row_ix)?.cells.get(col_ix).map(|cell| cell.text.clone())
    }

    fn row_key(&self, row_ix: usize, _cx: &App) -> Option<SelectionKey> {
        self.record(row_ix).map(|record| record.key.into())
    }

    fn loading(&self, _cx: &App) -> bool {
        self.records.is_none()
    }

    fn render_empty(&mut self, _window: &mut Window, cx: &mut Context<TableState<Self>>) -> impl IntoElement {
        let text = if self.search.is_empty() { self.nothing } else { "No results" };
        h_flex().size_full().justify_center().text_color(cx.theme().muted_foreground).child(text)
    }
}

/// A double click on a record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RecordOpened;

/// The search, the table, and what is wrong.
pub(crate) struct RecordsPanel<T: 'static> {
    label: &'static str,
    search: Entity<InputState>,
    table: Entity<TableState<Records<T>>>,
    /// Why the server refused, until the next list.
    refusal: Option<SharedString>,
    /// The connection the list belongs to.
    my_session: Option<u32>,
    roster: Entity<RosterView>,
    _subscriptions: [Subscription; 5],
}

impl<T: 'static> EventEmitter<RecordOpened> for RecordsPanel<T> {}

impl<T: 'static> RecordsPanel<T> {
    pub fn new(label: &'static str, records: Records<T>, roster: Entity<RosterView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let table = cx.new(|cx| TableState::new(records, window, cx).multiple(true).col_movable(false).col_selectable(false));
        let subscriptions = [
            cx.subscribe(&search, |panel, search, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    let text = search.read(cx).value();
                    panel.update_records(|records| records.set_search(&text), cx);
                }
            }),
            cx.subscribe(&table, |panel, _, event: &TableEvent, cx| match event {
                TableEvent::DoubleClickedRow(_) => cx.emit(RecordOpened),
                // A newer list starts from the widths the columns have there.
                TableEvent::ColumnWidthsChanged(widths) => panel.table.update(cx, |table, _| {
                    for (column, width) in table.delegate_mut().columns.iter_mut().zip(widths) {
                        column.width = *width;
                    }
                }),
                _ => {}
            }),
            // Its selection.
            cx.observe(&table, |_, _, cx| cx.notify()),
            cx.observe(&roster, |_, _, cx| cx.notify()),
            cx.subscribe(&roster, |panel, _, news: &ChannelNews, cx| {
                if let ChannelNews::Refused(reason) = news {
                    panel.refusal = Some(reason.clone());
                    cx.notify();
                }
            }),
        ];
        let my_session = roster.read(cx).roster().my_session;
        Self { label, search, table, refusal: None, my_session, roster, _subscriptions: subscriptions }
    }

    fn update_records(&mut self, update: impl FnOnce(&mut Records<T>), cx: &mut Context<Self>) {
        self.table.update(cx, |table, cx| {
            update(table.delegate_mut());
            table.refresh(cx);
            cx.notify();
        });
    }

    pub fn set_records(&mut self, records: Vec<Record<T>>, cx: &mut Context<Self>) {
        // Another connection's list, perhaps of another server.
        if self.is_connected(cx) {
            self.update_records(|present| present.set_records(records), cx);
            cx.notify();
        }
    }

    /// Forgets the last refusal: something new is asked of the server.
    pub fn clear_refusal(&mut self, cx: &mut Context<Self>) {
        self.refusal = None;
        cx.notify();
    }

    /// Whether the connection the list belongs to still exists.
    pub fn is_connected(&self, cx: &App) -> bool {
        self.my_session.is_some() && self.roster.read(cx).roster().my_session == self.my_session
    }

    /// Whether the list has arrived and can be changed.
    pub fn is_ready(&self, cx: &App) -> bool {
        self.is_connected(cx) && self.table.read(cx).delegate().records.is_some()
    }

    /// The selected records, without those the search hides.
    pub fn selected<'a>(&self, cx: &'a App) -> Vec<&'a T> {
        let table = self.table.read(cx);
        table.selected_rows(cx).into_iter().filter_map(|row| table.delegate().record(row)).map(|record| &record.value).collect()
    }

    pub fn values<'a>(&self, cx: &'a App) -> impl Iterator<Item = &'a T> {
        self.table.read(cx).delegate().records.iter().flatten().map(|record| &record.value)
    }

    #[cfg(test)]
    pub fn select(&self, rows: impl IntoIterator<Item = usize>, cx: &mut App) {
        self.table.update(cx, |table, cx| table.set_selected_rows(rows, cx));
    }
}

impl<T: 'static> Render for RecordsPanel<T> {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let problem = if self.is_connected(cx) { self.refusal.clone() } else { Some("The connection has ended since you opened this window.".into()) };
        v_flex()
            .gap_3()
            .child(Input::new(&self.search).aria_label("Search"))
            .child(div().h(px(TABLE_HEIGHT)).child(DataTable::new(&self.table).accessibility_label(self.label)))
            .children(problem.map(|problem| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child(problem)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(records: &Records<u32>) -> Vec<u32> {
        (0..records.shown.len()).filter_map(|row| records.record(row)).map(|record| record.value).collect()
    }

    #[test]
    fn records_are_sorted_and_searched() {
        let columns = vec![Column::new("name", "Name"), Column::new("seen", "Seen")];
        let mut records = Records::new(columns, Some((0, ColumnSort::Ascending)), "Nothing");
        let record = |id, name: &'static str, seen| Record::new(id, id, vec![Cell::text(name), Cell::number(format!("day {seen}"), seen)]);
        records.set_records(vec![record(1, "bob", 10), record(2, "Amy", 9), record(3, "carl", 100)]);
        assert_eq!(shown(&records), [2, 1, 3], "whatever the case");

        records.sort = Some((1, ColumnSort::Descending));
        records.set_search(" DAY 1 ");
        assert_eq!(shown(&records), [3, 1], "numbers, not texts");
        records.sort = Some((1, ColumnSort::Default));
        records.set_search("");
        assert_eq!(shown(&records), [1, 2, 3]);
        records.set_records(Vec::new());
        assert!(shown(&records).is_empty());
    }
}
