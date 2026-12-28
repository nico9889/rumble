//! Chat/log view (PLAN.md STEP 5): scrollback rendered from `state::ChatLog`, and an input box with the
//! original client's two send modes — "Enter" (Markdown, `chat::markdown_to_html`) and "Ctrl+Enter"
//! (plain text, `chat::plain_to_html`), no content-sniffing between them (see those modules' docs).
//!
//! Renders the sanitized `chat::Document` AST directly with `gpui` primitives (`StyledText`/
//! `InteractiveText` for styled/clickable text, `img()` for images) instead of `gpui-component`'s
//! `TextView::html()`. That widget was the original plan (PLAN.md assumed feeding it sanitized HTML
//! directly), but investigating its actual implementation turned up three gaps that make it unusable for
//! this STEP's requirements: no `data:` URI image support (its `img()` pipeline only resolves
//! `http(s)`/file paths — a `data:` src triggers a doomed HTTP GET), no click hook on images at all (its
//! HTML parser never sets `ImageNode.link`), and no `<span style="color">` support. Building on raw
//! `gpui` elements instead — the same primitives `TextView` itself is built from — meets all three
//! without forking a dependency; see `chat::sanitize`'s module doc for the matching sanitizer-side
//! scoping. This mirrors STEP 4's `RosterView`, which similarly skipped a `gpui-component` widget
//! (`Tree`) for a concrete, documented reason rather than as a blanket policy.
//!
//! The log is a virtual list (`gpui::list`, for rows of different heights): only the messages in view are laid out and
//! drawn. Whatever must cover all messages therefore works on the log and not on what is on screen: the selection is kept
//! as places in the text ([`SelectionState`]), and screen readers get their nodes from [`ChatView::accessible_messages`].

use std::cell::{Cell, RefCell};
use std::collections::BTreeSet;
use std::ops::Range;
use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use gpui::{
    accesskit, actions, canvas, div, img, list, point, prelude::*, px, quad, relative, App, AnyElement, Bounds, ClipboardItem, Context, CursorStyle, Edges,
    Element, Entity, FocusHandle, FollowMode, FontStyle, FontWeight, GlobalElementId, Half, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    IntoElement, KeyBinding, LayoutId, ListAlignment, ListState, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ParentElement,
    Pixels, Point, Render, Styled, SharedString, StrikethroughStyle, StyledText, Subscription, Task, TextLayout, TextStyle, Window,
};
use gpui_component::button::Button;
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogButtonProps;
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, WindowExt};

use mumble_client::mumble_proto::tcp::TextMessage;

use crate::chat::rich_text::HtmlLength;
use crate::chat::{sanitize, Block, Document, Image as ChatImage, Inline, List, TextRun as ChatTextRun};
use crate::net::NetworkBridge;
use crate::sound::SoundEvent;
use crate::state::{format_date_and_time, format_timestamp, ChatLayout, ChatLog, ChatMessage, LinkWarningPreference, MessageScope, Roster, RowKind, SettingsStore, TooLong};
use crate::ui::colors;
use crate::ui::decoded_images::DecodedImages;
use crate::ui::image_actions;
use crate::ui::image_viewer;
use crate::ui::message_box::{MessageBox, MessageBoxEvent};
use crate::ui::{too_long_text, RosterView};

actions!(rumble_chat, [CopySelection]);

/// Key context the chat log itself (not the compose `Input`) claims focus under, for
/// [`CopySelection`]'s keybinding (STEP 5.5) — a name distinct from `InputState`'s own `"Input"`
/// context so Ctrl/Cmd+C in the compose box keeps behaving like ordinary text-field copy, unaffected by
/// this binding.
const CHAT_LOG_CONTEXT: &str = "ChatLog";

/// Registers Ctrl+C and Cmd+C for [`CopySelection`] (STEP 5.5), both explicitly as `gpui-component`'s own `TextView` does,
/// and only while the log itself has focus, not the message box.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-c", CopySelection, Some(CHAT_LOG_CONTEXT)),
        KeyBinding::new("cmd-c", CopySelection, Some(CHAT_LOG_CONTEXT)),
    ]);
}

/// How messages are drawn: colours pulled once from `cx.theme()` per render pass (STEP 5.1) and threaded through the free
/// render functions below, which only have `&TextStyle`/plain data to work with, not `&App`/`Context`.
/// Replaces what used to be a couple of hardcoded `rgb(0x...)` literals — see this module's STEP 5.1 note
/// on why those were wrong (chrome colors, not message content, ignored the active theme entirely).
#[derive(Clone, Copy)]
struct MessageLook {
    border: Hsla,
    code_block_bg: Hsla,
    /// What the content stands on: the log here, the bubble after [`MessageLook::for_bubble`].
    background: Hsla,
    own_bubble_bg: Hsla,
    own_bubble_fg: Hsla,
    other_bubble_bg: Hsla,
    other_bubble_fg: Hsla,
    /// Secondary text (timestamps, "To #channel" badges, list markers, server notices). Set for the
    /// log background here; [`MessageLook::for_bubble`] swaps in the variant for the bubble being drawn.
    muted_fg: Hsla,
    /// STEP 9.5 (review F10): `muted_fg` and `link` re-derived per bubble surface, because the theme's
    /// `muted_foreground` is tuned for `background` and drops below 4.5:1 on a bubble (4.35:1 in the
    /// default light theme, below in 32 of 37 bundled variants).
    own_muted_fg: Hsla,
    other_muted_fg: Hsla,
    own_link: Hsla,
    other_link: Hsla,
    /// Bugfix (queued mid-STEP-8.1, user-reported): a `<a href>` link's text rendered with no visual
    /// distinction from plain text at all — `Inline::Link`'s inner runs went through `text_run_for` the
    /// same as any other text, which only ever applies bold/italic/color/strikethrough/code *from the
    /// HTML itself*, nothing marking "this is a link". `render_inline_flow` now colors link text with
    /// this token and underlines it (see that function's `Inline::Link` arm).
    link: Hsla,
    /// One's own name on the log.
    own_name: Hsla,
    /// What a private message stands on in the text layout, and the colours of [`MessageLook::for_private`] on it.
    private_bg: Hsla,
    private_fg: Hsla,
    private_muted_fg: Hsla,
    private_link: Hsla,
    private_own_name: Hsla,
    is_dark: bool,
    /// The longest side an image is drawn at, in pixels. It opens at full size on a click.
    max_image_size: f32,
}

impl MessageLook {
    fn new(theme: &gpui_component::Theme, max_image_size: f32) -> Self {
        // STEP 9.5 (review F09-F11): own and other bubbles used to be `accent` and `muted`, the same colour
        // in both default themes. The own bubble is now `muted` moved toward `primary` until it is visibly
        // different, and every text colour on a bubble is checked against that bubble (`ui::colors`).
        let background = theme.background;
        let other_bubble_bg = colors::over(theme.muted, background);
        let own_bubble_bg = colors::distinct_surface(other_bubble_bg, theme.primary);
        let private_bg = colors::distinct_surface(background, theme.secondary);
        Self {
            border: theme.border,
            code_block_bg: theme.muted,
            background,
            own_bubble_bg,
            own_bubble_fg: colors::readable_on(theme.foreground, own_bubble_bg, colors::TEXT),
            other_bubble_bg,
            other_bubble_fg: colors::readable_on(theme.foreground, other_bubble_bg, colors::TEXT),
            muted_fg: colors::readable_on(theme.muted_foreground, background, colors::TEXT),
            own_muted_fg: colors::readable_on(theme.muted_foreground, own_bubble_bg, colors::TEXT),
            other_muted_fg: colors::readable_on(theme.muted_foreground, other_bubble_bg, colors::TEXT),
            link: colors::readable_on(theme.link, background, colors::TEXT),
            own_link: colors::readable_on(theme.link, own_bubble_bg, colors::TEXT),
            other_link: colors::readable_on(theme.link, other_bubble_bg, colors::TEXT),
            own_name: colors::readable_on(theme.primary, background, colors::TEXT),
            private_bg,
            private_fg: colors::readable_on(theme.foreground, private_bg, colors::TEXT),
            private_muted_fg: colors::readable_on(theme.muted_foreground, private_bg, colors::TEXT),
            private_link: colors::readable_on(theme.link, private_bg, colors::TEXT),
            private_own_name: colors::readable_on(theme.primary, private_bg, colors::TEXT),
            is_dark: theme.is_dark(),
            max_image_size,
        }
    }

    /// The colours to draw inside one bubble: secondary text and links checked against that bubble.
    fn for_bubble(self, own: bool) -> Self {
        let (muted_fg, link, background) = if own {
            (self.own_muted_fg, self.own_link, self.own_bubble_bg)
        } else {
            (self.other_muted_fg, self.other_link, self.other_bubble_bg)
        };
        Self { muted_fg, link, background, ..self }
    }

    /// The colours to draw a private message in the text layout.
    fn for_private(self) -> Self {
        Self { muted_fg: self.private_muted_fg, link: self.private_link, own_name: self.private_own_name, background: self.private_bg, ..self }
    }
}

/// The part of a [`MessageLook`] that a run of text and images needs.
#[derive(Clone, Copy, Default)]
struct FlowLook {
    link: Hsla,
    /// What the text stands on. The colours a sender chose are made readable against it.
    background: Hsla,
    border: Hsla,
    max_image_size: f32,
}

impl From<MessageLook> for FlowLook {
    fn from(look: MessageLook) -> Self {
        Self { link: look.link, background: look.background, border: look.border, max_image_size: look.max_image_size }
    }
}

/// A place in the text of the log: a row and a byte offset in its text. Rows are numbered in reading order (see [`row_id`]),
/// so places are ordered as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct TextPosition {
    row: u64,
    offset: usize,
}

/// The id of one row of a message: the message's own id, then the row's place in it. Every row counts, also images and the
/// frame of a code block; [`Rows`] and [`selectable_rows`] number them alike.
fn row_id(message: u32, row: u32) -> u64 {
    (u64::from(message) << 32) | u64::from(row)
}

fn message_of_row(row: u64) -> u32 {
    (row >> 32) as u32
}

/// The text selected by dragging, shared by a view and every [`SelectableTextRow`] it draws.
///
/// Both ends are places in the text, not on the screen, so the selection stays on the same words while the log scrolls,
/// grows, or drops old messages, and can reach messages that are not drawn. Its text is read from the messages when it is
/// copied ([`Self::selected_text`]).
#[derive(Clone, Default)]
struct SelectionState(Rc<RefCell<SelectionInner>>);

/// What a press selects, by the number of clicks: as in text editors, two take a word and three the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Grain {
    #[default]
    Character,
    Word,
    Row,
}

impl Grain {
    fn of_clicks(count: usize) -> Self {
        match count {
            0 | 1 => Self::Character,
            2 => Self::Word,
            _ => Self::Row,
        }
    }
}

/// The word at `offset`, or the one character there that belongs to none. Names of files, models and channels, numbers and
/// addresses are one word, without the punctuation of the sentence around them.
fn word_around(text: &str, offset: usize) -> Range<usize> {
    let joins = |c: char| matches!(c, '_' | '-' | '.' | '/' | ':' | '@' | '#' | '~' | '+' | '%' | '=' | '&' | '?');
    let in_word = |c: char| c.is_alphanumeric() || joins(c);
    let (before, after) = text.split_at(offset);
    let start = before.trim_end_matches(in_word).len();
    let end = text.len() - after.trim_start_matches(in_word).len();
    let around = |c: char| matches!(c, '.' | ':' | '-' | '?' | '=' | '&' | '+' | '%');
    let word = &text[start..end];
    let start = start + (word.len() - word.trim_start_matches(around).len());
    let end = start + text[start..end].trim_end_matches(around).len();
    if (start..=end).contains(&offset) && start < end {
        return start..end;
    }
    match (after.chars().next(), before.chars().next_back()) {
        (Some(c), _) => offset..offset + c.len_utf8(),
        (None, Some(c)) => offset - c.len_utf8()..offset,
        (None, None) => offset..offset,
    }
}

#[derive(Default)]
struct SelectionInner {
    dragging: bool,
    /// Where the mouse button went down, and where the pointer was last during the drag.
    pressed_at: Option<Point<Pixels>>,
    pointer: Option<Point<Pixels>>,
    /// Where the drag began. `None` as long as there was no text to begin at.
    anchor: Option<TextPosition>,
    /// Where it is now. `None` until the pointer has moved far enough to be a drag.
    head: Option<TextPosition>,
    /// What the selection grows by.
    grain: Grain,
    /// The word or the row that the drag began with. The selection never gets smaller than it.
    origin: Option<(TextPosition, TextPosition)>,
    /// Everything is selected, also what is added later. Beginning a drag ends it.
    select_all: bool,
    /// The rows on screen, from top to bottom.
    drawn: Vec<DrawnRow>,
}

struct DrawnRow {
    row: u64,
    text: SharedString,
    layout: TextLayout,
    bounds: Bounds<Pixels>,
}

impl DrawnRow {
    /// The character boundary nearest to `position`.
    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let offset = match self.layout.index_for_position(position) {
            Ok(offset) => offset,
            Err(offset) => return offset.min(self.text.len()),
        };
        let Some(character) = self.text.get(offset..).and_then(|rest| rest.chars().next()) else { return offset.min(self.text.len()) };
        let next = offset + character.len_utf8();
        let (Some(start), Some(end)) = (self.layout.position_for_index(offset), self.layout.position_for_index(next)) else { return offset };
        // The last character of a wrapped line ends on the next one.
        let width = if end.y == start.y { end.x - start.x } else { self.layout.line_height().half() };
        if position.x > start.x + width.half() { next } else { offset }
    }
}

/// Below this many pixels of movement, a mouse-down/mouse-up pair is treated as a plain click (open a
/// link, if any) rather than the start/end of a selection drag.
const SELECTION_DRAG_TOLERANCE: Pixels = px(3.0);

impl SelectionInner {
    /// The row nearest to `position` and the offset in it: between two rows, the start of the lower one.
    fn row_at(&self, position: Point<Pixels>) -> Option<(&DrawnRow, usize)> {
        match self.drawn.iter().find(|row| position.y < row.bounds.bottom()) {
            Some(row) if position.y < row.bounds.top() => Some((row, 0)),
            Some(row) => Some((row, row.offset_at(position))),
            None => self.drawn.last().map(|row| (row, row.text.len())),
        }
    }

    fn place_at(&self, position: Point<Pixels>) -> Option<TextPosition> {
        self.row_at(position).map(|(row, offset)| TextPosition { row: row.row, offset })
    }

    /// Both ends of the word or row at `position`, or the one place there if characters are selected.
    fn grain_at(&self, position: Point<Pixels>) -> Option<(TextPosition, TextPosition)> {
        let (row, offset) = self.row_at(position)?;
        let range = match self.grain {
            Grain::Character => offset..offset,
            Grain::Word => word_around(&row.text, offset),
            Grain::Row => 0..row.text.len(),
        };
        Some((TextPosition { row: row.row, offset: range.start }, TextPosition { row: row.row, offset: range.end }))
    }

    /// The two ends in reading order, unless everything is selected.
    fn ends(&self) -> Option<(TextPosition, TextPosition)> {
        let (anchor, head) = (self.anchor?, self.head?);
        Some((anchor.min(head), anchor.max(head)))
    }
}

impl SelectionState {
    /// Forgets the rows on screen: they are about to be drawn again.
    fn start_frame(&self) {
        self.0.borrow_mut().drawn.clear();
    }

    /// The mouse button went down, for the `clicks`th time in quick succession.
    fn start(&self, position: Point<Pixels>, clicks: usize) {
        let mut inner = self.0.borrow_mut();
        inner.dragging = true;
        inner.select_all = false;
        inner.pressed_at = Some(position);
        inner.pointer = Some(position);
        inner.grain = Grain::of_clicks(clicks);
        inner.origin = None;
        if inner.grain == Grain::Character {
            inner.anchor = inner.place_at(position);
            inner.head = None;
        } else {
            inner.origin = inner.grain_at(position);
            (inner.anchor, inner.head) = inner.origin.unzip();
        }
    }

    /// Selects everything ("Select All" of the log's context menu).
    fn select_all(&self) {
        let mut inner = self.0.borrow_mut();
        inner.select_all = true;
        inner.dragging = false;
    }

    /// Selects nothing and ends a drag.
    fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        *inner = SelectionInner { drawn: std::mem::take(&mut inner.drawn), ..Default::default() };
    }

    /// The pointer is at `position` now, or the rows below it have moved.
    fn update(&self, position: Point<Pixels>) {
        let mut inner = self.0.borrow_mut();
        if !inner.dragging {
            return;
        }
        inner.pointer = Some(position);
        if let (Some((start, end)), Some((first, last))) = (inner.origin, inner.grain_at(position)) {
            let (anchor, head) = if first < start { (end, first) } else { (start, last.max(end)) };
            (inner.anchor, inner.head) = (Some(anchor), Some(head));
            return;
        }
        let place = inner.place_at(position);
        if inner.anchor.is_none() {
            inner.anchor = place;
        }
        if inner.head.is_some() || inner.pressed_at.is_some_and(|pressed_at| Self::is_meaningful_drag(pressed_at, position)) {
            inner.head = place;
        }
    }

    fn end(&self) {
        self.0.borrow_mut().dragging = false;
    }

    fn is_dragging(&self) -> bool {
        self.0.borrow().dragging
    }

    /// Where the pointer is, during a drag.
    fn dragged_to(&self) -> Option<Point<Pixels>> {
        let inner = self.0.borrow();
        inner.pointer.filter(|_| inner.dragging)
    }

    fn is_meaningful_drag(anchor: Point<Pixels>, current: Point<Pixels>) -> bool {
        let dx = if anchor.x > current.x { anchor.x - current.x } else { current.x - anchor.x };
        let dy = if anchor.y > current.y { anchor.y - current.y } else { current.y - anchor.y };
        dx > SELECTION_DRAG_TOLERANCE || dy > SELECTION_DRAG_TOLERANCE
    }

    /// `true` if a mouse-up at `position` should be treated as a plain click (e.g. open a link) rather
    /// than the end of a selection drag.
    fn is_click(&self, position: Point<Pixels>) -> bool {
        let inner = self.0.borrow();
        inner.pressed_at.is_none_or(|pressed_at| !Self::is_meaningful_drag(pressed_at, position))
    }

    /// The selected part of a row's text. `None` if nothing in it is selected.
    fn range_in(&self, row: u64, text: &str) -> Option<Range<usize>> {
        let inner = self.0.borrow();
        let mut range = 0..text.len();
        if !inner.select_all {
            let (start, end) = inner.ends()?;
            if row < start.row || row > end.row {
                return None;
            }
            if row == start.row {
                range.start = start.offset;
            }
            if row == end.row {
                range.end = end.offset.min(range.end);
            }
        }
        (range.start < range.end).then_some(range)
    }

    /// The messages of `all` the selection may touch.
    fn messages(&self, all: Range<u32>) -> Range<u32> {
        let inner = self.0.borrow();
        if inner.select_all {
            return all;
        }
        let Some((start, end)) = inner.ends() else { return 0..0 };
        message_of_row(start.row).max(all.start)..(message_of_row(end.row) + 1).min(all.end)
    }

    /// The selected text of one message, its rows on lines of their own. `None` if nothing in it is selected.
    fn selected_text(&self, message: u32, document: &Document) -> Option<String> {
        let rows = selectable_rows(document);
        let selected = rows.iter().filter_map(|(row, text)| text.get(self.range_in(row_id(message, *row), text)?));
        let text = selected.collect::<Vec<_>>().join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// Notes a row that is on screen now, for finding the text below the pointer.
    fn row_drawn(&self, row: DrawnRow) {
        self.0.borrow_mut().drawn.push(row);
    }
}

/// Follows the mouse, wherever it is, while text is being selected in the view this is part of. `on_move` runs after each
/// move.
fn follow_drag(selection: SelectionState, on_move: impl Fn(&mut App) + 'static) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |_, (), window, _| {
            if !selection.is_dragging() {
                return;
            }
            // Listeners last for one frame, so they are set again whenever the view is drawn during the drag.
            let view = window.current_view();
            window.on_mouse_event({
                let selection = selection.clone();
                move |event: &MouseMoveEvent, phase, _, cx| {
                    if !phase.bubble() {
                        return;
                    }
                    if event.dragging() {
                        selection.update(event.position);
                        on_move(cx);
                    } else {
                        // The button was released where the window did not see it.
                        selection.end();
                    }
                    cx.notify(view);
                }
            });
            // Before the other listeners: a click on a link goes no further than the link.
            window.on_mouse_event(move |event: &MouseUpEvent, phase, _, cx| {
                if phase.capture() {
                    selection.update(event.position);
                    selection.end();
                    cx.notify(view);
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// A single row of chat text (STEP 5.5): renders like a plain `StyledText`, optionally with clickable
/// link ranges (replacing what used to be `InteractiveText`), and additionally participates in the
/// view's drag-to-select ([`SelectionState`]). A thin custom [`Element`] (not a builder-style
/// composition) because painting a selection highlight *and* hit-testing clicks against character
/// ranges both need the row's resolved `TextLayout`, which only exists inside `paint`/after `prepaint`.
struct SelectableTextRow {
    id: gpui::ElementId,
    text: SharedString,
    styled_text: StyledText,
    click_ranges: Rc<Vec<Range<usize>>>,
    click_hrefs: Rc<Vec<String>>,
    row_id: u64,
    selection: SelectionState,
}

impl SelectableTextRow {
    fn new(
        row_id: u64,
        text: impl Into<SharedString>,
        runs: Vec<gpui::TextRun>,
        click_ranges: Vec<Range<usize>>,
        click_hrefs: Vec<String>,
        selection: SelectionState,
    ) -> Self {
        let text = text.into();
        let styled_text = StyledText::new(text.clone()).with_runs(runs);
        Self {
            id: ("chat-row", row_id).into(),
            text,
            styled_text,
            click_ranges: Rc::new(click_ranges),
            click_hrefs: Rc::new(click_hrefs),
            row_id,
            selection,
        }
    }

    fn href_at(&self, char_index: usize) -> Option<&str> {
        let i = self.click_ranges.iter().position(|r| r.contains(&char_index))?;
        Some(self.click_hrefs[i].as_str())
    }
}

impl Element for SelectableTextRow {
    type RequestLayoutState = ();
    type PrepaintState = Hitbox;

    fn id(&self) -> Option<gpui::ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled_text.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Hitbox {
        self.styled_text.prepaint(id, inspector_id, bounds, &mut (), window, cx);
        window.insert_hitbox(bounds, HitboxBehavior::Normal)
    }

    fn paint(
        &mut self,
        global_id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        hitbox: &mut Hitbox,
        window: &mut Window,
        cx: &mut App,
    ) {
        let text_layout = self.styled_text.layout().clone();
        self.styled_text.paint(global_id, None, bounds, &mut (), &mut (), window, cx);

        if let Some(range) = self.selection.range_in(self.row_id, &self.text) {
            paint_selection_highlight(&range, &text_layout, &bounds, window, cx);
        }
        self.selection.row_drawn(DrawnRow { row: self.row_id, text: self.text.clone(), layout: text_layout.clone(), bounds });

        if self.selection.is_dragging() {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
        } else {
            let mouse_position = window.mouse_position();
            if let Ok(ix) = text_layout.index_for_position(mouse_position) {
                if self.href_at(ix).is_some() {
                    window.set_cursor_style(CursorStyle::PointingHand, hitbox);
                }
            }
        }

        // Also while dragging: every press begins a drag, and only `is_click` tells a click from it.
        if !self.click_ranges.is_empty() {
            let text_layout = text_layout.clone();
            let click_ranges = self.click_ranges.clone();
            let click_hrefs = self.click_hrefs.clone();
            let selection = self.selection.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if !phase.bubble() || !bounds.contains(&event.position) || !selection.is_click(event.position) {
                    return;
                }
                let Ok(ix) = text_layout.index_for_position(event.position) else { return };
                if let Some(i) = click_ranges.iter().position(|r| r.contains(&ix)) {
                    cx.stop_propagation();
                    handle_link_click(&click_hrefs[i], window, cx);
                }
            });
        }
    }
}

/// Paints the selection highlight over `range`, split into up to three quads for a multi-line selection
/// (first line from the selection start to the row's right edge, full-width middle lines, last line
/// from the row's left edge to the selection end) — ported from `gpui-component`'s
/// `Inline::paint_selection` (`text/inline.rs`, MIT-licensed, read directly from the vendored dependency
/// source; not reachable from outside that crate). A single-line selection collapses to just the first
/// quad, `start`/`end` sharing one line.
fn paint_selection_highlight(range: &Range<usize>, text_layout: &TextLayout, bounds: &Bounds<Pixels>, window: &mut Window, cx: &mut App) {
    let Some(start_position) = text_layout.position_for_index(range.start) else { return };
    let Some(end_position) = text_layout.position_for_index(range.end) else { return };
    let line_height = text_layout.line_height();
    let color = cx.theme().selection;

    if start_position.y == end_position.y {
        window.paint_quad(quad(
            Bounds::from_corners(start_position, point(end_position.x, end_position.y + line_height)),
            px(0.),
            color,
            Edges::default(),
            gpui::transparent_black(),
            gpui::BorderStyle::default(),
        ));
        return;
    }

    window.paint_quad(quad(
        Bounds::from_corners(start_position, point(bounds.right(), start_position.y + line_height)),
        px(0.),
        color,
        Edges::default(),
        gpui::transparent_black(),
        gpui::BorderStyle::default(),
    ));
    if end_position.y > start_position.y + line_height {
        window.paint_quad(quad(
            Bounds::from_corners(point(bounds.left(), start_position.y + line_height), point(bounds.right(), end_position.y)),
            px(0.),
            color,
            Edges::default(),
            gpui::transparent_black(),
            gpui::BorderStyle::default(),
        ));
    }
    window.paint_quad(quad(
        Bounds::from_corners(point(bounds.left(), end_position.y), point(end_position.x, end_position.y + line_height)),
        px(0.),
        color,
        Edges::default(),
        gpui::transparent_black(),
        gpui::BorderStyle::default(),
    ));
}

/// Link schemes rumble actually acts on when clicked. The sanitizer allows a much broader set
/// (`chat::sanitize::ALLOWED_LINK_SCHEMES`, matching the original's own allowlist so links from other
/// clients render as links instead of being stripped to plain text), but STEP 5 doesn't implement
/// `clientid:`/`channelid:`'s original in-app behavior (jump to a user/channel that *this* client's own
/// UI dragged into the chat box — a compose-side feature no STEP 5 PLAN.md bullet asks for) or handlers
/// for the more exotic external schemes (`spotify:`, `steam:`, `irc:`, `gg:`, `xmpp:`, `skype:`, `rtmp:`,
/// `magnet:`). Clicking any of those is a silent no-op rather than guessing at OS-registered-handler
/// behavior this port can't verify.
///
/// The others open behind a confirmation dialog with a "don't ask me again" checkbox (`LinkWarningPreference`, which
/// lasts until rumble is closed).
fn handle_link_click(href: &str, window: &mut Window, cx: &mut App) {
    let scheme = href.split(':').next().unwrap_or("").to_ascii_lowercase();
    if !matches!(scheme.as_str(), "http" | "https" | "mailto" | "mumble" | "gemini" | "ftp") {
        return;
    }
    if !cx.global::<LinkWarningPreference>().warn_on_external_link {
        cx.open_url(href);
        return;
    }

    let href = href.to_string();
    // Created once, before `open_alert_dialog`, and shared (via `Rc`) by every re-render of the dialog's
    // content — a fresh `Cell` created *inside* the builder closure would reset to `false` on every
    // re-render instead of remembering the checkbox's last click.
    let dont_ask_again = Rc::new(Cell::new(false));
    // STEP 5.9: `Dialog::confirm()` (a one-call OK+Cancel preset) is gone at `git` HEAD — its own former
    // implementation was exactly this: show the Cancel button (hidden by default, an "alert" with just OK
    // otherwise) and disable click-outside/close-icon dismissal, so a definite choice is required.
    // `AlertDialog` is that same shape restored (its own `.show_cancel(...)`, and `overlay_closable`/
    // `close_button` both already default `false`) — a plain `Dialog`'s `.on_ok(...)` alone renders no
    // visible button at all, only the Enter-key shortcut, which is the real reason this switched from
    // `Dialog` to `AlertDialog` (found live-testing STEP 8's dialogs; this one predates STEP 8 but had the
    // exact same gap).
    window.open_alert_dialog(cx, move |alert, _window, _cx| {
        let href = href.clone();
        let dont_ask_again = dont_ask_again.clone();
        alert
            .title("Open external link")
            .child(
                v_flex()
                    .gap_3()
                    .child("You are about to open an external site from chat:")
                    .child(div().font_weight(FontWeight::BOLD).child(href.clone()))
                    .child(Checkbox::new("dont-ask-again-for-links").label("Don't ask me again").on_click({
                        let dont_ask_again = dont_ask_again.clone();
                        move |checked, _window, _cx| dont_ask_again.set(*checked)
                    })),
            )
            .button_props(DialogButtonProps::default().ok_text("Open").show_cancel(true))
            .on_ok(move |_, _window, cx| {
                if dont_ask_again.get() {
                    cx.global_mut::<LinkWarningPreference>().warn_on_external_link = false;
                }
                cx.open_url(&href);
                true
            })
    });
}

pub struct ChatView {
    log: ChatLog,
    message_box: Entity<MessageBox>,
    net: Rc<NetworkBridge>,
    roster: Entity<RosterView>,
    my_name: String,
    /// The scroll position and the heights of the messages drawn so far. While it follows the tail, the end of the log stays
    /// in view; scrolling up ends that and scrolling back to the end resumes it.
    list: ListState,
    /// The ids of the messages `list` knows about.
    listed: Range<u32>,
    /// The text style the heights in `list` were measured with.
    measured_style: Option<(TextStyle, Pixels)>,
    /// How the messages in `list` were measured.
    layout: ChatLayout,
    /// Whether the end of the log was out of view when it was last drawn: the "Scroll to bottom" button is shown.
    scrolled_up: bool,
    images: DecodedImages,
    selection: SelectionState,
    /// Scrolls the log while a selection is dragged beyond its edge.
    auto_scroll: Option<Task<()>>,
    /// STEP 5.5: lets the log itself (as opposed to the compose `Input`) hold keyboard focus, which
    /// [`CopySelection`]'s `"ChatLog"`-scoped keybinding needs to fire at all.
    focus_handle: FocusHandle,
    /// Bugfix: right-clicking a message bubble used to also trigger the log container's own
    /// `.context_menu(...)` on the exact same click (nesting two `ContextMenuExt` menus, one on the
    /// bubble and one on its ancestor, both fire — `gpui-component`'s vendored `ContextMenu` element
    /// never calls `stop_propagation`), showing two overlapping popups where the bottom one was
    /// unreachable/unresponsive. Fixed by having only *one* context menu (the container's) and letting
    /// a bubble's own `on_mouse_down(Right, ..)` just record which message was clicked here (its id, not
    /// the formatted text itself — see `format_message_for_clipboard`'s doc);
    /// the container's builder reads (and clears, via `Option::take`) this to decide whether to prepend
    /// a "Copy message" item, so a later right-click elsewhere doesn't stick to a stale message.
    right_clicked_message: Option<u32>,
    /// Why the last Enter did not send (UX-01, STEP 9.5), shown above the message box until it no longer holds. The
    /// text is kept.
    not_sent: Option<NotSent>,
    /// The placeholder last pushed into `message_box`, so `render` only calls `set_placeholder` when the target
    /// actually changed (F14: the placeholder names the channel a message will go to).
    placeholder: String,
    _message_box_events: Subscription,
}

/// Where a message typed into the compose box would go right now (UX-01/F14, STEP 9.5). The compose box
/// always targets the local user's *current* channel, never the roster selection.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ComposeTarget {
    /// No connection (no local session).
    NotConnected,
    /// Connected, but the local user's own `UserState` (and so their channel) has not arrived yet.
    Joining,
    Channel { id: u32, name: String },
}

fn compose_target(roster: &crate::state::Roster) -> ComposeTarget {
    if roster.my_session.is_none() {
        return ComposeTarget::NotConnected;
    }
    match roster.my_channel_id() {
        Some(id) => ComposeTarget::Channel { id, name: roster.channel_display_name(id).unwrap_or("channel").to_string() },
        None => ComposeTarget::Joining,
    }
}

/// The compose box placeholder for `target` (F14): says where the text goes, or why it can't go anywhere.
fn compose_placeholder(target: ComposeTarget) -> String {
    match target {
        ComposeTarget::NotConnected => "Not connected".to_string(),
        ComposeTarget::Joining => "Joining the server…".to_string(),
        ComposeTarget::Channel { name, .. } => format!("Message {name}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NotSent {
    NotConnected,
    Joining,
    TooLong(TooLong),
    /// The server leaves no formatting in messages, and images are formatting.
    ImagesNotAllowed,
}

impl NotSent {
    /// `None` if a message can be sent to `target`.
    fn because_of(target: &ComposeTarget) -> Option<Self> {
        match target {
            ComposeTarget::NotConnected => Some(Self::NotConnected),
            ComposeTarget::Joining => Some(Self::Joining),
            ComposeTarget::Channel { .. } => None,
        }
    }

    fn text(self) -> SharedString {
        match self {
            Self::NotConnected => "Not sent: you're not connected to a server. Your text is kept.".into(),
            Self::Joining => "Not sent: still joining the server. Try again in a moment.".into(),
            Self::TooLong(too_long) => too_long_text(too_long),
            Self::ImagesNotAllowed => "This server doesn't accept images.".into(),
        }
    }
}

impl ChatView {
    /// Notification sounds for incoming messages are triggered centrally by the event loop (`event_loop.rs`)
    /// (mirroring `NetEvent::TextMessage` straight into `state::ChatLog::push_incoming`'s returned
    /// `SoundEvent`) — unlike `RosterView`'s mute/deafen toolbar, nothing in this view plays a sound
    /// from a local, non-network-driven action, so it has no need for its own `SoundEngine` handle.
    pub fn new(window: &mut Window, cx: &mut Context<Self>, net: Rc<NetworkBridge>, roster: Entity<RosterView>) -> Self {
        let message_box = cx.new(|cx| MessageBox::new(&roster, window, cx));
        let subscription = cx.subscribe_in(&message_box, window, Self::on_message_box_event);
        cx.observe_global::<SettingsStore>(|_, cx| cx.notify()).detach();
        cx.on_release(|view, cx| view.images.clear(cx)).detach();
        Self {
            log: ChatLog::default(),
            message_box,
            net,
            roster,
            my_name: String::new(),
            list: Self::new_list(),
            listed: 0..0,
            measured_style: None,
            layout: ChatLayout::default(),
            scrolled_up: false,
            images: DecodedImages::default(),
            selection: SelectionState::default(),
            auto_scroll: None,
            focus_handle: cx.focus_handle(),
            right_clicked_message: None,
            not_sent: None,
            // The first render sets it.
            placeholder: String::new(),
            _message_box_events: subscription,
        }
    }

    /// Moves to `window` with the log and the message being written.
    pub(crate) fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.message_box.update(cx, |message_box, cx| message_box.rehost(window, cx));
        self._message_box_events = cx.subscribe_in(&self.message_box, window, Self::on_message_box_event);
        // The new field has none yet.
        self.placeholder.clear();
        self.auto_scroll = None;
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn written(&self, cx: &App) -> String {
        self.message_box.read(cx).text(cx)
    }

    /// Read-only: messages are added with the `push_…` methods and `log_outgoing`, which also decide whether to scroll.
    pub fn log(&self) -> &ChatLog {
        &self.log
    }

    fn new_list() -> ListState {
        let list = ListState::new(0, ListAlignment::Top, LIST_OVERDRAW);
        list.set_follow_mode(FollowMode::Tail);
        list
    }

    /// Runs `f`, which adds a message to the log. The log follows if its end is in view (as in other chat programs), and
    /// stays where it is for somebody who scrolled up to read.
    fn follow_bottom<T>(&mut self, f: impl FnOnce(&mut ChatLog) -> T) -> T {
        // The list resumes following only when it is drawn, which may still be to come.
        if self.list.is_scrolled_to_end() == Some(true) {
            self.scroll_to_bottom_now();
        }
        f(&mut self.log)
    }

    /// Folds an incoming `TextMessage` into the log, see [`follow_bottom`](Self::follow_bottom).
    pub fn push_incoming(&mut self, message: &TextMessage, sender_name: Option<String>) -> SoundEvent {
        self.follow_bottom(|log| log.push_incoming(message, sender_name))
    }

    /// Folds a server notice into the log the same way `push_incoming` does — see that method's doc.
    pub fn push_system_message(&mut self, text: impl Into<String>) {
        self.follow_bottom(|log| log.push_system_message(text));
    }

    /// Bugfix: like `push_system_message`, but for the server's (possibly HTML-formatted) welcome text
    /// — see `ChatLog::push_sanitized_system_message`'s doc.
    pub fn push_sanitized_system_message(&mut self, html: &str) {
        self.follow_bottom(|log| log.push_sanitized_system_message(html));
    }

    /// Shows a message the user sent, which the server does not send back. Always goes to the end of the log: whoever sends
    /// wants to see it there. The caller notifies the view, as after `push_incoming`.
    pub fn log_outgoing(
        &mut self,
        scope: MessageScope,
        sender_name: String,
        sender_session: Option<u32>,
        channel_id: Option<u32>,
        target_session: Option<u32>,
        html: &str,
    ) {
        self.log.push_outgoing(scope, sender_name, sender_session, channel_id, target_session, html);
        self.scroll_to_bottom_now();
    }

    /// Goes to the end of the log and follows it.
    fn scroll_to_bottom_now(&self) {
        self.list.set_follow_mode(FollowMode::Tail);
    }

    /// Tells the list and the image cache what happened to the log since the last frame.
    fn follow_log(&mut self, cx: &mut App) {
        let ids = self.log.ids();
        if ids == self.listed {
            return;
        }
        let known = self.listed.len();
        let dropped = (ids.start - self.listed.start).min(known as u32) as usize;
        let added = ids.end - ids.start.max(self.listed.end);
        self.list.splice(0..dropped, 0);
        self.list.splice(known - dropped..known - dropped, added as usize);
        self.listed = ids;
        if !self.images.is_empty() {
            let kept: BTreeSet<u64> = self.log.messages.iter().flat_map(|message| message.document.images()).map(|image| image.source.id()).collect();
            self.images.retain(|image| kept.contains(&image.id()), cx);
        }
    }

    /// Runs after each move of the mouse during a drag.
    fn on_drag(&mut self, cx: &mut Context<Self>) {
        if self.auto_scroll.is_some() || self.auto_scroll_distance() == px(0.) {
            return;
        }
        self.auto_scroll = Some(cx.spawn(async move |view, cx| {
            loop {
                cx.background_executor().timer(AUTO_SCROLL_INTERVAL).await;
                if !view.update(cx, Self::auto_scroll_step).unwrap_or(false) {
                    break;
                }
            }
        }));
    }

    /// How far the log scrolls in one step: further the further the pointer is outside it, nothing when it is inside.
    fn auto_scroll_distance(&self) -> Pixels {
        let Some(pointer) = self.selection.dragged_to() else { return px(0.) };
        let view = self.list.viewport_bounds();
        let step = |outside: Pixels| (outside / 4.).clamp(px(2.), px(60.));
        if pointer.y < view.top() {
            -step(view.top() - pointer.y)
        } else if pointer.y > view.bottom() {
            step(pointer.y - view.bottom())
        } else {
            px(0.)
        }
    }

    /// Returns whether to go on.
    fn auto_scroll_step(&mut self, cx: &mut Context<Self>) -> bool {
        // The rows drawn after the previous step are below the pointer now.
        if let Some(pointer) = self.selection.dragged_to() {
            self.selection.update(pointer);
            cx.notify();
        }
        let distance = self.auto_scroll_distance();
        if distance == px(0.) {
            self.auto_scroll = None;
            return false;
        }
        self.list.scroll_by(distance);
        true
    }

    /// The local user's display name, used to label their own outgoing messages in the scrollback (the
    /// server never echoes a `TextMessage` back to its sender — see `state::chat`'s module doc).
    pub fn set_my_name(&mut self, name: String) {
        self.my_name = name;
    }

    /// The box is emptied only after its text was actually sent (UX-01); otherwise `not_sent` says why it stayed.
    fn on_message_box_event(&mut self, message_box: &Entity<MessageBox>, event: &MessageBoxEvent, window: &mut Window, cx: &mut Context<Self>) {
        cx.notify();
        let reading = match event {
            MessageBoxEvent::Submitted(reading) => *reading,
            MessageBoxEvent::Changed => {
                self.not_sent = None;
                return;
            }
            MessageBoxEvent::ImageRefused => {
                self.not_sent = Some(NotSent::ImagesNotAllowed);
                return;
            }
        };
        let Some(html) = message_box.read(cx).html(reading, cx) else { return };
        let roster = self.roster.read(cx).roster();
        let target = compose_target(roster);
        let limits = roster.limits;
        let HtmlLength { whole, without_images } = HtmlLength::of(&html);
        self.not_sent = NotSent::because_of(&target)
            .or_else(|| (!limits.html && message_box.read(cx).has_images()).then_some(NotSent::ImagesNotAllowed))
            .or_else(|| limits.exceeded_by(whole, without_images).map(NotSent::TooLong));
        let (None, ComposeTarget::Channel { id: channel_id, .. }) = (self.not_sent, target) else { return };
        let my_session = roster.my_session;
        self.net.send_text_message(channel_id, html.clone());
        self.log_outgoing(MessageScope::Channel, self.my_name.clone(), my_session, Some(channel_id), None, &html);
        message_box.update(cx, |message_box, cx| message_box.sent(window, cx));
    }

    /// Handler for the `"ctrl-c"`/`"cmd-c"` binding registered by this module's `init` (STEP 5.5) — a
    /// no-op with nothing selected, otherwise puts the current selection's plain text on the clipboard.
    fn on_copy_selection(&mut self, _action: &CopySelection, _window: &mut Window, cx: &mut Context<Self>) {
        self.copy_selection(cx);
    }

    /// The actual copy logic, shared between the `"ctrl-c"`/`"cmd-c"` keybinding above and the log
    /// context menu's "Copy" item (STEP 8.1) — the menu item's `on_click` only gets `&mut App`, not
    /// `Context<Self>`, so it can't fire the `CopySelection` action directly and instead calls this
    /// through the view entity (see `render`'s context-menu closure).
    fn copy_selection(&mut self, cx: &mut Context<Self>) {
        let text = self.format_selected_text(cx);
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// The selected text for the clipboard. From one message it is only what is selected. From several, each begins as
    /// [`format_message_line`] writes it, with a blank line between them, so that it reads like a transcript.
    fn format_selected_text(&self, cx: &App) -> String {
        let roster = self.roster.read(cx).roster();
        let selected = self.selection.messages(self.log.ids()).filter_map(|id| {
            let message = self.log.get(id)?;
            Some((message, self.selection.selected_text(id, &message.document)?))
        });
        let mut selected: Vec<_> = selected.collect();
        if selected.len() == 1 {
            return selected.remove(0).1;
        }
        selected.iter().map(|(message, text)| format_message_line(message, roster, text)).collect::<Vec<_>>().join("\n\n")
    }

    /// The per-message "Copy message" item's text — `None` if there is no message `id` any more
    /// (it was cleared or dropped between the right-click and the menu actually
    /// opening). Built lazily here, at menu-open time, rather than eagerly for every message on every
    /// render — see `right_clicked_message`'s doc for why only the id is recorded up front.
    fn format_message_for_clipboard(&self, id: u32) -> Option<String> {
        Some(self.log.get(id)?.document.to_plain_text())
    }

    /// The whole log as text, for a file: a line per message or notice, with the date.
    fn transcript(&self, cx: &App) -> String {
        let roster = self.roster.read(cx).roster();
        self.log.messages.iter().map(|message| transcript_line(message, roster) + "\n").collect()
    }

    /// The nodes of all messages for screen readers, as children of the log's node: one per message, named "Alice, 12:03:
    /// text". They cannot come from the drawn rows: a message would be missing while it is out of view, and be announced
    /// as new when it comes back. A new message is announced by its name, because the log is a live region; the user's own
    /// are not, they would only repeat what was just typed.
    fn accessible_messages(&self, scale: f32, cx: &App) -> impl FnOnce(&mut gpui::A11ySubtreeBuilder) + 'static {
        let roster = self.roster.read(cx).roster();
        let first = self.log.ids().start;
        let messages: Vec<_> = self.log.messages.iter().map(|message| (message.own, message_accessible_name(message, roster))).collect();
        let list = self.list.clone();
        move |tree| {
            for (index, (own, name)) in messages.into_iter().enumerate() {
                let mut node = accesskit::Node::new(gpui::Role::ListItem);
                node.set_label(name);
                if own {
                    node.set_live(accesskit::Live::Off);
                }
                if let Some(bounds) = list.bounds_for_item(index) {
                    let bounds = bounds.scale(scale);
                    node.set_bounds(accesskit::Rect {
                        x0: f64::from(bounds.left().as_f32()),
                        y0: f64::from(bounds.top().as_f32()),
                        x1: f64::from(bounds.right().as_f32()),
                        y1: f64::from(bounds.bottom().as_f32()),
                    });
                }
                tree.push_child(tree.synthetic_node_id(first + index as u32), node);
            }
        }
    }

    /// STEP 8.1: the log context menu's "Clear" — see `state::ChatLog::clear`'s doc for why this needs
    /// no confirmation. Also ends the selection. `pub(crate)` for the `ClearLog` shortcut (`ui/main_window.rs`).
    pub(crate) fn clear_log(&mut self, cx: &mut Context<Self>) {
        self.log.clear();
        self.selection.clear();
        self.scroll_to_bottom_now();
        cx.notify();
    }

    /// Bugfix: called by a message bubble's `on_mouse_down(Right, ..)` — see
    /// `right_clicked_message`'s doc for why a bubble no longer opens its own menu directly, and
    /// records only its id rather than pre-formatting its clipboard text right away.
    fn record_right_clicked_message(&mut self, id: u32) {
        self.right_clicked_message = Some(id);
    }

    /// Bugfix: called once by the log's single `.context_menu(...)` builder each time it opens — see
    /// `right_clicked_message`'s doc. `Option::take` both answers "was a bubble right-clicked?" and
    /// resets the flag so it can't leak into a later right-click elsewhere in the log.
    fn take_right_clicked_message(&mut self) -> Option<u32> {
        self.right_clicked_message.take()
    }

    /// One row of the list.
    fn render_row(&mut self, index: usize, base_style: &TextStyle, line_height: Pixels, look: MessageLook, cx: &mut Context<Self>) -> AnyElement {
        let id = self.log.ids().start + index as u32;
        let Some(message) = self.log.get(id) else { return div().into_any_element() };
        let mut rows = Rows::new(id, &self.selection, &mut self.images);
        let row = div().w_full();
        match self.layout {
            // The space to the next message, which also ends the log.
            ChatLayout::Bubbles => row.pb_2().child(render_message(message, &mut rows, base_style, look, &self.roster, cx)),
            ChatLayout::Text if message.is_system => row.pt_1().px_1().child(render_system_message(message, &mut rows, base_style, look)),
            ChatLayout::Text => {
                let previous = id.checked_sub(1).and_then(|id| self.log.get(id)).filter(|previous| message.continues(previous));
                let place = GroupPlace {
                    is_first: previous.is_none(),
                    is_last: !self.log.get(id + 1).is_some_and(|next| next.continues(message)),
                    has_new_time: previous.is_none_or(|previous| format_timestamp(previous.timestamp) != format_timestamp(message.timestamp)),
                };
                // Before a group and not after it: the height of a message must not change when the next one comes.
                row.when(place.is_first, |row| row.pt_1()).child(render_text_message(message, place, &mut rows, base_style, line_height, look, &self.roster, cx))
            }
        }
        .into_any_element()
    }

    /// Runs once the messages of a frame are laid out.
    fn after_layout(&mut self, cx: &mut Context<Self>) {
        self.images.end_frame(cx);
        let scrolled_up = !self.list.is_following_tail();
        if scrolled_up != self.scrolled_up {
            self.scrolled_up = scrolled_up;
            // A notification while drawing asks for no new frame.
            let view = cx.entity_id();
            cx.defer(move |cx| cx.notify(view));
        }
    }
}

/// How far beyond the edges of the log messages are laid out, so that their heights are known before they scroll into view.
const LIST_OVERDRAW: Pixels = px(1000.);

const AUTO_SCROLL_INTERVAL: Duration = Duration::from_millis(16);

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let base_style = message_text_style(window);
        let look = MessageLook::new(cx.theme(), MAX_IMAGE_DISPLAY_SIZE);
        let view = cx.entity();
        self.follow_log(cx);
        let measured_style = Some((base_style.clone(), window.rem_size()));
        if self.measured_style != measured_style {
            self.measured_style = measured_style;
            self.list.remeasure();
        }
        let layout = cx.try_global::<SettingsStore>().map(|store| store.settings().chat_layout).unwrap_or_default();
        if self.layout != layout {
            self.layout = layout;
            self.list.remeasure();
        }
        let line_height = base_style.line_height_in_pixels(window.rem_size());
        self.images.start_frame();
        self.selection.start_frame();
        let messages = list(self.list.clone(), cx.processor(move |view, index, _, cx| view.render_row(index, &base_style, line_height, look, cx)));
        let accessible_messages = window.is_a11y_active().then(|| self.accessible_messages(window.scale_factor(), cx));

        // UX-01/F14: keep the placeholder naming the current target, and drop a "not sent" notice once a
        // channel is available again (the kept text can now be sent with Enter).
        let target = compose_target(self.roster.read(cx).roster());
        if matches!(self.not_sent, Some(NotSent::NotConnected | NotSent::Joining)) && NotSent::because_of(&target).is_none() {
            self.not_sent = None;
        }
        let placeholder = compose_placeholder(target);
        if placeholder != self.placeholder {
            self.placeholder = placeholder.clone();
            self.message_box.update(cx, |message_box, cx| message_box.set_placeholder(placeholder, window, cx));
        }

        v_flex()
            .size_full()
            .child(
                div()
                    .relative()
                    .flex_1()
                    .overflow_hidden()
                    .child(
                        div()
                            .id("chat-log")
                            .debug_selector(|| "chat-log".to_string())
                            .key_context(CHAT_LOG_CONTEXT)
                            .track_focus(&self.focus_handle)
                            .on_action(cx.listener(Self::on_copy_selection))
                            // F07 (STEP 9.8): the transcript is a `Log` (the role GPUI Kit's own
                            // `MessageScroller` uses) and a polite live region, so a screen reader announces
                            // each new message by its accessible name. GPUI has no API for the `live`
                            // property, so it is written on this element's own AccessKit node the way GPUI
                            // Kit's `LiveRegion` does, through the synthetic-children hook; the messages
                            // inherit it (AccessKit's `live` is inherited from the parent).
                            .role(gpui::Role::Log)
                            .aria_label("Messages")
                            .when_some(accessible_messages, |el, messages| {
                                el.a11y_synthetic_children(|tree| {
                                    tree.parent_node().set_live(accesskit::Live::Polite);
                                    messages(tree);
                                })
                            })
                            .size_full()
                            // Begins a selection, which `follow_drag` continues and `SelectableTextRow` paints. Images, the
                            // sender's name and the channel badge stop the event: a press on them begins none.
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                                    view.focus_handle.focus(window, cx);
                                    view.selection.start(event.position, event.click_count);
                                    cx.notify();
                                }),
                            )
                            // STEP 8.1: log context menu — Copy/Select All (Qt's "standard" text-widget
                            // menu, even though drag-select + Ctrl/Cmd+C already covers Copy on their
                            // own) plus Clear, the gap that actually triggered this whole STEP.
                            //
                            // Bugfix: this is the *only* `.context_menu(...)` in the log now — a message
                            // bubble used to have its own nested one, which fired on the very same
                            // right-click as this one (see `right_clicked_message`'s doc) instead of
                            // opening a separate, working menu. A bubble's `on_mouse_down(Right, ..)`
                            // just records itself here; `Option::take` both reads it for *this* menu and
                            // resets it so it doesn't leak into a later right-click elsewhere in the log.
                            .context_menu({
                                let view = view.clone();
                                move |menu, _window, cx| {
                                    let nothing_to_export = view.read(cx).log.messages.is_empty();
                                    let clicked_message = view.update(cx, |view, _| {
                                        view.take_right_clicked_message().and_then(|id| view.format_message_for_clipboard(id))
                                    });
                                    let view_for_copy = view.clone();
                                    let view_for_select_all = view.clone();
                                    let view_for_export = view.clone();
                                    let view_for_clear = view.clone();
                                    let menu = if let Some(message_text) = clicked_message {
                                        menu.item(PopupMenuItem::new("Copy message").icon(IconName::Copy).on_click(move |_, _window, cx| {
                                            cx.write_to_clipboard(ClipboardItem::new_string(message_text.clone()));
                                        }))
                                        .separator()
                                    } else {
                                        menu
                                    };
                                    menu.item(PopupMenuItem::new("Copy").icon(IconName::Copy).on_click(move |_, _window, cx| {
                                        view_for_copy.update(cx, |view, cx| view.copy_selection(cx));
                                    }))
                                    .item(PopupMenuItem::new("Select All").on_click(move |_, _window, cx| {
                                        view_for_select_all.update(cx, |view, cx| {
                                            view.selection.select_all();
                                            cx.notify();
                                        });
                                    }))
                                    .separator()
                                    .item(
                                        PopupMenuItem::new("Export chat…")
                                            .icon(Icon::empty().path("icons/rumble/download.svg"))
                                            .disabled(nothing_to_export)
                                            .on_click(move |_, window, cx| {
                                                let text = view_for_export.read(cx).transcript(cx);
                                                let name = format!("chat {}.txt", format_date_and_time(SystemTime::now()).replace(':', "-"));
                                                let documents = directories::UserDirs::new().and_then(|dirs| dirs.document_dir().map(Path::to_path_buf));
                                                let problem = "Unable to export the chat";
                                                image_actions::save_file(text.into_bytes(), name, documents, problem, window.window_handle(), cx);
                                            }),
                                    )
                                    .item(PopupMenuItem::new("Clear").icon(IconName::Delete).on_click(move |_, _window, cx| {
                                        view_for_clear.update(cx, |view, cx| view.clear_log(cx));
                                    }))
                                }
                            })
                            .child(messages.size_full().pt_2().px_2().when(layout == ChatLayout::Text, |list| list.pb_1()))
                            // After the list, so that it finds it laid out.
                            .child(
                                canvas(
                                    {
                                        let view = view.clone();
                                        move |_, _, cx| view.update(cx, Self::after_layout)
                                    },
                                    |_, (), _, _| {},
                                )
                                .absolute()
                                .size_0(),
                            )
                            .child(follow_drag(self.selection.clone(), {
                                let view = view.clone();
                                move |cx| view.update(cx, Self::on_drag)
                            })),
                    )
                    .child(
                        // STEP 5.2: floating "scroll to bottom" button — the log had no way to jump back
                        // down after scrolling up to read history.
                        div().absolute().bottom_3().right_3().when(self.scrolled_up, |el| {
                            el.debug_selector(|| "chat-scroll-to-bottom".to_string()).child(
                                Button::new("scroll-to-bottom")
                                    .icon(Icon::new(IconName::ArrowDown))
                                    .tooltip("Scroll to bottom")
                                    .accessibility_label("Scroll to bottom")
                                    .on_click(move |_, _window, cx| {
                                        view.update(cx, |view, cx| {
                                            view.scroll_to_bottom_now();
                                            cx.notify();
                                        });
                                    }),
                            )
                        }),
                    ),
            )
            .child(
                v_flex()
                    .border_t_1()
                    .border_color(cx.theme().colors.border)
                    .when_some(self.not_sent, |this, not_sent| {
                        this.child(
                            div()
                                .id("chat-send-blocked")
                                .debug_selector(|| "chat-send-blocked".to_string())
                                .px_2()
                                .pt_2()
                                .text_sm()
                                .text_color(cx.theme().foreground)
                                .child(not_sent.text()),
                        )
                    })
                    .child(
                        div().id("chat-input").debug_selector(|| "chat-input".to_string()).child(self.message_box.clone()),
                    ),
            )
    }
}

/// Who a message is from, or to whom it went, as the bubble's header and the copied text say it.
fn message_sender_header(message: &ChatMessage, roster: &Roster) -> String {
    let sender = message.sender_name.as_deref().unwrap_or("Server");
    if message.scope == MessageScope::Private {
        if message.own {
            let name = message.target_session.and_then(|session| roster.users.get(&session)).map_or("someone", |user| &user.name);
            format!("To {name}")
        } else {
            format!("From {sender}")
        }
    } else {
        sender.to_string()
    }
}

/// The " (to #channel)"/" (to #channel, tree)" suffix for a channel/tree-scoped message's copy-text
/// header (see [`message_sender_header`]'s doc) — `None` under the same conditions the on-screen
/// channel badge below also has nothing to show (private/unscoped message, or a channel no longer
/// known locally).
fn message_channel_suffix(message: &ChatMessage, roster: &Roster) -> Option<String> {
    let channel_id = message.channel_id?;
    let name = &roster.channels.get(&channel_id)?.name;
    Some(if message.scope == MessageScope::Tree { format!(" (to #{name}, tree)") } else { format!(" (to #{name})") })
}

/// One line of clipboard-ready text for `body` — "[HH:MM] Header[ (to #channel)]: body" — combining
/// [`message_sender_header`]/[`message_channel_suffix`]/[`format_timestamp`], for a selection of several messages.
fn format_message_line(message: &ChatMessage, roster: &Roster, body: &str) -> String {
    format!("[{}] {}: {body}", format_timestamp(message.timestamp), sender_and_channel(message, roster))
}

/// A message or a notice in the exported chat: "[2026-12-24 01:29:03] Alice (to #Lobby): text".
fn transcript_line(message: &ChatMessage, roster: &Roster) -> String {
    let (time, body) = (format_date_and_time(message.timestamp), message.document.to_plain_text());
    let body = body.trim();
    if message.is_system {
        format!("[{time}] {body}")
    } else {
        format!("[{time}] {}: {body}", sender_and_channel(message, roster))
    }
}

/// "Alice (to #Lobby)".
fn sender_and_channel(message: &ChatMessage, roster: &Roster) -> String {
    message_sender_header(message, roster) + &message_channel_suffix(message, roster).unwrap_or_default()
}

/// F07 (STEP 9.8): what a screen reader says for one message: "Alice, 12:03: text", "To Bob, 12:03: text",
/// "Alice (to #Lobby), 12:03: text" for a message with a channel badge, and "12:03: text" for a notice
/// (shown without a sender on screen, F13). The text is the plain-text form the clipboard copy uses.
fn message_accessible_name(message: &ChatMessage, roster: &Roster) -> String {
    let time = format_timestamp(message.timestamp);
    let body = message.document.to_plain_text();
    let body = body.trim();
    if message.is_system {
        return format!("{time}: {body}");
    }
    format!("{}, {time}: {body}", sender_and_channel(message, roster))
}

/// What both layouts show of a message beside its text and time.
struct MessageHead {
    sender: AnyElement,
    channel: Option<AnyElement>,
}

/// The name and the channel of a message. A click on one selects it in the tree.
fn message_head(
    message: &ChatMessage,
    id: u32,
    sender_color: Hsla,
    muted_fg: Hsla,
    roster_entity: &Entity<RosterView>,
    roster: &Roster,
) -> MessageHead {
    // STEP 8.1: a private message's header reads "To <name>" (own — the recipient, via
    // `target_session`, see `ChatMessage::target_session`'s doc) or "From <name>" (incoming — the
    // sender) instead of the plain sender name every other scope uses, mirroring the original client's
    // own private-message log formatting. `click_target` is who clicking the header name selects in the
    // roster tree — the recipient for an own private message, the sender for everything else.
    let click_target = if message.scope == MessageScope::Private {
        if message.own { message.target_session.map(RowKind::User) } else { message.sender_session.map(RowKind::User) }
    } else {
        message.sender_session.map(RowKind::User)
    };
    let header_text = message_sender_header(message, roster);

    // STEP 5.5: clicking the header name selects `click_target` in the roster tree, mirroring the
    // original's `clientid:` log links (`Log::formatClientUser`) — only wired when a session is
    // actually known, which system/server messages never have.
    let sender_name_el = div().min_w_0().truncate().font_weight(FontWeight::BOLD).text_color(sender_color).child(header_text);
    let sender_name_el = match click_target {
        Some(target) => {
            let roster_entity = roster_entity.clone();
            sender_name_el
                .id(("chat-sender", id))
                .cursor_pointer()
                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                    // STEP 5.5: without this, the container's own `on_mouse_down` (which starts a text
                    // selection drag, see `ChatView::render`) would also see this same press.
                    cx.stop_propagation();
                    roster_entity.update(cx, |view, cx| {
                        view.select(target);
                        cx.notify();
                    });
                })
                .into_any_element()
        }
        None => sender_name_el.into_any_element(),
    };

    // STEP 5.5/8.1: small clickable "To #<channel name>" badge for channel-scoped messages (adding
    // "(Tree)" for a recursive/`MessageScope::Tree` send — STEP 8.1's channel context-menu message,
    // see PLAN.md's STEP 8.1 entry), selecting the channel in the roster tree — mirrors the original's
    // `channelid:` log links. `None` for private/unscoped messages (no single channel to point at) or
    // if the channel is no longer known locally (e.g. the sender's channel was since removed).
    let channel_badge = message.channel_id.and_then(|channel_id| {
        let name = &roster.channels.get(&channel_id)?.name;
        let label = if message.scope == MessageScope::Tree { format!("To #{name} (Tree)") } else { format!("To #{name}") };
        let roster_entity = roster_entity.clone();
        Some(
            div()
                .id(("chat-channel-badge", id))
                .min_w_0()
                // In a narrow chat the channel gives way before the name.
                .flex_shrink(1000.)
                .truncate()
                .cursor_pointer()
                .text_xs()
                .text_color(muted_fg)
                .child(label)
                .on_mouse_down(MouseButton::Left, move |_event, _window, cx| {
                    cx.stop_propagation();
                    roster_entity.update(cx, |view, cx| {
                        view.select(RowKind::Channel(channel_id));
                        cx.notify();
                    });
                })
                .into_any_element(),
        )
    });
    MessageHead { sender: sender_name_el, channel: channel_badge }
}

/// Where a message stands among those that belong together, see [`ChatMessage::continues`].
#[derive(Clone, Copy)]
struct GroupPlace {
    is_first: bool,
    is_last: bool,
    /// Whether its time differs from that of the message before it.
    has_new_time: bool,
}

/// A message in [`ChatLayout::Text`]: the time, the name, and the text in a column of its own, so that a long message
/// continues below its own beginning. Only the first of a group shows the name and the channel. `line_height` is that of the text.
#[expect(clippy::too_many_arguments, reason = "all of them are what one message is drawn from")]
fn render_text_message(
    message: &ChatMessage,
    place: GroupPlace,
    rows: &mut Rows,
    base_style: &TextStyle,
    line_height: Pixels,
    look: MessageLook,
    roster_entity: &Entity<RosterView>,
    cx: &Context<ChatView>,
) -> AnyElement {
    let id = rows.message;
    let is_private = message.scope == MessageScope::Private;
    let look = if is_private { look.for_private() } else { look };
    let mut style = base_style.clone();
    if is_private {
        style.color = look.private_fg;
    }
    let sender_color = if message.own {
        look.own_name
    } else {
        colors::username_color(message.sender_name.as_deref().unwrap_or("Server"), look.background, look.is_dark)
    };
    let MessageHead { sender, channel } = message_head(message, id, sender_color, look.muted_fg, roster_entity, roster_entity.read(cx).roster());
    // The small texts stand beside the first line of the message.
    let beside_first_line = || h_flex().flex_none().h(line_height).items_center();
    h_flex()
        .w_full()
        .items_start()
        .gap_2()
        .px_1()
        .py(px(1.))
        .when(is_private, |row| {
            row.bg(look.background).when(place.is_first, |row| row.rounded_t_md()).when(place.is_last, |row| row.rounded_b_md())
        })
        .debug_selector(move || format!("chat-text-{id}"))
        .on_mouse_down(MouseButton::Right, cx.listener(move |view, _event, _window, _cx| view.record_right_clicked_message(id)))
        // What the message before has said already still takes its room, so that the texts of a group are below each other.
        .child(
            beside_first_line()
                .when(!place.has_new_time, |time| time.invisible())
                .text_xs()
                .text_color(look.muted_fg)
                .child(format_timestamp(message.timestamp)),
        )
        .child(div().when(!place.is_first, |name| name.invisible()).flex_none().max_w(relative(0.3)).truncate().child(sender))
        .child(
            div()
                .debug_selector(move || format!("chat-text-body-{id}"))
                .flex_1()
                .min_w_0()
                .child(render_document(rows, &message.document, &style, look)),
        )
        .children(channel.filter(|_| place.is_first).map(|channel| beside_first_line().max_w(relative(0.25)).child(div().min_w_0().truncate().child(channel))))
        .into_any_element()
}

/// Renders one message as a themed, padded bubble (STEP 5.1 — the log used to be a flat, undecorated
/// list: no timestamp, no visual grouping, sender name the only thing distinguishing one message from the
/// next). Own outgoing messages get the theme's accent tint, everyone else's (and server-originated system
/// messages, `sender_name: None`) get a neutral one — `message.own` is set explicitly at push time (see
/// `state::chat`'s doc) rather than compared against the local display name, to sidestep a false positive
/// if another user happens to share it.
///
/// The bubble is in a full-width `h_flex` (own messages at the end, others at the start) and not a direct child of the
/// row: in a column it would be stretched to the full width, here it is as wide as its content, up to `max_w`. `w_full()`
/// on the header row inside keeps the time at the bubble's right edge.
fn render_message(
    message: &ChatMessage,
    rows: &mut Rows,
    base_style: &TextStyle,
    look: MessageLook,
    roster_entity: &Entity<RosterView>,
    cx: &Context<ChatView>,
) -> AnyElement {
    let id = rows.message;
    let roster = roster_entity.read(cx).roster();
    // STEP 5.5 (round 2 of feedback): a server-originated notice (`push_system_message` — connection
    // lifecycle, permission denials, roster activity) reads as a real chat message in a bubble, just
    // italicized, which puts it visually on par with something an actual person said. Rendered as a
    // single subtle inline line instead — "HH:MM Server: text", no bubble — confirmed with the user
    // (`/grill-me`) to apply uniformly to every kind of system message, not just roster activity.
    // Branches on the explicit `is_system` flag, not `sender_name.is_none()`: a real incoming message
    // whose actor isn't yet resolved in the roster also has `sender_name: None` and must still render
    // as a normal message, not an anonymized "Server:" line.
    if message.is_system {
        return render_system_message(message, rows, base_style, look);
    }

    let sender = message.sender_name.as_deref().unwrap_or("Server");
    let (bg, fg) = if message.own { (look.own_bubble_bg, look.own_bubble_fg) } else { (look.other_bubble_bg, look.other_bubble_fg) };
    let look = look.for_bubble(message.own);
    // Sender name color (STEP 5.2): a deterministic hash→hue for *other* users' names, an intentional
    // deviation from the reference client (which has no such algorithm at all — verified by searching
    // `Log.cpp`/the bundled `.qss` themes; see this STEP's summary). Left off the local user's own
    // messages, whose bubble has its own tint and uses the bubble's text colour instead. STEP 9.5 (F11):
    // the hue is kept but its lightness is clamped to 4.5:1 against the bubble (`ui::colors`).
    let sender_color = if message.own { fg } else { colors::username_color(sender, look.other_bubble_bg, look.is_dark) };

    let MessageHead { sender: sender_name_el, channel: channel_badge } = message_head(message, id, sender_color, look.muted_fg, roster_entity, roster);

    let whole_header = SharedString::from(format!("{}, {}", sender_and_channel(message, roster), format_date_and_time(message.timestamp)));

    // Bugfix: per-message "Copy message" — always copies this message's own text regardless of any
    // active drag-selection, unlike the log's own container-level "Copy" (still there for Select
    // All/Clear, see `ChatView::render`'s doc), which only ever worked when text was already
    // selected. This bubble used to have its *own* `.context_menu(...)`, nested inside the log
    // container's — both fired on the same right-click (see `ChatView::right_clicked_message`'s
    // doc), so a right-click here just records this message's id (not its formatted clipboard
    // text — see `ChatView::format_message_for_clipboard`'s doc for why that's built lazily, only for
    // whichever single message actually gets right-clicked) for the container's single menu to use.
    let bubble = div()
        // Explicit user decision, replacing the earlier fixed `px(560.0)`: the cap is relative to the
        // chat panel's own width (up to 50%, never a fixed pixel value) so it scales with the panel
        // instead of being tuned for one specific window size — `max_w_1_2()` is `gpui`'s generated
        // Tailwind-style helper for `max-width: 50%` (`relative(0.5)`).
        .max_w_1_2()
        .rounded_lg()
        .px_2()
        .py_1p5()
        .bg(bg)
        .text_color(fg)
        // Test-only (no-op in release builds, see `debug_selector`'s doc): lets a regression test read
        // this bubble's real rendered width via `cx.debug_bounds`, the same technique already used for
        // `chat-input` — needed because the wrap-vs-overflow-vs-collapse behavior this fixes can only be
        // told apart by an actual computed layout, not by reading source.
        .debug_selector(move || format!("chat-bubble-{id}"))
        .on_mouse_down(MouseButton::Right, cx.listener(move |view, _event, _window, _cx| view.record_right_clicked_message(id)))
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .id(("chat-header", id))
                        .debug_selector(move || format!("chat-header-{id}"))
                        .w_full()
                        .justify_between()
                        .gap_2()
                        // What a narrow bubble cuts off, and the day.
                        .tooltip(move |window, cx| Tooltip::new(whole_header.clone()).build(window, cx))
                        .child(h_flex().min_w_0().gap_1().items_center().child(sender_name_el).children(channel_badge))
                        .child(div().debug_selector(move || format!("chat-time-{id}")).flex_none().text_xs().text_color(look.muted_fg).child(format_timestamp(message.timestamp))),
                )
                .child(render_document(rows, &message.document, base_style, look)),
        );

    h_flex()
        .w_full()
        .when(message.own, |row| row.justify_end())
        .when(!message.own, |row| row.justify_start())
        .child(bubble)
        .into_any_element()
}

/// A notice (the client's own, or the server's welcome text), rendered as one subtle inline line — "HH:MM text" — instead of
/// a bubble (see `render_message`'s early-return doc for why). Muted color throughout (timestamp
/// and the message text itself — `base_style`'s color is overridden explicitly rather
/// than relying on the container's `.text_color()` to cascade into already-built `TextRun`s, which
/// carry their own baked-in color once constructed).
fn render_system_message(
    message: &ChatMessage,
    rows: &mut Rows,
    base_style: &TextStyle,
    look: MessageLook,
) -> AnyElement {
    let mut muted_style = base_style.clone();
    muted_style.color = look.muted_fg;

    h_flex()
        .w_full()
        .gap_1p5()
        .text_xs()
        .text_color(look.muted_fg)
        .child(format_timestamp(message.timestamp))
        // STEP 9.5 (review F13): no "Server:" label any more. Almost every notice is the client's own
        // (connection errors, voice/UDP state, permission denials, roster activity); the muted inline
        // style already sets the line apart from what people said.
        // `flex_1()` here (row context, unlike `render_message`'s column) so a long system message
        // shares the row with the timestamp instead of claiming it outright. `min_w_0()`
        // belongs on *this* element specifically (see `render_list`'s doc for why: only the element
        // that actually carries `flex_1()` needs it — putting it on an ancestor too, instead of just
        // here, is what caused a real live regression there).
        .child(div().flex_1().min_w_0().child(render_document(rows, &message.document, &muted_style, look)))
        .into_any_element()
}

/// What the rows of one message have in common while they are drawn.
struct Rows<'a> {
    message: u32,
    /// The number of the next row.
    next: u32,
    selection: &'a SelectionState,
    images: &'a mut DecodedImages,
}

impl<'a> Rows<'a> {
    fn new(message: u32, selection: &'a SelectionState, images: &'a mut DecodedImages) -> Self {
        Self { message, next: 0, selection, images }
    }

    /// The id of the next row, see [`row_id`].
    fn next_id(&mut self) -> u64 {
        let id = row_id(self.message, self.next);
        self.next += 1;
        id
    }
}

/// The rows of `document` that hold text, by their number, as [`render_document`] draws them.
fn selectable_rows(document: &Document) -> Vec<(u32, String)> {
    fn flow(inlines: &[Inline], next: &mut u32, rows: &mut Vec<(u32, String)>) {
        for row in flow_rows(inlines) {
            if let FlowRow::Text(inlines) = row {
                rows.push((*next, row_text(&inlines)));
            }
            *next += 1;
        }
    }
    fn list(items: &List, next: &mut u32, rows: &mut Vec<(u32, String)>) {
        for item in &items.items {
            flow(&item.inlines, next, rows);
            if let Some(sublist) = &item.sublist {
                list(sublist, next, rows);
            }
        }
    }

    let mut rows = Vec::new();
    let mut next = 0;
    for block in &document.0 {
        match block {
            Block::Paragraph(inlines) | Block::Header(_, inlines) | Block::Blockquote(inlines) => flow(inlines, &mut next, &mut rows),
            Block::CodeBlock(code) => {
                // The frame.
                next += 1;
                for line in code.split('\n') {
                    rows.push((next, line.to_string()));
                    next += 1;
                }
            }
            Block::List(items) => list(items, &mut next, &mut rows),
        }
    }
    rows
}

fn render_document(rows: &mut Rows, document: &Document, base_style: &TextStyle, look: MessageLook) -> AnyElement {
    v_flex()
        .gap_1()
        .children(document.0.iter().map(|block| render_block(rows, block, base_style, look)))
        .into_any_element()
}

fn render_block(rows: &mut Rows, block: &Block, base_style: &TextStyle, look: MessageLook) -> AnyElement {
    match block {
        Block::Paragraph(inlines) => {
            v_flex()
                .gap_0()
                .children(render_inline_flow(rows, inlines, base_style, look.into()))
                .into_any_element()
        }
        Block::Header(level, inlines) => {
            let sizes = [24.0, 22.0, 20.0, 18.0, 16.0, 14.0];
            let size = sizes[(*level as usize).saturating_sub(1).min(5)];
            let mut style = base_style.clone();
            style.font_weight = FontWeight::BOLD;
            style.font_size = gpui::AbsoluteLength::Pixels(px(size));
            v_flex().children(render_inline_flow(rows, inlines, &style, look.into())).into_any_element()
        }
        Block::Blockquote(inlines) => {
            let mut style = base_style.clone();
            style.font_style = FontStyle::Italic;
            div()
                .pl_2()
                .border_l_2()
                .border_color(look.border)
                .child(v_flex().children(render_inline_flow(rows, inlines, &style, look.into())))
                .into_any_element()
        }
        // Deliberately not wrapped like the other blocks: code is monospace and often meaningfully
        // indented, so hard-wrapping it mid-line would mangle it (same reasoning most chat/code UIs
        // use). Horizontal scroll keeps a too-wide line contained within the bubble instead — "never
        // overflow the visible bubble" without reformatting the code itself.
        Block::CodeBlock(code) => {
            let mut style = base_style.clone();
            style.font_family = "monospace".into();
            let container_id = rows.next_id();
            v_flex()
                // Scrolling needs an id.
                .id(("code-block", container_id))
                .max_w_full()
                .overflow_x_scroll()
                .bg(look.code_block_bg)
                .rounded_md()
                .p_1()
                .children(code.split('\n').map(|line| {
                    SelectableTextRow::new(rows.next_id(), line.to_string(), vec![style.to_run(line.len())], Vec::new(), Vec::new(), rows.selection.clone())
                }))
                .into_any_element()
        }
        Block::List(list) => render_list(rows, list, base_style, look).into_any_element(),
    }
}

/// Recursive: a list item's own `sublist` (real bug fix — a `<ul>` nested inside an `<li>`, the shape
/// Qt's rich-text serializer emits for a "category: sub-items" list, e.g. a channel followed by its
/// users) renders indented directly under that item, not flattened into it with no separator.
fn render_list(rows: &mut Rows, list: &List, base_style: &TextStyle, look: MessageLook) -> impl IntoElement + use<> {
    // `min_w_0()` on the `flex_1()` text column *only* — not on the marker+text `h_flex` row that owns
    // it, and not on the plain vertical-stacking `v_flex`s around that row. A *row* flex item with
    // `flex_1()` still defaults to `min-width: auto` (`gpui`/taffy's automatic minimum size for flex
    // items), which stops it from ever shrinking below its content's natural (unwrapped) width —
    // without `min_w_0()` here, a long list item renders past the bubble's visible edge instead of
    // wrapping. Mirrors `gpui-component`'s own `text/node.rs` list-item layout (bullet + wrapping text
    // column), which needs the exact same fix for the exact same row shape.
    //
    // Precision matters here, confirmed the hard way (live, then with an automated layout test): an
    // earlier version added `min_w_0()`/`w_full()` at *every* level in this function and in
    // `render_document`/`render_block`'s other variants, on the theory that the same floor applied
    // everywhere a flex item wraps text. It didn't — a plain vertical-stacking `v_flex` (no `flex_1()`,
    // no percentage width) already sizes correctly from an unstyled child stretching to the column's
    // resolved width (see this module's `v_flex`/`h_flex` conventions) and never needed `min_w_0()` at
    // all; adding it anyway, *and* adding it to the row as well as the column, made every bubble
    // collapse to the same near-minimum width regardless of content once nested under `ui/main_window.rs`'s real
    // `h_resizable` roster/chat split (never caught by `ui::chat`'s own tests, which exercise `ChatView`
    // in isolation — `ui/main_window.rs`'s `full_window_long_list_message_bubble_is_wider_than_a_short_message` is
    // what actually caught it). Bisected down to exactly this: `min_w_0()` belongs only on the single
    // element that carries `flex_1()`, nowhere else.
    v_flex()
        .gap_0()
        .children(list.items.iter().enumerate().map(|(index, item)| {
            let marker = list.marker(index, "•");
            v_flex()
                .child(
                    h_flex()
                        .gap_1()
                        .items_start()
                        .child(div().min_w(px(20.0)).text_color(look.muted_fg).child(marker))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0()
                                .children(render_inline_flow(rows, &item.inlines, base_style, look.into())),
                        ),
                )
                .when_some(item.sublist.as_deref(), |parent, sublist| {
                    parent.child(
                        div()
                            .pl_4()
                            .child(render_list(rows, sublist, base_style, look).into_any_element()),
                    )
                })
        }))
}

/// One row of a run of text and images.
enum FlowRow<'a> {
    /// Text and links that wrap together.
    Text(Vec<&'a Inline>),
    Image(&'a ChatImage),
}

/// Splits a block's inlines into rows: a run of `Text`/`Link` items flows into one combined row (so wrapping works across
/// adjacent runs), while [`Inline::Break`] ends the current row and [`Inline::Image`] gets a row of its own.
///
/// A blank line (two breaks in a row) is an empty row, but only between content: breaks at the start of a block, such as
/// the blank line after a header, add nothing to the gap [`render_document`] puts between blocks, and neither does the end.
fn flow_rows(inlines: &[Inline]) -> Vec<FlowRow<'_>> {
    let mut rows = Vec::new();
    let mut row: Vec<&Inline> = Vec::new();
    let mut has_content = false;
    let mut is_empty = true;
    for inline in inlines {
        match inline {
            Inline::Text(run) => {
                row.push(inline);
                is_empty &= run.text.is_empty();
                has_content = true;
            }
            Inline::Link { runs, .. } => {
                row.push(inline);
                let link_is_empty = runs.iter().all(|run| run.text.is_empty());
                is_empty &= link_is_empty;
                has_content |= !link_is_empty;
            }
            Inline::Break => {
                if has_content {
                    rows.push(FlowRow::Text(std::mem::take(&mut row)));
                    is_empty = true;
                }
            }
            Inline::Image(image) => {
                if !is_empty {
                    rows.push(FlowRow::Text(std::mem::take(&mut row)));
                    is_empty = true;
                }
                rows.push(FlowRow::Image(image));
                has_content = true;
            }
        }
    }
    if !is_empty {
        rows.push(FlowRow::Text(row));
    }
    rows
}

/// The text runs of a row, which hold all its text.
fn row_runs<'a, 'r>(row: &'r [&'a Inline]) -> impl Iterator<Item = &'a ChatTextRun> + use<'a, 'r> {
    row.iter().flat_map(|inline| match inline {
        Inline::Text(run) => std::slice::from_ref(run),
        Inline::Link { runs, .. } => runs,
        Inline::Image(_) | Inline::Break => &[],
    })
}

fn row_text(row: &[&Inline]) -> String {
    row_runs(row).map(|run| run.text.as_str()).collect()
}

/// Draws the rows of [`flow_rows`].
fn render_inline_flow(rows: &mut Rows, inlines: &[Inline], base_style: &TextStyle, flow: FlowLook) -> Vec<AnyElement> {
    let render = |row| match row {
        FlowRow::Text(inlines) => render_text_row(rows, &inlines, base_style, flow).into_any_element(),
        FlowRow::Image(image) => render_image(rows, image, flow),
    };
    flow_rows(inlines).into_iter().map(render).collect()
}

fn render_text_row(rows: &mut Rows, inlines: &[&Inline], base_style: &TextStyle, flow: FlowLook) -> SelectableTextRow {
    let mut runs: Vec<gpui::TextRun> = Vec::new();
    let mut click_ranges: Vec<Range<usize>> = Vec::new();
    let mut click_hrefs: Vec<String> = Vec::new();
    let mut length = 0;
    for inline in inlines {
        let start = length;
        for run in row_runs(&[inline]) {
            let mut text_run = text_run_for(base_style, run, flow.background);
            if matches!(inline, Inline::Link { .. }) {
                text_run.color = flow.link;
                text_run.underline = Some(gpui::UnderlineStyle { thickness: px(1.0), color: None, wavy: false });
            }
            runs.push(text_run);
            length += run.text.len();
        }
        if let Inline::Link { href, .. } = inline {
            if length > start {
                click_ranges.push(start..length);
                click_hrefs.push(href.clone());
            }
        }
    }
    SelectableTextRow::new(rows.next_id(), row_text(inlines), runs, click_ranges, click_hrefs, rows.selection.clone())
}

/// The text style of message content.
///
/// Bugfix (user-reported, confirmed live): bold/italic never visually differed from plain text
/// in chat messages. Root cause, isolated with the user's help testing a live build: the message views'
/// `base_style` (from `window.text_style()`) inherits gpui's `.SystemUIFont` sentinel on the
/// default theme, and `FontWeight::BOLD` doesn't produce a visually distinguishable glyph when
/// resolved through that sentinel for a multi-run `StyledText` (this view's `SelectableTextRow`
/// is the only place in `rumble` that builds one) — even though the exact same weight visibly
/// works for a single-style `div()` elsewhere (e.g. the bold sender-name header just below).
/// Forcing a concrete, real font family instead of the sentinel fixed it, confirmed live. Picks a
/// per-platform default only when the ambient family actually *is* the sentinel — a theme that
/// sets its own real `font_family` (STEP 9's theme picker) is left alone.
fn message_text_style(window: &Window) -> TextStyle {
    let mut base_style = window.text_style();
    if base_style.font_family.as_ref() == ".SystemUIFont" {
        base_style.font_family = default_chat_font_family().into();
    }
    base_style
}

/// A concrete, real font family (not gpui's `.SystemUIFont` sentinel) with an actual Bold face, for
/// chat message rendering only — see `ChatView::render`'s own doc for why the sentinel doesn't produce
/// a visually distinguishable bold weight through this view's multi-run `StyledText`. Mirrors the
/// per-platform fallback shape `gpui_component::Theme`'s own `mono_font_family` default already uses
/// (Menlo on macOS, Consolas on Windows, DejaVu on Linux/other Unix) — same idea, applied here to the
/// general (non-mono) family instead.
fn default_chat_font_family() -> &'static str {
    if cfg!(target_os = "macos") {
        "Helvetica"
    } else if cfg!(target_os = "windows") {
        "Segoe UI"
    } else {
        "DejaVu Sans"
    }
}

fn text_run_for(base_style: &TextStyle, run: &ChatTextRun, background: Hsla) -> gpui::TextRun {
    let mut style = base_style.clone();
    if run.bold {
        style.font_weight = FontWeight::BOLD;
    }
    if run.italic {
        style.font_style = FontStyle::Italic;
    }
    if run.underline {
        style.underline = Some(gpui::UnderlineStyle { thickness: px(1.0), color: None, wavy: false });
    }
    if run.strikethrough {
        style.strikethrough = Some(StrikethroughStyle { thickness: px(1.0), color: None });
    }
    if run.code {
        style.font_family = "monospace".into();
    }
    if let Some(color) = run.color {
        style.color = colors::chosen_text(color, background);
    }
    style.to_run(run.text.len())
}

/// Cap on an image's longer side in the log (never overflow) — see `render_image`'s doc.
const MAX_IMAGE_DISPLAY_SIZE: f32 = 480.0;

/// Images are capped at `max_size` ([`MAX_IMAGE_DISPLAY_SIZE`] in the log) on their longer side (never overflow) and open a
/// full-screen zoom/pan viewer on click (`ui::image_viewer`) — both deliberate fixes vs. the original,
/// which lets images overflow the log with the surrounding text reflowing around them. See PLAN.md's
/// STEP 5 "Immagini nel log" entry.
///
/// STEP 5.5: an image that was the sole content of an `<a href>` (`image.link`, see `chat::sanitize`'s
/// `<a>` handling) opens that link instead — through the same confirmation flow as a text link
/// (`handle_link_click`) — matching Qt's own behavior of treating a clickable image exactly like the
/// hyperlink it's wrapped in, rather than the zoom viewer a plain unlinked image gets.
///
/// An empty frame of the same size stands for an image that is no longer kept (see `ChatLog`), and for one there is no
/// memory to draw beside the others in view (see [`DecodedImages`]), which the viewer still shows.
fn render_image(rows: &mut Rows, image: &ChatImage, flow: FlowLook) -> AnyElement {
    let id = rows.next_id();
    let max_size = flow.max_image_size;
    let image_for_click = image.clone();
    let image_for_menu = image.clone();
    let link = image.link.clone();
    let native_width = image.width.max(1) as f32;
    let native_height = image.height.max(1) as f32;
    // Real bug: `.w_full()` on both the container and the `img` element always stretched the image to
    // fill the available bubble width, regardless of its actual size — a tiny thumbnail rendered as
    // large (and blurry) as a full-size photo. Only *downscale* past the cap, on whichever side is
    // longer; a smaller image renders at its own native size instead of being stretched up to fill it.
    let scale = (max_size / native_width.max(native_height)).min(1.0);
    let rendered_width = native_width * scale;
    let rendered_height = native_height * scale;
    tracing::debug!(
        row_id = id,
        mime = ?image.mime,
        bytes = image.bytes().len(),
        width = image.width,
        height = image.height,
        rendered_width,
        rendered_height,
        has_link = link.is_some(),
        "rendering chat image"
    );

    let missing = if image.is_forgotten() {
        Some("Image no longer kept")
    } else if !rows.images.draw(image) {
        Some("Too large to show here")
    } else {
        None
    };
    let picture = match missing {
        None => img(image.source.clone()).w(px(rendered_width)).max_w_full().aspect_ratio(rendered_width / rendered_height).into_any_element(),
        Some(text) => div()
            .w(px(rendered_width))
            .max_w_full()
            .aspect_ratio(rendered_width / rendered_height)
            .overflow_hidden()
            .border_1()
            .border_color(flow.border)
            .text_xs()
            .child(text)
            .into_any_element(),
    };
    let is_forgotten = image.is_forgotten();

    div()
        .id(("chat-image", id))
        .when(!is_forgotten || link.is_some(), |el| el.cursor_pointer())
        .debug_selector(move || format!("chat-image-{id}"))
        // Narrower when the bubble is, and then lower as well.
        .max_w_full()
        .child(picture)
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            // STEP 5.5: without this, the container's own `on_mouse_down` (which starts a text
            // selection drag, see `ChatView::render`) would also see this same press.
            cx.stop_propagation();
            match &link {
                Some(href) => handle_link_click(href, window, cx),
                None if is_forgotten => {}
                None => image_viewer::open(&image_for_click, window, cx),
            }
        })
        // STEP 5.8: right-click to save/copy, same menu as the fullscreen viewer (`ui::image_actions`).
        .map(|el| match is_forgotten {
            true => el.into_any_element(),
            false => el
                .context_menu(move |menu, window, _cx| image_actions::context_menu_items(menu, &image_for_menu, window.window_handle()))
                .into_any_element(),
        })
}

/// A formatted text outside the chat log (a comment, a channel description), with a text selection of its own.
pub(crate) struct DocumentView {
    document: Document,
    /// Its text. GPUI does not expose the text rows to screen readers, so it is the name of the whole.
    text: SharedString,
    max_image_size: f32,
    images: DecodedImages,
    selection: SelectionState,
    focus_handle: FocusHandle,
}

impl DocumentView {
    /// Reads untrusted `html` as a chat message is read: nothing is loaded from the network.
    pub(crate) fn new(html: &str, max_image_size: f32, cx: &mut Context<Self>) -> Self {
        cx.on_release(|view, cx| view.images.clear(cx)).detach();
        let document = sanitize(html);
        let text = document.to_plain_text().into();
        let images = DecodedImages::default();
        Self { document, text, max_image_size, images, selection: SelectionState::default(), focus_handle: cx.focus_handle() }
    }

    #[cfg(test)]
    pub(crate) fn plain_text(&self) -> String {
        self.document.to_plain_text()
    }

    fn on_copy_selection(&mut self, _action: &CopySelection, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selection.selected_text(0, &self.document) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
}

impl Render for DocumentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = MessageLook::new(cx.theme(), self.max_image_size);
        self.selection.start_frame();
        self.images.start_frame();
        let mut rows = Rows::new(0, &self.selection, &mut self.images);
        let content = render_document(&mut rows, &self.document, &message_text_style(window), look);
        self.images.end_frame(cx);
        div()
            .id("document")
            .key_context(CHAT_LOG_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_copy_selection))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.focus_handle.focus(window, cx);
                    view.selection.start(event.position, event.click_count);
                    cx.notify();
                }),
            )
            .role(gpui::Role::Document)
            .aria_label(self.text.clone())
            .w_full()
            .child(content)
            .child(follow_drag(self.selection.clone(), |_| {}))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;
    use std::time::SystemTime;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;
    use gpui::Focusable;
    use crate::chat::markdown_to_html;
    use crate::state::ServerLimits;
    use crate::net::VoiceOptions;

    /// Bugfix regression: whatever this platform's concrete fallback is, it must never be gpui's own
    /// `.SystemUIFont` sentinel — that's exactly the value this function exists to replace.
    #[test]
    fn default_chat_font_family_is_never_the_system_ui_sentinel() {
        assert_ne!(default_chat_font_family(), ".SystemUIFont");
        assert!(!default_chat_font_family().is_empty());
    }

    fn test_message(
        scope: MessageScope,
        own: bool,
        sender_name: Option<&str>,
        sender_session: Option<u32>,
        target_session: Option<u32>,
        channel_id: Option<u32>,
    ) -> ChatMessage {
        ChatMessage {
            scope,
            is_system: false,
            sender_name: sender_name.map(str::to_string),
            sender_session,
            channel_id,
            target_session,
            document: Document::default(),
            timestamp: SystemTime::UNIX_EPOCH,
            own,
        }
    }

    /// Exercises `ChatView`'s send path through real `gpui` input dispatch
    /// (`TestAppContext::simulate_input`/`simulate_keystrokes`), not by calling the handler directly —
    /// added while diagnosing a reported "messages received but not sent" bug, whose actual cause turned
    /// out to be `PermissionDenied` sends never surfacing anywhere (see `state::chat::
    /// push_system_message`'s doc), not this dispatch path. Kept as a permanent regression test for the
    /// dispatch path itself, which had no coverage before.
    #[gpui::test]
    async fn pressing_enter_sends_the_composed_message(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);

        let holder: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    view.roster_mut().apply_user_state(&UserState {
                        session: Some(1),
                        name: Some("me".into()),
                        channel_id: Some(0),
                        ..Default::default()
                    });
                });
                let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster));
                chat.read(cx).message_box.focus_handle(cx).focus(window, cx);
                *holder.borrow_mut() = Some(chat.clone());
                Root::new(chat, window, cx)
            })
        };

        let chat = holder.borrow_mut().take().unwrap();

        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.log.messages.len(), 1, "expected the outgoing message to be recorded in the log");
        });
    }

    /// Regression test for a real bug caught live (see `render_list`'s doc for the full story of how the
    /// fix was actually found): a long unbroken line (e.g. a list item) used to render past the bubble's
    /// visible edge instead of wrapping. Only a real computed layout (not source reading) tells
    /// "overflows", "wraps correctly", and "collapsed to minimum regardless of content" apart, so this
    /// reads actual pixel bounds via `cx.debug_bounds` (same technique as `chat-input` above) instead of
    /// asserting on the `Document`/`Block` tree. Three messages of increasing content length must produce
    /// strictly increasing bubble widths (rules out "collapsed to minimum"), and the longest — long
    /// enough that its natural unwrapped width exceeds the cap — must land at (not past) `max_w_1_2()`
    /// (50% of the chat panel, rules out "overflows the bubble" and "no cap at all"). This exercises
    /// `ChatView` in isolation (no `h_resizable` split) — see `ui/main_window.rs`'s
    /// `full_window_long_list_message_bubble_is_wider_than_a_short_message` for the faithful
    /// full-window version, which is what actually caught the collapse-to-minimum regression this test
    /// alone missed.
    #[gpui::test]
    async fn bubble_width_grows_with_content_up_to_the_max_width_cap(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);

        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let holder: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));

        let short = "hi";
        let medium = "hi there friend, how are you doing today";
        // Individually-short words (so they *can* wrap) repeated enough times that the unwrapped line is
        // far wider than the 560px cap — the exact shape of the bug report (a long list item).
        let long = "register: Register the current user to the platform and log ".repeat(6);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            let long = long.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster));
                chat.update(cx, |chat, _cx| {
                    for text in [short, medium, long.as_str()] {
                        let html = markdown_to_html(text);
                        chat.log_outgoing(MessageScope::Channel, "me".into(), Some(1), Some(0), None, &html);
                    }
                });
                *holder.borrow_mut() = Some(chat.clone());
                Root::new(chat, window, cx)
            })
        };
        let chat = holder.borrow_mut().take().unwrap();

        // `debug_bounds` needs a `&'static str` selector, so these can't be built from a loop variable —
        // three explicit literals instead (matching `render_message`'s `"chat-bubble-{index}"` format).
        let w_short = cx.debug_bounds("chat-bubble-0").expect("chat-bubble-0 should have rendered bounds").size.width;
        let w_medium = cx.debug_bounds("chat-bubble-1").expect("chat-bubble-1 should have rendered bounds").size.width;
        let w_long = cx.debug_bounds("chat-bubble-2").expect("chat-bubble-2 should have rendered bounds").size.width;
        let w_panel = cx.debug_bounds("chat-log").expect("chat-log should have rendered bounds").size.width;

        assert!(w_short < w_medium, "short bubble ({w_short:?}) should be narrower than medium ({w_medium:?}) — got collapsed-to-minimum instead of shrink-to-fit");
        assert!(w_medium < w_long, "medium bubble ({w_medium:?}) should be narrower than the wrapping long one ({w_long:?})");
        // Cap is `max_w_1_2()` — 50% of the chat panel, not a fixed pixel value (explicit user decision).
        assert!(w_long <= w_panel / 2. + px(1.), "long bubble ({w_long:?}) should be capped at 50% of the panel ({w_panel:?}), not overflow it");
        assert!(w_long >= w_panel / 2. - px(60.), "long bubble ({w_long:?}) should expand up to the cap to wrap, not stay narrow");

        // The other layout takes effect on the messages that are there.
        cx.update(|_, cx| {
            let mut store = SettingsStore::at(std::env::temp_dir().join(format!("rumble-chat-layout-test-{}/settings.toml", std::process::id())));
            store.set_chat_layout(ChatLayout::Text);
            cx.set_global(store);
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("chat-bubble-0").is_none());
        let line = |cx: &mut gpui::VisualTestContext, selector| cx.debug_bounds(selector).expect("the message is a line of text");
        let (first, second, third) = (line(cx, "chat-text-0"), line(cx, "chat-text-1"), line(cx, "chat-text-2"));
        assert!(first.size.width == third.size.width && first.size.width > w_panel * 0.9);
        assert_eq!(first.size.height, second.size.height, "one line each");
        assert!(third.size.height > first.size.height * 1.9, "the long one wraps");
        let (body, long_body) = (line(cx, "chat-text-body-0"), line(cx, "chat-text-body-2"));
        assert!(body.left() == long_body.left() && body.left() > first.left() + px(40.), "the time and the name have a place of their own");
        assert!(long_body.right() <= third.right());

        // They are a group. Another one begins at some distance, and changes nothing above it.
        assert_eq!((first.bottom(), second.bottom()), (second.top(), third.top()));
        chat.update(cx, |chat, cx| {
            chat.log_outgoing(MessageScope::Private, "me".into(), Some(1), None, Some(2), "psst");
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(line(cx, "chat-text-2").size, third.size);
        assert_eq!(line(cx, "chat-text-3").top(), line(cx, "chat-text-2").bottom() + px(4.));
    }

    /// Regression test for STEP 5.3: Shift+Enter must insert a line into the compose box instead of
    /// sending — dispatched through real key simulation (`init` registers the `"shift-enter"` binding
    /// this depends on), not by calling `on_insert_newline` directly.
    #[gpui::test]
    async fn shift_enter_inserts_a_line_instead_of_sending(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);

        let holder: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().my_session = Some(1);
                    view.roster_mut().apply_user_state(&UserState {
                        session: Some(1),
                        name: Some("me".into()),
                        channel_id: Some(0),
                        ..Default::default()
                    });
                });
                let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster));
                chat.read(cx).message_box.focus_handle(cx).focus(window, cx);
                *holder.borrow_mut() = Some(chat.clone());
                Root::new(chat, window, cx)
            })
        };

        let chat = holder.borrow_mut().take().unwrap();

        cx.simulate_input("first");
        cx.simulate_keystrokes("shift-enter");

        chat.update(cx, |chat, cx| {
            assert_eq!(chat.log.messages.len(), 0, "shift-enter must not send yet");
            assert_eq!(chat.message_box.read(cx).text(cx), "first\n", "shift-enter should have inserted a line");
        });

        cx.simulate_input("second");
        cx.simulate_keystrokes("enter");

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.log.messages.len(), 1, "plain enter should send the composed (two-line) message");
            let Document(blocks) = &chat.log.messages[0].document;
            let Block::Paragraph(inlines) = &blocks[0] else { panic!("expected a paragraph") };
            assert!(
                inlines.iter().any(|inline| matches!(inline, Inline::Break)),
                "the shift-enter-inserted newline should have round-tripped through markdown_to_html as a line break, got {inlines:?}"
            );
        });
    }

    /// UX-01 (review F01) regression test: pressing Enter while not connected used to clear the compose box
    /// without sending anything. The text must stay, nothing is logged, and the "not sent" notice appears.
    #[gpui::test]
    async fn enter_while_not_connected_keeps_the_text_and_explains_why(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);

        let holder: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::new(RefCell::new(None));
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (_root_view, cx) = {
            let holder = holder.clone();
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                // No `my_session`: the state right after startup, before any connection.
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster));
                chat.read(cx).message_box.focus_handle(cx).focus(window, cx);
                *holder.borrow_mut() = Some(chat.clone());
                Root::new(chat, window, cx)
            })
        };
        let chat = holder.borrow_mut().take().unwrap();

        cx.simulate_input("hello");
        cx.simulate_keystrokes("enter");

        chat.update(cx, |chat, cx| {
            assert_eq!(chat.log.messages.len(), 0, "nothing can be sent while not connected");
            assert_eq!(chat.message_box.read(cx).text(cx), "hello", "the typed text must be kept, without a stray newline");
            assert_eq!(chat.not_sent, Some(NotSent::NotConnected));
        });
        assert!(cx.debug_bounds("chat-send-blocked").is_some(), "the reason must be visible above the compose box");
    }

    /// A chat in the channel "Lobby" of a server with `limits`, with the cursor in the message box.
    fn connected_chat(cx: &mut gpui::TestAppContext, limits: ServerLimits) -> (Entity<ChatView>, &mut gpui::VisualTestContext) {
        cx.update(gpui_component::init);
        cx.update(crate::ui::init);
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let holder: Rc<RefCell<Option<Entity<ChatView>>>> = Rc::default();
        let (_root, cx) = {
            let holder = holder.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    let roster = view.roster_mut();
                    roster.limits = limits;
                    roster.my_session = Some(1);
                    roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
                });
                let chat = cx.new(|cx| ChatView::new(window, cx, net_bridge.clone(), roster));
                chat.read(cx).message_box.focus_handle(cx).focus(window, cx);
                *holder.borrow_mut() = Some(chat.clone());
                Root::new(chat, window, cx)
            })
        };
        let chat = holder.borrow_mut().take().expect("the window was opened");
        (chat, cx)
    }

    fn text(chat: &Entity<ChatView>, cx: &mut gpui::VisualTestContext) -> String {
        chat.read_with(cx, |chat, cx| chat.message_box.read(cx).text(cx))
    }

    #[gpui::test]
    async fn a_message_that_is_too_long_stays_in_the_box(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits { text: Some(5), ..Default::default() });
        cx.simulate_input("123456");
        cx.simulate_keystrokes("enter");
        assert_eq!(text(&chat, cx), "123456");
        chat.read_with(cx, |chat, _| {
            assert_eq!(chat.log.messages.len(), 0);
            assert_eq!(chat.not_sent, Some(NotSent::TooLong(TooLong::Text { length: 6, limit: 5 })));
        });
        cx.simulate_keystrokes("backspace");
        chat.read_with(cx, |chat, _| assert_eq!(chat.not_sent, None));
        cx.simulate_keystrokes("enter");
        assert_eq!(text(&chat, cx), "");
        chat.read_with(cx, |chat, _| assert_eq!(chat.log.messages.len(), 1));
    }

    #[gpui::test]
    async fn formatting_earlier_messages_and_undo_go_through_the_field(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        cx.simulate_keystrokes("ctrl-b");
        cx.simulate_input("bold");
        cx.simulate_keystrokes("ctrl-b");
        cx.simulate_input(" plain");
        assert_eq!(text(&chat, cx), "**bold** plain");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("draft");
        cx.simulate_keystrokes("ctrl-up");
        assert_eq!(text(&chat, cx), "**bold** plain");
        cx.simulate_keystrokes("ctrl-down");
        assert_eq!(text(&chat, cx), "draft");
        cx.simulate_keystrokes("ctrl-a ctrl-i");
        assert_eq!(text(&chat, cx), "*draft*");
        cx.simulate_keystrokes("ctrl-z");
        assert_eq!(text(&chat, cx), "draft");
    }

    #[gpui::test]
    async fn a_suggestion_is_inserted_by_enter_and_the_next_enter_sends(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        let list_is_open = |cx: &mut gpui::VisualTestContext| {
            cx.run_until_parked();
            cx.debug_bounds("suggestion-0").is_some()
        };
        cx.simulate_input("go :rocke");
        assert!(list_is_open(cx));
        cx.simulate_keystrokes("enter");
        assert_eq!(text(&chat, cx), "go 🚀");
        assert!(!list_is_open(cx));
        cx.simulate_input(" at 10:30");
        assert!(!list_is_open(cx));
        cx.simulate_keystrokes("enter");
        assert_eq!(text(&chat, cx), "");
        chat.read_with(cx, |chat, _| assert_eq!(chat.log.messages.len(), 1));

        // Escape closes the list until another name begins; the text stays, and Enter sends it.
        cx.simulate_input(":hea");
        cx.simulate_keystrokes("escape r");
        assert!(!list_is_open(cx));
        assert_eq!(text(&chat, cx), ":hear");
        cx.simulate_input(" :hea");
        assert!(list_is_open(cx));
        cx.simulate_keystrokes("escape enter");
        chat.read_with(cx, |chat, _| assert_eq!(chat.log.messages.len(), 2));

        // Down and Up go round; Tab inserts as well.
        cx.simulate_input(":heart");
        cx.simulate_keystrokes("down up up down tab");
        assert_eq!(text(&chat, cx), "❤\u{fe0f}");
    }

    #[gpui::test]
    async fn a_complete_emoji_name_is_replaced_and_ctrl_z_gives_it_back(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        cx.simulate_input("go :rocket:");
        cx.run_until_parked();
        assert_eq!(text(&chat, cx), "go 🚀");
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        assert_eq!(text(&chat, cx), "go :rocket:");
    }

    #[gpui::test]
    async fn a_user_is_suggested_by_name_and_inserted_by_a_click(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        chat.update(cx, |chat, cx| {
            chat.roster.update(cx, |view, _| {
                for (session, name) in [(2, "Anna Maria"), (3, "bob")] {
                    view.roster_mut().apply_user_state(&UserState { session: Some(session), name: Some(name.into()), ..Default::default() });
                }
            });
        });
        cx.simulate_input("@me");
        cx.run_until_parked();
        assert!(cx.debug_bounds("suggestion-0").is_none(), "not oneself");
        cx.simulate_keystrokes("ctrl-a backspace");
        cx.simulate_input("ask @anna m");
        cx.run_until_parked();
        let row = cx.debug_bounds("suggestion-0").expect("Anna Maria is offered");
        cx.simulate_click(row.center(), gpui::Modifiers::default());
        assert_eq!(text(&chat, cx), "ask Anna Maria");
        cx.simulate_input("!");
        assert_eq!(text(&chat, cx), "ask Anna Maria!", "the field still has the keyboard");
    }

    #[gpui::test]
    async fn an_image_waits_and_leaves_with_the_text(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        let png = crate::state::avatar_test_support::png(4, 4);
        cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, png)));
        cx.simulate_keystrokes("ctrl-v");
        cx.run_until_parked();
        assert!(cx.debug_bounds("message-image-0").is_some());
        chat.read_with(cx, |chat, _| assert_eq!(chat.log.messages.len(), 0, "nothing is sent by pasting"));
        cx.simulate_input("look");
        cx.simulate_keystrokes("enter");
        chat.read_with(cx, |chat, cx| {
            let Document(blocks) = &chat.log.messages[0].document;
            let Block::Paragraph(inlines) = &blocks[0] else { panic!("expected a paragraph") };
            assert!(matches!(&inlines[..], [Inline::Text(_), Inline::Break, Inline::Image(_)]), "{inlines:?}");
            assert!(!chat.message_box.read(cx).has_images());
        });
    }

    #[gpui::test]
    async fn dropped_files_are_added_and_a_wide_image_stays_in_its_bubble(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        cx.simulate_resize(gpui::size(px(500.), px(600.)));
        let file = std::env::temp_dir().join(format!("rumble-drop-{}.png", std::process::id()));
        std::fs::write(&file, crate::state::avatar_test_support::png(900, 600)).unwrap();
        let position = cx.debug_bounds("chat-input").expect("the box is drawn").center();
        cx.simulate_event(gpui::FileDropEvent::Entered { position, paths: gpui::ExternalPaths(vec![file.clone()].into()) });
        cx.simulate_event(gpui::FileDropEvent::Submit { position });
        cx.run_until_parked();
        std::fs::remove_file(&file).unwrap();
        assert!(cx.debug_bounds("message-image-0").is_some());
        chat.update_in(cx, |chat, window, cx| chat.message_box.focus_handle(cx).focus(window, cx));
        cx.simulate_keystrokes("enter");
        cx.run_until_parked();
        let bubble = cx.debug_bounds("chat-bubble-0").expect("the message is drawn");
        let image = cx.debug_bounds("chat-image-0").expect("the image is drawn");
        assert!(image.right() <= bubble.right() && image.size.width > px(100.), "{image:?} in {bubble:?}");
        assert!((image.size.width / image.size.height - 1.5).abs() < 0.05, "{image:?}");
    }

    #[gpui::test]
    async fn a_server_without_formatting_gets_no_images_and_no_bar(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits { html: false, ..Default::default() });
        let png = crate::state::avatar_test_support::png(4, 4);
        cx.write_to_clipboard(ClipboardItem::new_image(&gpui::Image::from_bytes(gpui::ImageFormat::Png, png)));
        cx.simulate_keystrokes("ctrl-v ctrl-b");
        cx.run_until_parked();
        assert_eq!(text(&chat, cx), "");
        chat.read_with(cx, |chat, cx| {
            assert_eq!(chat.not_sent, Some(NotSent::ImagesNotAllowed));
            assert!(!chat.message_box.read(cx).has_images());
        });
    }

    #[test]
    fn compose_target_distinguishes_not_connected_joining_and_a_channel() {
        let mut roster = crate::state::Roster::default();
        assert_eq!(compose_target(&roster), ComposeTarget::NotConnected);
        roster.my_session = Some(1);
        assert_eq!(compose_target(&roster), ComposeTarget::Joining);
        roster.apply_channel_state(&ChannelState {
            channel_id: Some(0),
            name: Some("Lobby".into()),
            ..Default::default()
        });
        roster.apply_user_state(&UserState { session: Some(1), name: Some("me".into()), channel_id: Some(0), ..Default::default() });
        assert_eq!(compose_target(&roster), ComposeTarget::Channel { id: 0, name: "Lobby".into() });
    }

    #[test]
    fn the_placeholder_names_the_target_and_only_a_channel_can_be_sent_to() {
        assert_eq!(compose_placeholder(ComposeTarget::Channel { id: 3, name: "Lobby".into() }), "Message Lobby");
        assert_eq!(compose_placeholder(ComposeTarget::NotConnected), "Not connected");
        assert!(NotSent::because_of(&ComposeTarget::NotConnected).is_some());
        assert!(NotSent::because_of(&ComposeTarget::Joining).is_some());
        assert!(NotSent::because_of(&ComposeTarget::Channel { id: 3, name: "Lobby".into() }).is_none());
    }

    /// Bugfix regression test: a message bubble used to have its own `.context_menu(...)` nested
    /// inside the log container's — both fired on the very same right-click (`gpui-component`'s
    /// `ContextMenu` element never calls `stop_propagation`), showing two overlapping popups where
    /// the bottom one ("Copy message") was unreachable. `record_right_clicked_message`/
    /// `take_right_clicked_message` are the fix's two halves — verifies `take` both surfaces the
    /// recorded message exactly once and clears it, so a later right-click elsewhere in the log can't
    /// still show a stale "Copy message" for a previously clicked bubble.
    #[gpui::test]
    async fn right_clicked_message_is_taken_exactly_once(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (chat, cx) = {
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                ChatView::new(window, cx, net_bridge.clone(), roster)
            })
        };

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.take_right_clicked_message(), None, "nothing was right-clicked yet");
            chat.record_right_clicked_message(3);
        });

        chat.update(cx, |chat, _cx| {
            assert_eq!(chat.take_right_clicked_message(), Some(3), "the recorded index should surface exactly once");
            assert_eq!(chat.take_right_clicked_message(), None, "a second take without an intervening right-click must not resurface it");
        });
    }

    /// Bugfix regression test: `format_message_for_clipboard` (the per-message "Copy message" item's
    /// text, built lazily at menu-open time from just the recorded index — see
    /// `right_clicked_message`'s doc for why it's an index and not pre-formatted text) resolves to the
    /// message without its header, and `None`s out gracefully for a stale id
    /// (e.g. the log was cleared between the right-click and the menu actually opening) instead of
    /// panicking.
    #[gpui::test]
    async fn format_message_for_clipboard_resolves_the_recorded_id_lazily(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (chat, cx) = {
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                ChatView::new(window, cx, net_bridge.clone(), roster)
            })
        };

        chat.update(cx, |chat, _| {
            let mut message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
            message.document = sanitize("hello");
            chat.log.push(message);

            assert_eq!(chat.format_message_for_clipboard(0).as_deref(), Some("hello"));
            assert_eq!(chat.format_message_for_clipboard(1), None, "id 1 names no message — must not panic");
        });
    }

    /// A roster with one user and one channel, by id and name.
    fn known(user: Option<(u32, &str)>, channel: Option<(u32, &str)>) -> Roster {
        let mut roster = Roster::default();
        if let Some((id, name)) = channel {
            roster.apply_channel_state(&ChannelState { channel_id: Some(id), name: Some(name.into()), ..Default::default() });
        }
        if let Some((session, name)) = user {
            roster.apply_user_state(&UserState { session: Some(session), name: Some(name.into()), ..Default::default() });
        }
        roster
    }

    #[test]
    fn the_transcript_has_the_date_and_the_notices() {
        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let time = format_date_and_time(instant);
        let mut message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(3));
        message.timestamp = instant;
        message.document = sanitize("hello<br>you");
        assert_eq!(transcript_line(&message, &known(None, Some((3, "Lobby")))), format!("[{time}] Alice (to #Lobby): hello\nyou"));
        message.is_system = true;
        assert_eq!(transcript_line(&message, &Roster::default()), format!("[{time}] hello\nyou"));
    }

    /// The header used to go past the edge of the bubble.
    #[gpui::test]
    async fn the_header_stays_in_a_narrow_bubble(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let net = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);
        let (_, cx) = cx.add_window_view(move |window, cx| {
            let roster = cx.new(|cx| {
                let mut view = RosterView::new(net.clone(), Rc::new(None), false, false, cx);
                *view.roster_mut() = known(None, Some((3, "A channel with a long name")));
                view
            });
            let chat = cx.new(|cx| {
                let mut chat = ChatView::new(window, cx, net.clone(), roster);
                chat.log.push(test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(3)));
                chat
            });
            Root::new(chat, window, cx)
        });
        for width in [1200., 400., 240.] {
            cx.simulate_resize(gpui::size(px(width), px(400.)));
            cx.run_until_parked();
            let bubble = cx.debug_bounds("chat-bubble-0").expect("the message is shown");
            let time = cx.debug_bounds("chat-time-0").expect("its time is shown");
            assert!(time.right() <= bubble.right() && time.left() > bubble.left(), "{time:?} in {bubble:?} at {width}");
        }
    }

    // -- message_accessible_name (F07, STEP 9.8) ---------------------------------------------------------

    #[test]
    fn a_message_is_named_by_sender_time_and_text() {
        let time = format_timestamp(SystemTime::UNIX_EPOCH);
        let roster = known(Some((2, "Bob")), Some((7, "Lobby")));

        let mut message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
        message.document = crate::chat::sanitize::sanitize("hello <b>there</b>");
        assert_eq!(message_accessible_name(&message, &roster), format!("Alice, {time}: hello there"));

        message.channel_id = Some(7);
        assert_eq!(message_accessible_name(&message, &roster), format!("Alice (to #Lobby), {time}: hello there"));

        let mut private = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(2), None);
        private.document = crate::chat::sanitize::sanitize("hi");
        assert_eq!(message_accessible_name(&private, &roster), format!("To Bob, {time}: hi"));

        // A notice has no sender on screen (F13), so none is spoken either.
        let mut notice = test_message(MessageScope::Unscoped, false, None, None, None, None);
        notice.is_system = true;
        notice.document = crate::chat::sanitize::sanitize("Connected.");
        assert_eq!(message_accessible_name(&notice, &roster), format!("{time}: Connected."));
    }

    // -- message_sender_header / message_channel_suffix (bugfix: sender/recipient missing from copy) --

    #[test]
    fn a_channel_message_headers_with_just_the_sender_name() {
        let roster = Roster::default();
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_sender_header(&message, &roster), "Alice");
    }

    #[test]
    fn an_own_private_message_headers_as_to_the_recipient() {
        let roster = known(Some((42, "Bob")), None);
        let message = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(42), None);
        assert_eq!(message_sender_header(&message, &roster), "To Bob");
    }

    #[test]
    fn an_own_private_message_to_an_unknown_session_falls_back_to_someone() {
        let roster = Roster::default();
        let message = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(42), None);
        assert_eq!(message_sender_header(&message, &roster), "To someone");
    }

    #[test]
    fn an_incoming_private_message_headers_as_from_the_sender() {
        let roster = Roster::default();
        let message = test_message(MessageScope::Private, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_sender_header(&message, &roster), "From Alice");
    }

    #[test]
    fn a_channel_scoped_message_has_a_to_channel_suffix() {
        let roster = known(None, Some((7, "general")));
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &roster), Some(" (to #general)".to_string()));
    }

    #[test]
    fn a_tree_scoped_message_notes_the_tree_send_in_its_suffix() {
        let roster = known(None, Some((7, "general")));
        let message = test_message(MessageScope::Tree, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &roster), Some(" (to #general, tree)".to_string()));
    }

    #[test]
    fn a_private_message_has_no_channel_suffix() {
        let roster = Roster::default();
        let message = test_message(MessageScope::Private, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_channel_suffix(&message, &roster), None);
    }

    #[test]
    fn a_channel_no_longer_known_locally_has_no_suffix_rather_than_a_stale_name() {
        let roster = Roster::default();
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &roster), None);
    }

    // -- flow_rows (bugfix: a blank line between paragraphs used to vanish) --

    /// Regression test for the reported bug: a blank line between two paragraphs (two consecutive
    /// `Inline::Break`s with no text between them — see `markdown_to_html`'s "every `\n` becomes a
    /// `<br/>`" doc) used to be silently dropped, collapsing every paragraph together with no visible
    /// gap.
    #[test]
    fn a_blank_line_between_paragraphs_produces_a_row_not_a_dropped_one() {
        let inlines = vec![
            Inline::Text(ChatTextRun::plain("para one")),
            Inline::Break,
            Inline::Break,
            Inline::Text(ChatTextRun::plain("para two")),
        ];

        let rows = flow_rows(&inlines);

        assert_eq!(rows.len(), 3, "expected a row each for \"para one\", the blank line, and \"para two\"");
    }

    /// A single break (not two consecutive ones) must still behave exactly as before — only an empty
    /// row *between* two breaks is new behavior, a lone break with real text on both sides was already
    /// correct.
    #[test]
    fn a_single_break_between_two_lines_still_produces_exactly_two_rows() {
        let inlines = vec![Inline::Text(ChatTextRun::plain("line one")), Inline::Break, Inline::Text(ChatTextRun::plain("line two"))];

        let rows = flow_rows(&inlines);

        assert_eq!(rows.len(), 2);
    }

    /// Second regression test, for the over-correction found live right after the first fix: a block
    /// whose inline flow *starts* with one or more breaks (e.g. the paragraph following a header, once
    /// the blank line between them ends up as leading breaks in *this* block's own inlines — see
    /// `render_document`'s `gap_1()` between blocks) must not gain leading empty rows on top of that
    /// already-existing inter-block gap — only a break genuinely *between* two pieces of content in the
    /// same flow should force a row.
    #[test]
    fn leading_breaks_before_any_content_produce_no_empty_rows() {
        let inlines = vec![Inline::Break, Inline::Break, Inline::Text(ChatTextRun::plain("Bold"))];

        let rows = flow_rows(&inlines);

        assert_eq!(rows.len(), 1, "leading breaks before any content must not produce empty rows");
    }

    /// A message that doesn't end in a break must not gain a bogus trailing empty row — the *final*
    /// flush after the loop stays guarded (only the explicit `Inline::Break` case was changed to force
    /// the row through even when empty).
    #[test]
    fn a_message_not_ending_in_a_break_has_no_trailing_empty_row() {
        let inlines = vec![Inline::Text(ChatTextRun::plain("just one line"))];

        let rows = flow_rows(&inlines);

        assert_eq!(rows.len(), 1);
    }

    // -- ChatView::format_selected_text (bugfix, end to end) --

    /// Regression test for the reported bug: selecting text across a channel message and a private
    /// message used to copy as a bare, undifferentiated wall of text — no way to tell who said what
    /// or who a private message was to. Selects everything without the mouse, to isolate the actual
    /// text-formatting logic under test.
    #[gpui::test]
    async fn format_selected_text_prefixes_each_message_with_its_sender_and_recipient(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (chat, cx) = {
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                roster.update(cx, |view, _cx| {
                    view.roster_mut().apply_channel_state(&ChannelState { channel_id: Some(7), name: Some("general".into()), ..Default::default() });
                    view.roster_mut().apply_user_state(&UserState { session: Some(42), name: Some("Bob".into()), ..Default::default() });
                });
                ChatView::new(window, cx, net_bridge.clone(), roster)
            })
        };

        // A fixed instant, not `SystemTime::now()`, so the expected string below doesn't depend on the
        // local timezone of whatever machine/CI runs this test — same rationale as `state::chat`'s own
        // `format_timestamp_renders_local_hour_and_minute` test.
        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let time = format_timestamp(instant);

        chat.update(cx, |chat, cx| {
            let mut channel_message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(7));
            channel_message.timestamp = instant;
            let mut private_message = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(42), None);
            private_message.timestamp = instant;
            channel_message.document = sanitize("hello everyone");
            chat.log.push(channel_message);
            private_message.document = sanitize("hey Bob");
            chat.log.push(private_message);
            chat.selection.select_all();

            let text = chat.format_selected_text(cx);
            assert_eq!(text, format!("[{time}] Alice (to #general): hello everyone\n\n[{time}] To Bob: hey Bob"));
        });
    }

    struct EmptyView;
    impl Render for EmptyView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    /// Regression test for STEP 5.2: clicking an acted-on link must show a confirmation dialog instead of
    /// opening the URL immediately (verified via `WindowExt::has_active_dialog`, not by observing
    /// `cx.open_url` — `TestAppContext` has no real OS to open a URL in anyway).
    #[gpui::test]
    async fn clicking_a_link_opens_a_confirmation_dialog(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        cx.update(|cx| cx.set_global(crate::state::LinkWarningPreference::default()));

        let (_root_view, cx) = cx.add_window_view(|window, cx| {
            let view = cx.new(|_| EmptyView);
            Root::new(view, window, cx)
        });

        cx.update(|window, cx| {
            assert!(!window.has_active_dialog(cx), "no dialog should be open yet");
            handle_link_click("https://example.com", window, cx);
            assert!(window.has_active_dialog(cx), "clicking an acted-on link should open the confirmation dialog");
        });
    }

    #[test]
    fn link_warning_preference_defaults_to_warning_and_can_be_turned_off() {
        let mut pref = LinkWarningPreference::default();
        assert!(pref.warn_on_external_link);
        pref.warn_on_external_link = false;
        assert!(!pref.warn_on_external_link);
    }

    // -- SelectionState click-vs-drag threshold --------------------------------------------------------

    #[test]
    fn a_plain_click_with_no_movement_is_a_click_not_a_drag() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)), 1);
        assert!(selection.is_click(point(px(10.), px(10.))));
    }

    #[test]
    fn a_small_jitter_below_the_tolerance_is_still_a_click() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)), 1);
        assert!(selection.is_click(point(px(11.), px(10.))));
    }

    #[test]
    fn moving_past_the_tolerance_is_a_drag_not_a_click() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)), 1);
        assert!(!selection.is_click(point(px(20.), px(10.))));
    }

    #[test]
    fn with_no_drag_started_at_all_a_mouse_up_is_a_click() {
        let selection = SelectionState::default();
        assert!(selection.is_click(point(px(10.), px(10.))));
    }

    // -- SelectionState places -------------------------------------------------------------------------

    fn place(message: u32, row: u32, offset: usize) -> TextPosition {
        TextPosition { row: row_id(message, row), offset }
    }

    fn selected(anchor: TextPosition, head: TextPosition) -> SelectionState {
        let selection = SelectionState::default();
        *selection.0.borrow_mut() = SelectionInner { anchor: Some(anchor), head: Some(head), ..Default::default() };
        selection
    }

    /// Every kind of block, with images between the rows of text.
    fn mixed_document() -> Document {
        let image = crate::chat::rich_text::image_html(&crate::chat::model::test_support::image(8, 8));
        sanitize(&format!(
            "<h2>title</h2><p>before{image}after<br/><br/>last</p><pre>code 1\n\ncode 3</pre>\
             <ul><li>one{image}</li><li>two<ul><li>two <b>a</b></li><li>{image}</li></ul></li><li>three</li></ul>\
             <blockquote>quote <a href=\"https://example.com\">link</a></blockquote><p>end</p>"
        ))
    }

    #[test]
    fn a_selection_is_the_same_text_in_both_directions() {
        let document = sanitize("first row<br/>second row<br/>third row");
        for (anchor, head) in [(place(3, 0, 6), place(3, 2, 5)), (place(3, 2, 5), place(3, 0, 6))] {
            let selection = selected(anchor, head);
            assert_eq!(selection.selected_text(3, &document).as_deref(), Some("row\nsecond row\nthird"));
            assert_eq!(selection.selected_text(2, &document), None);
            assert_eq!(selection.selected_text(4, &document), None);
            assert_eq!(selection.messages(0..10), 3..4);
        }
    }

    #[test]
    fn a_word_is_a_whole_name_without_the_punctuation_around_it() {
        let word = |text: &'static str, at: &str| &text[word_around(text, text.find(at).unwrap())];
        assert_eq!(word("use claude-opus-5.6, please", "opus"), "claude-opus-5.6");
        assert_eq!(word("(vendor/model:latest).", "model"), "vendor/model:latest");
        assert_eq!(word("Perch\u{e9}? Cos\u{ec}.", "erch"), "Perch\u{e9}");
        assert_eq!(word("l'ora - poi", "ora"), "ora");
        assert_eq!(word("one two", " "), "one", "right behind a word is that word");
        assert_eq!(word("a (b)", "("), "(");
        assert_eq!(word("a - b", "- "), "-");
        assert_eq!((word_around("", 0), word_around("a ", 2), word_around("wait...", 7)), (0..0, 1..2, 6..7));
    }

    #[test]
    fn a_selection_across_messages_takes_the_ones_between_whole() {
        let document = sanitize("some text");
        let selection = selected(place(1, 0, 5), place(3, 0, 4));
        let texts: Vec<_> = (0..5).map(|message| selection.selected_text(message, &document)).collect();
        assert_eq!(texts.iter().map(Option::as_deref).collect::<Vec<_>>(), [None, Some("text"), Some("some text"), Some("some"), None]);
        assert_eq!(selection.messages(0..10), 1..4);
        assert_eq!(selection.messages(2..10), 2..4, "the first message was dropped");
        assert_eq!(selection.messages(5..10).count(), 0, "all of them were dropped");
    }

    #[test]
    fn select_all_covers_every_message_until_a_new_drag_begins() {
        let document = sanitize("text");
        let selection = SelectionState::default();
        assert_eq!(selection.selected_text(0, &document), None);
        assert_eq!(selection.messages(2..10).count(), 0);
        selection.select_all();
        assert_eq!(selection.selected_text(7, &document).as_deref(), Some("text"));
        assert_eq!(selection.messages(2..10), 2..10);

        selection.start(point(px(10.), px(10.)), 1);
        assert_eq!(selection.selected_text(7, &document), None);

        selection.select_all();
        selection.clear();
        assert_eq!(selection.selected_text(7, &document), None);
    }

    // -- the log on screen -------------------------------------------------------------------------------

    /// A chat in a window of 800 by 600 pixels.
    fn chat_window(cx: &mut gpui::TestAppContext) -> (Entity<ChatView>, &mut gpui::VisualTestContext) {
        let (chat, cx) = connected_chat(cx, ServerLimits::default());
        cx.simulate_resize(gpui::size(px(800.), px(600.)));
        cx.run_until_parked();
        (chat, cx)
    }

    fn receive(chat: &Entity<ChatView>, html: impl Into<String>, cx: &mut gpui::VisualTestContext) {
        let message = TextMessage { actor: Some(2), channel_id: vec![0], message: html.into(), ..Default::default() };
        chat.update(cx, |chat, cx| {
            chat.push_incoming(&message, Some("alice".into()));
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// `count` messages "message 0", "message 1"…, drawn together.
    fn receive_many(chat: &Entity<ChatView>, count: u32, cx: &mut gpui::VisualTestContext) {
        chat.update(cx, |chat, cx| {
            for n in 0..count {
                let message = TextMessage { actor: Some(2), channel_id: vec![0], message: format!("message {n}"), ..Default::default() };
                chat.push_incoming(&message, Some("alice".into()));
            }
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// The rows of text on screen.
    fn drawn_rows(chat: &Entity<ChatView>, cx: &mut gpui::VisualTestContext) -> Vec<(u64, String)> {
        chat.read_with(cx, |chat, _| chat.selection.0.borrow().drawn.iter().map(|row| (row.row, row.text.to_string())).collect())
    }

    fn row_bounds(chat: &Entity<ChatView>, text: &str, cx: &mut gpui::VisualTestContext) -> Option<Bounds<Pixels>> {
        chat.read_with(cx, |chat, _| chat.selection.0.borrow().drawn.iter().find(|row| row.text == text).map(|row| row.bounds))
    }

    /// Where the middle of `text` is on screen, vertically, and its left end.
    fn start_of(chat: &Entity<ChatView>, text: &str, cx: &mut gpui::VisualTestContext) -> Point<Pixels> {
        let bounds = row_bounds(chat, text, cx).unwrap_or_else(|| panic!("{text} is not drawn"));
        point(bounds.left(), bounds.center().y)
    }

    fn log_bounds(cx: &mut gpui::VisualTestContext) -> Bounds<Pixels> {
        cx.debug_bounds("chat-log").expect("the log is drawn")
    }

    fn wheel(lines: Pixels, cx: &mut gpui::VisualTestContext) {
        let position = log_bounds(cx).center();
        cx.simulate_event(gpui::ScrollEvent { position, delta: gpui::ScrollDelta::Pixels(point(px(0.), lines)), ..Default::default() });
    }

    fn drag(from: Point<Pixels>, to: Point<Pixels>, cx: &mut gpui::VisualTestContext) {
        cx.simulate_mouse_down(from, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(to, MouseButton::Left, Default::default());
        cx.simulate_mouse_up(to, MouseButton::Left, Default::default());
    }

    /// The copied text without the "[12:03] alice (to #…): " that each message has if there are several.
    fn copied_texts(chat: &Entity<ChatView>, cx: &mut gpui::VisualTestContext) -> Vec<String> {
        chat.read_with(cx, |chat, cx| {
            let text = chat.format_selected_text(cx);
            text.split("\n\n").filter(|text| !text.is_empty()).map(|text| text.split_once(": ").map_or(text, |(_, text)| text).to_string()).collect()
        })
    }

    fn scrolled_up(chat: &Entity<ChatView>, cx: &mut gpui::VisualTestContext) -> bool {
        chat.read_with(cx, |chat, _| chat.scrolled_up)
    }

    #[gpui::test]
    async fn only_the_messages_in_view_are_drawn(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 500, cx);
        let rows = drawn_rows(&chat, cx);
        assert!((5..50).contains(&rows.len()), "{} rows", rows.len());
        assert_eq!(rows.last().map(|(_, text)| text.as_str()), Some("message 499"));
        assert!(cx.debug_bounds("chat-bubble-499").is_some());
        assert!(cx.debug_bounds("chat-bubble-0").is_none());
    }

    /// The selected text comes from [`selectable_rows`], what is highlighted from the rows drawn: both must number alike.
    #[gpui::test]
    async fn the_rows_drawn_are_the_rows_that_can_be_copied(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        chat.update(cx, |chat, _| {
            let message = test_message(MessageScope::Channel, false, Some("alice"), None, None, None);
            chat.log.push(ChatMessage { document: mixed_document(), ..message });
        });
        cx.simulate_resize(gpui::size(px(800.), px(2000.)));
        cx.run_until_parked();
        let expected: Vec<_> = selectable_rows(&mixed_document()).into_iter().map(|(row, text)| (row_id(0, row), text)).collect();
        assert_eq!(expected.len(), 14, "{expected:?}");
        assert_eq!(drawn_rows(&chat, cx), expected);
    }

    #[gpui::test]
    async fn the_log_follows_its_end_unless_scrolled_up(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 100, cx);
        assert!(row_bounds(&chat, "message 99", cx).is_some());
        assert!(!scrolled_up(&chat, cx));

        wheel(px(500.), cx);
        assert!(scrolled_up(&chat, cx));
        let before = drawn_rows(&chat, cx);
        let place = row_bounds(&chat, &before[3].1, cx);
        receive(&chat, "new", cx);
        assert_eq!(drawn_rows(&chat, cx), before, "nothing moves for somebody who reads");
        assert_eq!(row_bounds(&chat, &before[3].1, cx), place);

        wheel(px(-5000.), cx);
        assert!(!scrolled_up(&chat, cx));
        receive(&chat, "newer", cx);
        assert!(row_bounds(&chat, "newer", cx).is_some(), "back at the end, the log follows again");
    }

    #[gpui::test]
    async fn one_click_on_the_button_goes_to_the_end(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 100, cx);
        assert!(cx.debug_bounds("chat-scroll-to-bottom").is_none());
        wheel(px(2000.), cx);
        let button = cx.debug_bounds("chat-scroll-to-bottom").expect("shown when scrolled up");
        cx.simulate_click(button.center(), Default::default());
        assert!(row_bounds(&chat, "message 99", cx).is_some());
        assert!(cx.debug_bounds("chat-scroll-to-bottom").is_none());
        receive(&chat, "new", cx);
        assert!(row_bounds(&chat, "new", cx).is_some());
    }

    #[gpui::test]
    async fn an_own_message_goes_to_the_end_also_when_scrolled_up(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 100, cx);
        wheel(px(2000.), cx);
        chat.update(cx, |chat, cx| {
            chat.log_outgoing(MessageScope::Channel, "me".into(), Some(1), Some(0), None, "mine");
            cx.notify();
        });
        cx.run_until_parked();
        assert!(row_bounds(&chat, "mine", cx).is_some());
    }

    #[gpui::test]
    async fn dropping_old_messages_moves_nothing_in_view(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        let max = crate::state::MAX_MESSAGES as u32;
        receive_many(&chat, max, cx);
        wheel(px(1000.), cx);
        let before = drawn_rows(&chat, cx);
        let place = row_bounds(&chat, &before[3].1, cx);
        for _ in 0..3 {
            receive(&chat, "new", cx);
        }
        assert_eq!(chat.read_with(cx, |chat, _| chat.log.ids()), 3..max + 3);
        assert_eq!(drawn_rows(&chat, cx), before);
        assert_eq!(row_bounds(&chat, &before[3].1, cx), place);
        assert!(scrolled_up(&chat, cx));
    }

    #[gpui::test]
    async fn more_messages_than_are_kept_can_come_between_two_frames(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 10, cx);
        let max = crate::state::MAX_MESSAGES as u32;
        receive_many(&chat, 2 * max + 5, cx);
        assert_eq!(drawn_rows(&chat, cx).last().map(|(_, text)| text.clone()), Some(format!("message {}", 2 * max + 4)));
        assert_eq!(chat.read_with(cx, |chat, _| chat.list.item_count()), max as usize);
    }

    #[gpui::test]
    async fn dragging_selects_across_messages_in_either_direction(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        for text in ["first message", "second message", "third message"] {
            receive(&chat, text, cx);
        }
        let (first, third) = (start_of(&chat, "first message", cx), start_of(&chat, "third message", cx));
        let end = row_bounds(&chat, "third message", cx).unwrap().right() + px(50.);
        drag(first, point(end, third.y), cx);
        assert_eq!(copied_texts(&chat, cx), ["first message", "second message", "third message"]);
        drag(third, first, cx);
        assert_eq!(copied_texts(&chat, cx), ["first message", "second message"]);
        // Within one message.
        drag(point(end, third.y), third, cx);
        assert_eq!(copied_texts(&chat, cx), ["third message"]);
        // A click selects nothing.
        cx.simulate_click(first, Default::default());
        assert_eq!(copied_texts(&chat, cx), [""; 0]);
    }

    #[gpui::test]
    async fn a_selection_stays_on_its_text_while_the_log_moves_and_drops_messages(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        for text in ["first message", "second message", "third message"] {
            receive(&chat, text, cx);
        }
        let end = row_bounds(&chat, "third message", cx).unwrap().bottom_right();
        drag(start_of(&chat, "first message", cx), end, cx);
        receive_many(&chat, 100, cx);
        assert!(row_bounds(&chat, "third message", cx).is_none(), "out of view");
        assert_eq!(copied_texts(&chat, cx), ["first message", "second message", "third message"]);
        receive_many(&chat, crate::state::MAX_MESSAGES as u32 - 102, cx);
        assert_eq!(copied_texts(&chat, cx), ["second message", "third message"]);
        receive_many(&chat, 2, cx);
        assert_eq!(copied_texts(&chat, cx), [""; 0]);
    }

    #[gpui::test]
    async fn dragging_beyond_the_edge_scrolls_and_selects_on(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 200, cx);
        let log = log_bounds(cx);
        let last = row_bounds(&chat, "message 199", cx).unwrap();
        let in_view = drawn_rows(&chat, cx).len();
        cx.simulate_mouse_down(last.bottom_right(), MouseButton::Left, Default::default());
        cx.simulate_mouse_move(point(last.left(), log.top() - px(40.)), MouseButton::Left, Default::default());
        // The pointer stays where it is, and the log goes on scrolling below it.
        for _ in 0..60 {
            cx.executor().advance_clock(AUTO_SCROLL_INTERVAL);
            cx.run_until_parked();
        }
        assert!(row_bounds(&chat, "message 199", cx).is_none());
        cx.simulate_mouse_up(point(last.left(), log.top() - px(40.)), MouseButton::Left, Default::default());
        let copied = copied_texts(&chat, cx);
        assert!(copied.len() > in_view + 5, "{} messages", copied.len());
        let expected: Vec<_> = (200 - copied.len()..200).map(|n| format!("message {n}")).collect();
        assert_eq!(copied, expected);

        let before = drawn_rows(&chat, cx);
        cx.executor().advance_clock(AUTO_SCROLL_INTERVAL * 20);
        cx.run_until_parked();
        assert_eq!(drawn_rows(&chat, cx), before, "it stops with the drag");
        assert!(chat.read_with(cx, |chat, _| chat.auto_scroll.is_none()));
    }

    #[gpui::test]
    async fn clicks_select_a_word_or_a_row_and_a_part_is_copied_alone(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive(&chat, "vendor/one-1.5, vendor/two-2.5<br/>another row", cx);
        receive(&chat, "the next message", cx);
        let start = start_of(&chat, "vendor/one-1.5, vendor/two-2.5", cx) + point(px(12.), px(0.));
        let press = |position, click_count, cx: &mut gpui::VisualTestContext| {
            let button = MouseButton::Left;
            cx.simulate_event(MouseDownEvent { button, position, click_count, modifiers: Default::default(), first_mouse: false });
        };
        let release = |position, click_count, cx: &mut gpui::VisualTestContext| {
            cx.simulate_event(MouseUpEvent { button: MouseButton::Left, position, click_count, modifiers: Default::default() });
        };
        let copied = |cx: &mut gpui::VisualTestContext| chat.read_with(cx, |chat, cx| chat.format_selected_text(cx));
        for (clicks, expected) in [(1, ""), (2, "vendor/one-1.5"), (3, "vendor/one-1.5, vendor/two-2.5"), (1, "")] {
            press(start, clicks, cx);
            release(start, clicks, cx);
            assert_eq!(copied(cx), expected, "{clicks} clicks");
        }

        // The words go with the pointer, and the first one stays.
        press(start, 2, cx);
        let next = start_of(&chat, "another row", cx) + point(px(8.), px(0.));
        cx.simulate_mouse_move(next, MouseButton::Left, Default::default());
        assert_eq!(copied(cx), "vendor/one-1.5, vendor/two-2.5\nanother");
        cx.simulate_mouse_move(start, MouseButton::Left, Default::default());
        release(start, 2, cx);
        assert_eq!(copied(cx), "vendor/one-1.5");
        press(next, 2, cx);
        cx.simulate_mouse_move(start, MouseButton::Left, Default::default());
        release(start, 2, cx);
        assert_eq!(copied(cx), "vendor/one-1.5, vendor/two-2.5\nanother");
    }

    #[gpui::test]
    async fn a_drag_ends_when_the_button_was_released_elsewhere(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        for text in ["first message", "second message", "third message"] {
            receive(&chat, text, cx);
        }
        let [first, second, third] = ["first message", "second message", "third message"].map(|text| start_of(&chat, text, cx));
        cx.simulate_mouse_down(first, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(second, MouseButton::Left, Default::default());
        cx.simulate_mouse_move(third, None, Default::default());
        assert_eq!(copied_texts(&chat, cx), ["first message"]);
    }

    #[gpui::test]
    async fn a_link_in_the_log_opens_by_a_click_but_not_by_a_drag(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        cx.update(|_, cx| cx.set_global(LinkWarningPreference::default()));
        receive_many(&chat, 100, cx);
        receive(&chat, "<a href=\"https://example.com\">a link to click</a>", cx);
        let link = start_of(&chat, "a link to click", cx) + point(px(5.), px(0.));
        drag(link, link + point(px(30.), px(0.)), cx);
        assert!(!cx.update(|window, cx| window.has_active_dialog(cx)));
        cx.simulate_click(link, Default::default());
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
    }

    #[gpui::test]
    async fn clear_empties_the_log_and_it_follows_again(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive_many(&chat, 100, cx);
        wheel(px(1000.), cx);
        chat.update(cx, |chat, cx| {
            chat.record_right_clicked_message(50);
            chat.selection.select_all();
            chat.clear_log(cx);
        });
        cx.run_until_parked();
        assert_eq!(drawn_rows(&chat, cx), []);
        assert!(!scrolled_up(&chat, cx));
        receive_many(&chat, 100, cx);
        assert!(row_bounds(&chat, "message 99", cx).is_some());
        chat.read_with(cx, |chat, cx| {
            assert_eq!(chat.format_selected_text(cx), "", "nothing is selected any more");
            assert_eq!(chat.format_message_for_clipboard(50), None, "a new message does not take the place of the clicked one");
        });
    }

    #[gpui::test]
    async fn the_end_stays_in_view_when_the_window_changes_size(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        chat.update(cx, |chat, _| {
            for n in 0..60 {
                chat.push_system_message(format!("{n} {}", "a long line that wraps ".repeat(12)));
            }
            chat.push_system_message("the end");
        });
        for (width, height) in [(500., 600.), (500., 300.), (1200., 700.)] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.run_until_parked();
            let (end, log) = (row_bounds(&chat, "the end", cx).expect("drawn"), log_bounds(cx));
            assert!(end.bottom() <= log.bottom() && end.bottom() > log.bottom() - px(40.), "{width} by {height}: {end:?} in {log:?}");
            assert!(!scrolled_up(&chat, cx));
        }
    }

    #[gpui::test]
    async fn screen_readers_get_all_messages_in_order(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        cx.simulate_accessibility_activation();
        receive_many(&chat, 100, cx);
        chat.update(cx, |chat, cx| {
            chat.log_outgoing(MessageScope::Channel, "me".into(), Some(1), Some(0), None, "mine");
            cx.notify();
        });
        cx.run_until_parked();
        let tree = cx.update(|window, _| window.debug_a11y_tree_json()).expect("the tree is built");
        let places: Vec<_> = (0..100).map(|n| tree.find(&format!(": message {n}\"")).unwrap_or_else(|| panic!("message {n}: {tree}"))).collect();
        assert!(places.is_sorted());
        assert!(tree.contains("me, ") && tree.contains(": mine\""));
        assert_eq!(tree.matches(": message 99\"").count(), 1, "a drawn message has no second node");
    }

    // -- images ------------------------------------------------------------------------------------------

    fn image_message(width: u32, height: u32) -> String {
        crate::chat::rich_text::image_html(&crate::chat::model::test_support::image(width, height))
    }

    /// The images of the log.
    fn images(chat: &Entity<ChatView>, cx: &mut gpui::VisualTestContext) -> Vec<Arc<gpui::Image>> {
        chat.read_with(cx, |chat, _| {
            chat.log.messages.iter().flat_map(|message| message.document.images()).map(|image| image.source.clone()).collect()
        })
    }

    #[gpui::test]
    async fn a_decoded_image_is_freed_with_its_message(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive(&chat, image_message(30, 20), cx);
        let image = images(&chat, cx).remove(0);
        assert!(cx.update(|_, cx| image.is_asset_cached(cx)));
        receive_many(&chat, crate::state::MAX_MESSAGES as u32 - 1, cx);
        assert!(cx.update(|_, cx| image.is_asset_cached(cx)), "it may be scrolled back to");
        receive(&chat, "one more", cx);
        assert!(!cx.update(|_, cx| image.is_asset_cached(cx)));

        receive(&chat, image_message(30, 20), cx);
        assert!(cx.update(|_, cx| image.is_asset_cached(cx)));
        chat.update(cx, |chat, cx| chat.clear_log(cx));
        cx.run_until_parked();
        assert!(!cx.update(|_, cx| image.is_asset_cached(cx)));
    }

    #[gpui::test]
    async fn decoded_images_out_of_view_are_freed_beyond_the_limit_and_come_back(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        // Room for two of the three.
        chat.update(cx, |chat, _| chat.images = DecodedImages::within(2 * 300 * 200 * 4 + 1000));
        for shorter in 0..3 {
            receive(&chat, image_message(300, 200 - shorter), cx);
            receive_many(&chat, 60, cx);
        }
        let images = images(&chat, cx);
        let cached = |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| images.iter().map(|image| image.is_asset_cached(cx)).collect::<Vec<_>>());
        assert_eq!(cached(cx), [false, true, true]);
        wheel(px(100_000.), cx);
        assert_eq!(cached(cx), [true, false, true]);
    }

    #[gpui::test]
    async fn an_image_no_longer_kept_leaves_a_frame_of_its_size(cx: &mut gpui::TestAppContext) {
        let (chat, cx) = chat_window(cx);
        receive(&chat, image_message(120, 80), cx);
        let before = cx.debug_bounds("chat-image-0").expect("drawn");
        chat.update(cx, |chat, cx| {
            chat.log.messages[0].document.forget_images();
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(cx.debug_bounds("chat-image-0"), Some(before));
        cx.simulate_click(before.center(), Default::default());
        assert_eq!(cx.windows().len(), 1, "there is nothing to view");
    }
}
