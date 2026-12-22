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
//! Chat scrollback is a plain scrollable `v_flex`, not `gpui::uniform_list`/`gpui-component`'s virtualized
//! list — those assume uniform or externally-measured row heights, and a chat message's height varies
//! wildly (a one-line reply vs. a pasted image). Fine for a live session's scrollback; revisit if a
//! STEP ever needs to load/display very long history.

use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    actions, div, img, point, prelude::*, px, quad, App, AnyElement, Bounds, ClipboardItem, Context, CursorStyle, Edges, Element,
    Entity, FocusHandle, Focusable, FontStyle, FontWeight, GlobalElementId, Half, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    IntoElement, KeyBinding, LayoutId, MouseButton, MouseDownEvent, MouseUpEvent, ParentElement, Pixels, Point, Render, ScrollHandle, Styled,
    SharedString, StrikethroughStyle, StyledText, Subscription, TextLayout, TextStyle, Window,
};
use gpui_component::button::Button;
use gpui_component::checkbox::Checkbox;
use gpui_component::dialog::DialogButtonProps;
use gpui_component::menu::{ContextMenuExt, PopupMenuItem};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, WindowExt};

use mumble_client::mumble_proto::tcp::TextMessage;

use crate::chat::rich_text::HtmlLength;
use crate::chat::{sanitize, Block, Document, Image as ChatImage, Inline, List, TextRun as ChatTextRun};
use crate::net::NetworkBridge;
use crate::sound::SoundEvent;
use crate::state::{format_timestamp, ChatLog, ChatMessage, LinkWarningPreference, MessageScope, RowKind, TooLong};
use crate::ui::colors;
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
}

/// The part of a [`MessageLook`] that a run of text and images needs.
#[derive(Clone, Copy, Default)]
struct FlowLook {
    link: Hsla,
    /// What the text stands on. The colours a sender chose are made readable against it.
    background: Hsla,
    max_image_size: f32,
}

impl From<MessageLook> for FlowLook {
    fn from(look: MessageLook) -> Self {
        Self { link: look.link, background: look.background, max_image_size: look.max_image_size }
    }
}

/// Shared drag-to-select state for the chat log (STEP 5.5 — real feature request: message text wasn't
/// selectable/copyable at all). Cloned (cheaply, `Rc`-backed) into every [`SelectableTextRow`] on a
/// render pass so each row can independently work out which of its own characters fall inside the
/// current selection rectangle, paint the matching highlight, and contribute its selected substring to
/// the log's overall selection — and so [`ChatView`]'s copy action can read that combined text back out.
///
/// Modeled on `gpui-component`'s own `TextViewState`/`Inline` selection machinery
/// (`gpui-component-0.5.1/src/text/{text_view,inline}.rs`, read directly from the vendored dependency
/// source — not assumed) — investigated first as something to reuse directly, but its selection state
/// and geometry helpers are `pub(crate)`/`pub(super)`-scoped to that crate and driven by its own AST
/// (`Node`/`Inline`), which also can't render `<span style="color">` (used by real incoming messages,
/// see `chat::sanitize`'s doc) — adopting `TextView` wholesale would be a rendering regression. This is
/// a from-scratch reimplementation of the same geometry algorithm (`point_in_text_selection`'s doc has
/// the attribution) over `rumble`'s own `StyledText`-based row rendering instead.
#[derive(Clone, Default)]
struct SelectionState(Rc<RefCell<SelectionInner>>);

#[derive(Default)]
struct SelectionInner {
    dragging: bool,
    anchor: Option<Point<Pixels>>,
    current: Option<Point<Pixels>>,
    /// STEP 8.1: set by the log context menu's "Select All" — while `true`, [`SelectionState::range_in`]
    /// reports every row's full text as selected regardless of `anchor`/`current`, independent of any
    /// actual drag. Cleared by [`SelectionState::start`], so beginning a fresh drag exits select-all mode.
    select_all: bool,
    /// Every currently-selected row's substring, keyed by the same row id `ui::chat` already uses
    /// elsewhere (`next_row_id`: `(message_index << 32) | row_counter`) — a `BTreeMap`'s key order
    /// visits rows in document order for free, which is exactly what reconstructing the copied text
    /// needs, without this module tracking document order a second time itself.
    selected_text: BTreeMap<u64, String>,
}

/// Below this many pixels of movement, a mouse-down/mouse-up pair is treated as a plain click (open a
/// link, if any) rather than the start/end of a selection drag — otherwise every ordinary click would
/// register as a (zero-width, invisible, but still clipboard-worthy) selection.
const SELECTION_DRAG_TOLERANCE: Pixels = px(3.0);

impl SelectionState {
    fn start(&self, position: Point<Pixels>) {
        let mut inner = self.0.borrow_mut();
        inner.dragging = true;
        inner.select_all = false;
        inner.anchor = Some(position);
        inner.current = Some(position);
        inner.selected_text.clear();
    }

    /// STEP 8.1: the log context menu's "Select All" — see [`SelectionInner::select_all`]'s doc.
    /// `selected_text` isn't refilled here directly: the next paint pass calls `range_in`/
    /// `set_row_selection` for every row exactly as an ordinary drag would, so this only needs to flip
    /// the flag and let that machinery run (the caller still needs its own `cx.notify()` to trigger it).
    fn select_all(&self) {
        let mut inner = self.0.borrow_mut();
        inner.select_all = true;
        inner.dragging = false;
    }

    /// STEP 8.1: resets all selection state — called when the log itself is cleared, so a stale
    /// selection referencing now-deleted rows can't be "copied" after the fact.
    fn clear(&self) {
        let mut inner = self.0.borrow_mut();
        inner.dragging = false;
        inner.select_all = false;
        inner.anchor = None;
        inner.current = None;
        inner.selected_text.clear();
    }

    fn update(&self, position: Point<Pixels>) {
        let mut inner = self.0.borrow_mut();
        if inner.dragging {
            inner.current = Some(position);
        }
    }

    fn end(&self) {
        self.0.borrow_mut().dragging = false;
    }

    fn is_dragging(&self) -> bool {
        self.0.borrow().dragging
    }

    fn is_meaningful_drag(anchor: Point<Pixels>, current: Point<Pixels>) -> bool {
        let dx = if anchor.x > current.x { anchor.x - current.x } else { current.x - anchor.x };
        let dy = if anchor.y > current.y { anchor.y - current.y } else { current.y - anchor.y };
        dx > SELECTION_DRAG_TOLERANCE || dy > SELECTION_DRAG_TOLERANCE
    }

    /// `true` if a mouse-up at `position` should be treated as a plain click (e.g. open a link) rather
    /// than the end of a selection drag.
    fn is_click(&self, position: Point<Pixels>) -> bool {
        match self.0.borrow().anchor {
            Some(anchor) => !Self::is_meaningful_drag(anchor, position),
            None => true,
        }
    }

    /// Computes the selected character range within one row's own text, given that row's layout —
    /// ported from `gpui-component`'s `Inline::layout_selections` (`text/inline.rs`), minus the parts
    /// tied to its own `GlobalState`/multi-node document (this only ever needs one row's plain text).
    /// `None` when nothing in this row is selected, including "no drag in progress at all".
    fn range_in(&self, text: &str, text_layout: &TextLayout, window: &Window) -> Option<Range<usize>> {
        let inner = self.0.borrow();
        if inner.select_all {
            return if text.is_empty() { None } else { Some(0..text.len()) };
        }
        let (anchor, current) = (inner.anchor?, inner.current?);
        if !Self::is_meaningful_drag(anchor, current) {
            return None;
        }
        let selection_bounds = Bounds::from_corners(
            point(anchor.x.min(current.x), anchor.y.min(current.y)),
            point(anchor.x.max(current.x), anchor.y.max(current.y)),
        );
        let line_height = window.line_height();

        let mut range: Option<Range<usize>> = None;
        let mut offset = 0usize;
        for c in text.chars() {
            let Some(pos) = text_layout.position_for_index(offset) else {
                offset += c.len_utf8();
                continue;
            };
            let mut char_width = line_height.half();
            if let Some(next_pos) = text_layout.position_for_index(offset + c.len_utf8()) {
                if next_pos.y == pos.y {
                    char_width = next_pos.x - pos.x;
                }
            }
            if point_in_text_selection(pos, char_width, &selection_bounds, line_height) {
                let r = range.get_or_insert(offset..offset);
                r.end = offset + c.len_utf8();
            }
            offset += c.len_utf8();
        }
        range
    }

    /// Called from a row's `paint` with whatever it just computed for itself — `None` clears a row that
    /// was selected on a previous frame but no longer is (the drag shrank, or was cleared/restarted).
    fn set_row_selection(&self, row_id: u64, text: &str, range: &Option<Range<usize>>) {
        let mut inner = self.0.borrow_mut();
        match range {
            Some(r) => {
                inner.selected_text.insert(row_id, text[r.clone()].to_string());
            }
            None => {
                inner.selected_text.remove(&row_id);
            }
        }
    }

    /// The full current selection as plain text, rows joined by newlines in document order, with none of
    /// [`ChatView::format_selected_text`]'s per-message header formatting.
    fn selected_text(&self) -> String {
        self.0.borrow().selected_text.values().cloned().collect::<Vec<_>>().join("\n")
    }

    /// Bugfix: the selection, grouped by which message each row belongs to (decoded from the row
    /// id's upper 32 bits — see [`next_row_id`]'s doc), same-message rows still newline-joined same
    /// as [`Self::selected_text`] — used by [`ChatView::format_selected_text`] to prefix each
    /// message's own selected text with a sender/recipient header, so a selection spanning multiple
    /// messages reads like a transcript instead of an undifferentiated wall of text with no way to
    /// tell who said what.
    fn selected_text_by_message(&self) -> Vec<(usize, String)> {
        let inner = self.0.borrow();
        let mut groups: Vec<(usize, String)> = Vec::new();
        for (&row_id, text) in inner.selected_text.iter() {
            let message_index = (row_id >> 32) as usize;
            match groups.last_mut() {
                Some((last_index, buffer)) if *last_index == message_index => {
                    buffer.push('\n');
                    buffer.push_str(text);
                }
                _ => groups.push((message_index, text.clone())),
            }
        }
        groups
    }

    fn has_selection(&self) -> bool {
        !self.0.borrow().selected_text.is_empty()
    }
}

/// Checks whether a glyph at `pos` (with on-screen width `char_width`) falls inside `bounds`, treating
/// the first/last selected line specially (a multi-line selection covers a whole line's width between
/// its first and last lines, but only from/to the actual anchor/current x-position on those two edge
/// lines) — ported verbatim from `gpui-component`'s `text::inline::point_in_text_selection`
/// (`gpui-component-0.5.1/src/text/inline.rs`, MIT-licensed, read directly from the vendored dependency
/// source), which isn't reachable from outside that crate (`pub(super)`) — see [`SelectionState`]'s doc.
fn point_in_text_selection(pos: Point<Pixels>, char_width: Pixels, bounds: &Bounds<Pixels>, line_height: Pixels) -> bool {
    let top = bounds.top();
    let bottom = bounds.bottom();
    let left = bounds.left();
    let right = bounds.right();

    if pos.y + line_height < top || pos.y >= bottom {
        return false;
    }

    let single_line = (bottom - top) <= line_height;
    if single_line {
        return pos.x + char_width.half() >= left && pos.x + char_width.half() <= right;
    }

    let is_above = pos.y <= top;
    let is_below = pos.y + line_height >= bottom;

    if is_above {
        pos.x + char_width.half() >= left
    } else if is_below {
        pos.x + char_width.half() <= right
    } else {
        true
    }
}

/// A single row of chat text (STEP 5.5): renders like a plain `StyledText`, optionally with clickable
/// link ranges (replacing what used to be `InteractiveText`), and additionally participates in the
/// chat log's shared drag-to-select — see [`SelectionState`]'s doc for why this couldn't just wrap
/// `gpui-component`'s own selectable text widget instead. A thin custom [`Element`] (not a builder-style
/// composition) because painting a selection highlight *and* hit-testing clicks against character
/// ranges both need the row's resolved `TextLayout`, which only exists inside `paint`/after `prepaint`.
struct SelectableTextRow {
    id: gpui::ElementId,
    text: String,
    styled_text: StyledText,
    click_ranges: Rc<Vec<Range<usize>>>,
    click_hrefs: Rc<Vec<String>>,
    row_id: u64,
    selection: SelectionState,
}

impl SelectableTextRow {
    fn new(
        row_id: u64,
        text: String,
        runs: Vec<gpui::TextRun>,
        click_ranges: Vec<Range<usize>>,
        click_hrefs: Vec<String>,
        selection: SelectionState,
    ) -> Self {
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

        let range = self.selection.range_in(&self.text, &text_layout, window);
        if let Some(range) = &range {
            paint_selection_highlight(range, &text_layout, &bounds, window, cx);
        }
        self.selection.set_row_selection(self.row_id, &self.text, &range);

        if self.selection.is_dragging() {
            window.set_cursor_style(CursorStyle::IBeam, hitbox);
            // Re-registered fresh every paint (the idiom `gpui`/`gpui-component` custom elements use for
            // raw window-level input hooks — see `Window::on_mouse_event`'s doc: it only asserts the
            // frame currently being painted, not later ones) so the drag keeps tracking the mouse even
            // once it leaves this particular row's own bounds. `current_view` is this `ChatView`
            // entity's id (`Window::current_view`) — `App::notify(EntityId)` is the raw-context
            // counterpart of `Context::notify()`, needed since these closures only get `&mut App`.
            let current_view = window.current_view();
            let selection = self.selection.clone();
            window.on_mouse_event(move |event: &gpui::MouseMoveEvent, phase, _window, cx| {
                if !phase.bubble() {
                    return;
                }
                selection.update(event.position);
                cx.notify(current_view);
            });
            let selection = self.selection.clone();
            window.on_mouse_event(move |_event: &MouseUpEvent, phase, _window, cx| {
                if !phase.bubble() {
                    return;
                }
                selection.end();
                cx.notify(current_view);
            });
        } else {
            let mouse_position = window.mouse_position();
            if let Ok(ix) = text_layout.index_for_position(mouse_position) {
                if self.href_at(ix).is_some() {
                    window.set_cursor_style(CursorStyle::PointingHand, hitbox);
                }
            }
        }

        // Bugfix (user-reported): this used to live inside the `else` branch above (i.e. only
        // registered while `!self.selection.is_dragging()`), which meant it was never actually reached
        // by a real click — the *container's* own `on_mouse_down` (`ChatView::render`) sets `dragging =
        // true` and calls `cx.notify()` on every left mouse-down, including one that lands on a link,
        // which triggers a repaint *before* the matching mouse-up arrives; that repaint took the `if`
        // branch instead and never re-registered this listener, so no mouse-up handler capable of
        // opening a link was left installed by the time the click actually completed. Registered
        // unconditionally now — `SelectionState::is_click` below (computed from the mouse-*up*
        // position's actual delta from the mouse-down anchor, not paint-time drag state) is what
        // correctly tells a real drag apart from a plain click, same as it always did.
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
/// STEP 5.2: acted-on links now open behind a confirmation dialog (`LinkWarningPreference`, an in-memory
/// global — no persisted settings system exists yet, PLAN.md STEP 9's job) with a "don't ask me again"
/// checkbox, rather than opening immediately.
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
    /// STEP 5.2: tracks the log's scroll position so a sent message can jump it to the bottom
    /// immediately, and so the floating "scroll to bottom" button has something to act on.
    scroll_handle: ScrollHandle,
    /// STEP 5.5: drag-to-select state shared with every [`SelectableTextRow`] rendered this frame — see
    /// [`SelectionState`]'s doc.
    selection: SelectionState,
    /// STEP 5.5: lets the log itself (as opposed to the compose `Input`) hold keyboard focus, which
    /// [`CopySelection`]'s `"ChatLog"`-scoped keybinding needs to fire at all.
    focus_handle: FocusHandle,
    /// Bugfix: right-clicking a message bubble used to also trigger the log container's own
    /// `.context_menu(...)` on the exact same click (nesting two `ContextMenuExt` menus, one on the
    /// bubble and one on its ancestor, both fire — `gpui-component`'s vendored `ContextMenu` element
    /// never calls `stop_propagation`), showing two overlapping popups where the bottom one was
    /// unreachable/unresponsive. Fixed by having only *one* context menu (the container's) and letting
    /// a bubble's own `on_mouse_down(Right, ..)` just record which message was clicked here (its index
    /// into `log.messages`, not the formatted text itself — see `format_message_for_clipboard`'s doc);
    /// the container's builder reads (and clears, via `Option::take`) this to decide whether to prepend
    /// a "Copy message" item, so a later right-click elsewhere doesn't stick to a stale message.
    right_clicked_message: Option<usize>,
    /// Why the last Enter did not send (UX-01, STEP 9.5), shown above the message box until it no longer holds. The
    /// text is kept.
    not_sent: Option<NotSent>,
    /// The placeholder last pushed into `message_box`, so `render` only calls `set_placeholder` when the target
    /// actually changed (F14: the placeholder names the channel a message will go to).
    placeholder: String,
    _subscriptions: Vec<Subscription>,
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
    /// Notification sounds for incoming messages are triggered centrally by `main.rs`'s event loop
    /// (mirroring `NetEvent::TextMessage` straight into `state::ChatLog::push_incoming`'s returned
    /// `SoundEvent`) — unlike `RosterView`'s mute/deafen toolbar, nothing in this view plays a sound
    /// from a local, non-network-driven action, so it has no need for its own `SoundEngine` handle.
    pub fn new(window: &mut Window, cx: &mut Context<Self>, net: Rc<NetworkBridge>, roster: Entity<RosterView>) -> Self {
        let message_box = cx.new(|cx| MessageBox::new(&roster, window, cx));
        let subscription = cx.subscribe_in(&message_box, window, Self::on_message_box_event);
        Self {
            log: ChatLog::default(),
            message_box,
            net,
            roster,
            my_name: String::new(),
            scroll_handle: ScrollHandle::new(),
            selection: SelectionState::default(),
            focus_handle: cx.focus_handle(),
            right_clicked_message: None,
            not_sent: None,
            // The first render sets it.
            placeholder: String::new(),
            _subscriptions: vec![subscription],
        }
    }

    /// Read-only escape hatch for `main.rs`'s own cross-module test, which asserts on
    /// `.messages.len()` — every real push goes through `push_incoming`/`push_system_message` instead,
    /// so this never needs to hand out mutable access (which would let a caller bypass their
    /// stick-to-bottom check). `#[allow(dead_code)]`: the only caller is in `main.rs`'s `#[cfg(test)]`
    /// module, invisible to the plain `--bin` build.
    #[allow(dead_code)]
    pub fn log(&self) -> &ChatLog {
        &self.log
    }

    /// STEP 9: whether the compose box currently holds keyboard focus — `main.rs`'s shortcut dispatch
    /// consults this to suppress *every* local shortcut (PTT included) while the user is typing, since
    /// `InputState::on_key_down` never stops propagation (a typed key still bubbles up to `RumbleWindow`'s
    /// own listener regardless of what it inserts into the compose box). See PLAN.md's STEP 9 entry for
    /// why this is a focus check rather than a per-keystroke "does this produce text" heuristic.
    pub(crate) fn compose_is_focused(&self, window: &Window, cx: &App) -> bool {
        self.message_box.focus_handle(cx).is_focused(window)
    }

    /// `true` if the log's last rendered frame had the viewport pinned to the bottom — same
    /// "already at the bottom" computation `Render::render` uses to decide whether to show the
    /// floating scroll-to-bottom button, factored out so [`follow_bottom`](Self::follow_bottom) can
    /// decide whether to auto-follow.
    fn is_scrolled_to_bottom(&self) -> bool {
        let max_offset = self.scroll_handle.max_offset().y;
        max_offset <= px(0.) || self.scroll_handle.offset().y <= -max_offset + px(1.0)
    }

    /// Runs `f` against the log, then auto-follows to the bottom if the reader was already there
    /// beforehand — matching standard chat UX (Discord/Slack: stay pinned to the bottom as new
    /// messages arrive, but never yank someone's position while they're scrolled up reading history).
    /// Shared by [`push_incoming`](Self::push_incoming)/[`push_system_message`](Self::push_system_message)
    /// so the same check isn't duplicated at each call site.
    fn follow_bottom<T>(&mut self, f: impl FnOnce(&mut ChatLog) -> T) -> T {
        let was_at_bottom = self.is_scrolled_to_bottom();
        let result = f(&mut self.log);
        if was_at_bottom {
            self.scroll_to_bottom_now();
        }
        result
    }

    /// Folds an incoming `TextMessage` into the log (STEP 5.5 round 2: previously never scrolled at
    /// all) — see [`follow_bottom`](Self::follow_bottom) for the auto-scroll behavior (STEP 5.2's
    /// original rationale for *not* auto-scrolling incoming messages unconditionally still holds, this
    /// only adds the "already at the bottom" case that rationale didn't cover).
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

    /// STEP 8.1: local echo for a private/arbitrary-channel message sent via the roster's user/channel
    /// context menu (`ui::roster_actions`) — as opposed to `on_input_event`, which only ever targets the
    /// local user's *current* channel and echoes itself directly. Same necessity as that method's own
    /// `push_outgoing` call: the server never echoes a `TextMessage` back to its sender. Always jumps to
    /// the bottom (not just `follow_bottom`'s "only if already there") — mirrors `on_input_event`'s own
    /// "a message you just sent should never leave you scrolled away from it" behavior. The caller is
    /// responsible for its own `cx.notify()`, same convention as `push_incoming`/`push_system_message`.
    #[allow(clippy::too_many_arguments)]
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

    /// Jumps the log to the bottom immediately and robustly (STEP 5.5 — real bug, reported as "the
    /// scroll-to-bottom button needs two clicks to work"). `ScrollHandle::scroll_to_bottom` alone sets
    /// a one-shot flag that `gpui` consumes on the *next* prepaint against *that* frame's content
    /// height — if a message bubble's image is still decoding (near-zero height that frame), the flag
    /// gets consumed against a content height shorter than the real one, landing above the true bottom,
    /// and the button reappears until a second click lands on a frame where the height has settled.
    /// Writing a deliberately huge overscroll offset directly is self-correcting instead: `gpui`'s own
    /// scroll-clamping (`div.rs`'s `clamp_scroll_position`) pins any out-of-range offset to the exact
    /// bottom on every layout pass, using that pass's real (possibly still-growing) content height, not
    /// a value computed once and thrown away.
    fn scroll_to_bottom_now(&self) {
        self.scroll_handle.set_offset(point(px(0.), -px(f32::MAX / 2.0)));
        self.scroll_handle.scroll_to_bottom();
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
        // Goes to the end of the log: whoever sends wants to see it there (STEP 5.2).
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
        if self.selection.has_selection() {
            let text = self.format_selected_text(cx);
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Bugfix (user-reported: copying a selection spanning several messages produced an
    /// undifferentiated wall of text — no sender, no recipient, no boundary between messages) —
    /// reconstructs the clipboard text from [`SelectionState::selected_text_by_message`], prefixing
    /// each message's own selected text with [`format_message_line`]'s header and joining messages
    /// with a blank line so multiple messages read like a transcript. A row whose message has since
    /// been removed from the log (`clear_log` already resets the selection outright, but a future
    /// caller might not) is silently dropped rather than panicking on an out-of-bounds index.
    fn format_selected_text(&self, cx: &Context<Self>) -> String {
        let (channel_names, user_names) = self.roster_name_maps(cx);
        self.selection
            .selected_text_by_message()
            .into_iter()
            .filter_map(|(message_index, text)| {
                let message = self.log.messages.get(message_index)?;
                Some(format_message_line(message, &user_names, &channel_names, &text))
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }

    /// The per-message "Copy message" item's text — `None` if `index` no longer names a real message
    /// (the log could have been cleared, or trimmed, between the right-click and the menu actually
    /// opening). Built lazily here, at menu-open time, rather than eagerly for every message on every
    /// render — see `right_clicked_message`'s doc for why only the index is recorded up front.
    fn format_message_for_clipboard(&self, index: usize, cx: &Context<Self>) -> Option<String> {
        let message = self.log.messages.get(index)?;
        let (channel_names, user_names) = self.roster_name_maps(cx);
        Some(format_message_line(message, &user_names, &channel_names, &message.document.to_plain_text()))
    }

    /// Snapshot of channel/user display names keyed by id — shared by `render`'s on-screen message
    /// headers and both clipboard-formatting paths above, which used to each rebuild this same pair of
    /// maps independently. Only names are copied (not a full `Roster` clone, which would also
    /// deep-copy every user's avatar bytes) since that's all any of these callers ever look up.
    fn roster_name_maps(&self, cx: &Context<Self>) -> (BTreeMap<u32, String>, BTreeMap<u32, String>) {
        let roster = self.roster.read(cx).roster();
        let channel_names = roster.channels.iter().map(|(id, channel)| (*id, channel.name.clone())).collect();
        let user_names = roster.users.iter().map(|(id, user)| (*id, user.name.clone())).collect();
        (channel_names, user_names)
    }

    /// STEP 8.1: the log context menu's "Clear" — see `state::ChatLog::clear`'s doc for why this needs
    /// no confirmation. Also resets any in-progress/select-all selection, which would otherwise still
    /// reference now-deleted rows. `pub(crate)` since STEP 9.8: also the `ClearLog` shortcut (`main.rs`).
    pub(crate) fn clear_log(&mut self, cx: &mut Context<Self>) {
        self.log.clear();
        self.selection.clear();
        cx.notify();
    }

    /// Bugfix: called by a message bubble's `on_mouse_down(Right, ..)` — see
    /// `right_clicked_message`'s doc for why a bubble no longer opens its own menu directly, and
    /// records only its index rather than pre-formatting its clipboard text right away.
    fn record_right_clicked_message(&mut self, index: usize) {
        self.right_clicked_message = Some(index);
    }

    /// Bugfix: called once by the log's single `.context_menu(...)` builder each time it opens — see
    /// `right_clicked_message`'s doc. `Option::take` both answers "was a bubble right-clicked?" and
    /// resets the flag so it can't leak into a later right-click elsewhere in the log.
    fn take_right_clicked_message(&mut self) -> Option<usize> {
        self.right_clicked_message.take()
    }
}

impl Render for ChatView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let base_style = message_text_style(window);
        let look = MessageLook::new(cx.theme(), MAX_IMAGE_DISPLAY_SIZE);
        // STEP 5.5: snapshotted once per render (not re-read per message) — dispatching a header/badge
        // click needs the live `RosterView` entity, not this snapshot. See `roster_name_maps`'s doc.
        let (channel_names, user_names) = self.roster_name_maps(cx);
        let roster_entity = self.roster.clone();
        let view = cx.entity();
        let messages: Vec<AnyElement> = self
            .log
            .messages
            .iter()
            .enumerate()
            .map(|(ix, message)| {
                // F07 (STEP 9.8): one accessibility node per message, named "Alice, 12:03: text". The text
                // itself is drawn by `SelectableTextRow`, which GPUI does not expose, so the name carries it.
                // The log is a polite live region (below), so a new message is announced by this name; the
                // user's own messages are excluded, they would only repeat what was just typed.
                let name = message_accessible_name(message, &user_names, &channel_names);
                let own = message.own;
                div()
                    .id(("chat-message", ix as u64))
                    .w_full()
                    .role(gpui::Role::ListItem)
                    .aria_label(name)
                    .when(own, |el| el.a11y_synthetic_children(|tree| tree.parent_node().set_live(gpui::accesskit::Live::Off)))
                    .child(render_message(
                        ix,
                        message,
                        &base_style,
                        look,
                        &channel_names,
                        &user_names,
                        roster_entity.clone(),
                        view.clone(),
                        &self.selection,
                    ))
                    .into_any_element()
            })
            .collect();

        // STEP 5.5: the button should only appear when there's actually somewhere to scroll *to* — it
        // used to show unconditionally, even with an empty/short log or already at the bottom.
        // `max_offset().y` is 0 (never negative — `gpui` clamps it) when the content fits the
        // viewport, which both correctly hides the button here and reads as "at the bottom" for
        // `is_scrolled_to_bottom`'s auto-follow check (both read as their zero defaults before the
        // first paint too, same correct-by-construction default).
        let show_scroll_to_bottom = self.scroll_handle.max_offset().y > px(0.) && !self.is_scrolled_to_bottom();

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
                            .track_scroll(&self.scroll_handle)
                            // F07 (STEP 9.8): the transcript is a `Log` (the role GPUI Kit's own
                            // `MessageScroller` uses) and a polite live region, so a screen reader announces
                            // each new message by its accessible name. GPUI has no API for the `live`
                            // property, so it is written on this element's own AccessKit node the way GPUI
                            // Kit's `LiveRegion` does, through the synthetic-children hook; the messages
                            // inherit it (AccessKit's `live` is inherited from the parent).
                            .role(gpui::Role::Log)
                            .aria_label("Messages")
                            .a11y_synthetic_children(|tree| tree.parent_node().set_live(gpui::accesskit::Live::Polite))
                            .size_full()
                            .overflow_y_scroll()
                            .p_2()
                            // STEP 5.5: starts a text-selection drag — `SelectableTextRow::paint` takes
                            // over from here (tracking the actual mouse-move/mouse-up while dragging,
                            // painting the highlight, and collecting the selected text), see that type's
                            // doc. Individual interactive children (links, images, the sender name/
                            // channel badge) call `cx.stop_propagation()` so a plain click on those
                            // doesn't also arm a (invisible, zero-width, but still real) selection.
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                                    view.focus_handle.focus(window, cx);
                                    view.selection.start(event.position);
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
                                    let clicked_message = view.update(cx, |view, cx| {
                                        view.take_right_clicked_message().and_then(|index| view.format_message_for_clipboard(index, cx))
                                    });
                                    let view_for_copy = view.clone();
                                    let view_for_select_all = view.clone();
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
                                    .item(PopupMenuItem::new("Clear").icon(IconName::Delete).on_click(move |_, _window, cx| {
                                        view_for_clear.update(cx, |view, cx| view.clear_log(cx));
                                    }))
                                }
                            })
                            .child(v_flex().gap_2().children(messages)),
                    )
                    .child(
                        // STEP 5.2: floating "scroll to bottom" button — the log had no way to jump back
                        // down after scrolling up to read history.
                        div().absolute().bottom_3().right_3().when(show_scroll_to_bottom, |el| {
                            el.child(
                                Button::new("scroll-to-bottom")
                                    .icon(Icon::new(IconName::ArrowDown))
                                    .tooltip("Scroll to bottom")
                                    .accessibility_label("Scroll to bottom")
                                    .on_click(move |_, _window, cx| {
                                        // STEP 5.5: real bug — used to need two clicks (see
                                        // `scroll_to_bottom_now`'s doc for why `window.refresh()` alone
                                        // wasn't enough).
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

/// Renders one message as a themed, padded bubble (STEP 5.1 — the log used to be a flat, undecorated
/// list: no timestamp, no visual grouping, sender name the only thing distinguishing one message from the
/// next). Own outgoing messages get the theme's accent tint, everyone else's (and server-originated system
/// messages, `sender_name: None`) get a neutral one — `message.own` is set explicitly at push time (see
/// `state::chat`'s doc) rather than compared against the local display name, to sidestep a false positive
/// if another user happens to share it.
///
/// STEP 5.2: wrapped in a full-width `h_flex` (own → `justify_end`, other → `justify_start`) instead of
/// being a direct child of the message-list `v_flex`. That list is a column container, whose *default*
/// cross-axis alignment stretches every child to the same width (`gpui`'s `Style::default()` has
/// `align_items: None`, which resolves like CSS's `stretch`) — the direct-child bubble used to be forced
/// to a uniform width regardless of content, wasting the other half of the log for every message and (via
/// the same stretch reaching the header row inside) leaving the timestamp's on-screen position dependent
/// on the *previous* messages' widths rather than its own bubble's edge. Nesting inside an `h_flex` (row;
/// `align_items` only affects its *cross* axis, i.e. vertical, so the bubble's width is governed by
/// ordinary flex-basis/content sizing instead) lets the bubble shrink to its own content up to `max_w`,
/// and an explicit `w_full()` on the header row inside pins the timestamp to that bubble's own right edge.
///
/// Bugfix (user-reported: sender/recipient weren't included in anything copied to the clipboard,
/// making a multi-message selection unreadable) — the sender/recipient header text is factored out
/// here so it can be reused by both the on-screen bubble header below and the plain-text copy paths
/// (`ChatView::format_selected_text`, and this function's own per-message "Copy message" item).
fn message_sender_header(message: &ChatMessage, user_names: &BTreeMap<u32, String>) -> String {
    let sender = message.sender_name.as_deref().unwrap_or("Server");
    if message.scope == MessageScope::Private {
        if message.own {
            let name = message.target_session.and_then(|session| user_names.get(&session).cloned()).unwrap_or_else(|| "someone".to_string());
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
fn message_channel_suffix(message: &ChatMessage, channel_names: &BTreeMap<u32, String>) -> Option<String> {
    let channel_id = message.channel_id?;
    let name = channel_names.get(&channel_id)?;
    Some(if message.scope == MessageScope::Tree { format!(" (to #{name}, tree)") } else { format!(" (to #{name})") })
}

/// One line of clipboard-ready text for `body` — "[HH:MM] Header[ (to #channel)]: body" — combining
/// [`message_sender_header`]/[`message_channel_suffix`]/[`format_timestamp`], shared by
/// `ChatView::format_selected_text` (one call per selected message) and
/// `ChatView::format_message_for_clipboard` (the per-message "Copy message" item), so the two copy
/// paths can't drift on how a message's header is assembled.
fn format_message_line(message: &ChatMessage, user_names: &BTreeMap<u32, String>, channel_names: &BTreeMap<u32, String>, body: &str) -> String {
    let header = message_sender_header(message, user_names);
    let channel_suffix = message_channel_suffix(message, channel_names).unwrap_or_default();
    let timestamp = format_timestamp(message.timestamp);
    format!("[{timestamp}] {header}{channel_suffix}: {body}")
}

/// F07 (STEP 9.8): what a screen reader says for one message: "Alice, 12:03: text", "To Bob, 12:03: text",
/// "Alice (to #Lobby), 12:03: text" for a message with a channel badge, and "12:03: text" for a notice
/// (shown without a sender on screen, F13). The text is the plain-text form the clipboard copy uses.
fn message_accessible_name(message: &ChatMessage, user_names: &BTreeMap<u32, String>, channel_names: &BTreeMap<u32, String>) -> String {
    let time = format_timestamp(message.timestamp);
    let body = message.document.to_plain_text();
    let body = body.trim();
    if message.is_system {
        return format!("{time}: {body}");
    }
    let header = message_sender_header(message, user_names);
    let channel_suffix = message_channel_suffix(message, channel_names).unwrap_or_default();
    format!("{header}{channel_suffix}, {time}: {body}")
}

#[allow(clippy::too_many_arguments)]
fn render_message(
    index: usize,
    message: &ChatMessage,
    base_style: &TextStyle,
    look: MessageLook,
    channel_names: &BTreeMap<u32, String>,
    user_names: &BTreeMap<u32, String>,
    roster_entity: Entity<RosterView>,
    view: Entity<ChatView>,
    selection: &SelectionState,
) -> AnyElement {
    // STEP 5.5 (round 2 of feedback): a server-originated notice (`push_system_message` — connection
    // lifecycle, permission denials, roster activity) reads as a real chat message in a bubble, just
    // italicized, which puts it visually on par with something an actual person said. Rendered as a
    // single subtle inline line instead — "HH:MM Server: text", no bubble — confirmed with the user
    // (`/grill-me`) to apply uniformly to every kind of system message, not just roster activity.
    // Branches on the explicit `is_system` flag, not `sender_name.is_none()`: a real incoming message
    // whose actor isn't yet resolved in the roster also has `sender_name: None` and must still render
    // as a normal message, not an anonymized "Server:" line.
    if message.is_system {
        return render_system_message(index, message, base_style, look, selection);
    }

    let sender = message.sender_name.as_deref().unwrap_or("Server");
    let mut row_counter = 0usize;
    let (bg, fg) = if message.own { (look.own_bubble_bg, look.own_bubble_fg) } else { (look.other_bubble_bg, look.other_bubble_fg) };
    let look = look.for_bubble(message.own);
    // Sender name color (STEP 5.2): a deterministic hash→hue for *other* users' names, an intentional
    // deviation from the reference client (which has no such algorithm at all — verified by searching
    // `Log.cpp`/the bundled `.qss` themes; see this STEP's summary). Left off the local user's own
    // messages, whose bubble has its own tint and uses the bubble's text colour instead. STEP 9.5 (F11):
    // the hue is kept but its lightness is clamped to 4.5:1 against the bubble (`ui::colors`).
    let sender_color = if message.own { fg } else { colors::username_color(sender, look.other_bubble_bg, look.is_dark) };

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
    let header_text = message_sender_header(message, user_names);

    // STEP 5.5: clicking the header name selects `click_target` in the roster tree, mirroring the
    // original's `clientid:` log links (`Log::formatClientUser`) — only wired when a session is
    // actually known, which system/server messages never have.
    let sender_name_el = div().font_weight(FontWeight::BOLD).text_color(sender_color).child(header_text);
    let sender_name_el = match click_target {
        Some(target) => {
            let roster_entity = roster_entity.clone();
            sender_name_el
                .id(("chat-sender", index as u64))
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
        let name = channel_names.get(&channel_id)?.clone();
        let label = if message.scope == MessageScope::Tree { format!("To #{name} (Tree)") } else { format!("To #{name}") };
        let roster_entity = roster_entity.clone();
        Some(
            div()
                .id(("chat-channel-badge", index as u64))
                .cursor_pointer()
                .text_xs()
                .text_color(look.muted_fg)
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

    // Bugfix: per-message "Copy message" — always copies this message's own text regardless of any
    // active drag-selection, unlike the log's own container-level "Copy" (still there for Select
    // All/Clear, see `ChatView::render`'s doc), which only ever worked when text was already
    // selected. This bubble used to have its *own* `.context_menu(...)`, nested inside the log
    // container's — both fired on the same right-click (see `ChatView::right_clicked_message`'s
    // doc), so a right-click here just records this message's index (not its formatted clipboard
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
        .debug_selector(move || format!("chat-bubble-{index}"))
        .on_mouse_down(MouseButton::Right, move |_event, _window, cx| {
            view.update(cx, |view, _cx| view.record_right_clicked_message(index));
        })
        .child(
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .w_full()
                        .justify_between()
                        .gap_2()
                        .child(h_flex().gap_1().items_center().child(sender_name_el).children(channel_badge))
                        .child(div().text_xs().text_color(look.muted_fg).child(format_timestamp(message.timestamp))),
                )
                .child(render_document(index, &mut row_counter, &message.document, base_style, look, selection)),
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
    index: usize,
    message: &ChatMessage,
    base_style: &TextStyle,
    look: MessageLook,
    selection: &SelectionState,
) -> AnyElement {
    let mut row_counter = 0usize;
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
        .child(div().flex_1().min_w_0().child(render_document(index, &mut row_counter, &message.document, &muted_style, look, selection)))
        .into_any_element()
}

fn render_document(
    message_index: usize,
    row_counter: &mut usize,
    document: &Document,
    base_style: &TextStyle,
    look: MessageLook,
    selection: &SelectionState,
) -> AnyElement {
    v_flex()
        .gap_1()
        .children(document.0.iter().map(|block| render_block(message_index, row_counter, block, base_style, look, selection)))
        .into_any_element()
}

fn render_block(
    message_index: usize,
    row_counter: &mut usize,
    block: &Block,
    base_style: &TextStyle,
    look: MessageLook,
    selection: &SelectionState,
) -> AnyElement {
    match block {
        Block::Paragraph(inlines) => {
            v_flex()
                .gap_0()
                .children(render_inline_flow(message_index, row_counter, inlines, base_style, look.into(), selection))
                .into_any_element()
        }
        Block::Header(level, inlines) => {
            let sizes = [24.0, 22.0, 20.0, 18.0, 16.0, 14.0];
            let size = sizes[(*level as usize).saturating_sub(1).min(5)];
            let mut style = base_style.clone();
            style.font_weight = FontWeight::BOLD;
            style.font_size = gpui::AbsoluteLength::Pixels(px(size));
            v_flex().children(render_inline_flow(message_index, row_counter, inlines, &style, look.into(), selection)).into_any_element()
        }
        Block::Blockquote(inlines) => {
            let mut style = base_style.clone();
            style.font_style = FontStyle::Italic;
            div()
                .pl_2()
                .border_l_2()
                .border_color(look.border)
                .child(v_flex().children(render_inline_flow(message_index, row_counter, inlines, &style, look.into(), selection)))
                .into_any_element()
        }
        // Deliberately not wrapped like the other blocks: code is monospace and often meaningfully
        // indented, so hard-wrapping it mid-line would mangle it (same reasoning most chat/code UIs
        // use). Horizontal scroll keeps a too-wide line contained within the bubble instead — "never
        // overflow the visible bubble" without reformatting the code itself.
        Block::CodeBlock(code) => {
            let mut style = base_style.clone();
            style.font_family = "monospace".into();
            let container_id = next_row_id(message_index, row_counter);
            v_flex()
                // `overflow_x_scroll()` lives on `StatefulInteractiveElement`, which plain `Div`
                // doesn't implement — needs `.id(..)` first (same requirement `ChatLog`'s own
                // `overflow_y_scroll()` already has), hence the otherwise-unused id here.
                .id(("code-block", container_id))
                .max_w_full()
                .overflow_x_scroll()
                .bg(look.code_block_bg)
                .rounded_md()
                .p_1()
                .children(code.split('\n').map(|line| {
                    let id = next_row_id(message_index, row_counter);
                    SelectableTextRow::new(id, line.to_string(), vec![style.to_run(line.len())], Vec::new(), Vec::new(), selection.clone())
                }))
                .into_any_element()
        }
        Block::List(list) => render_list(message_index, row_counter, list, base_style, look, selection).into_any_element(),
    }
}

/// Recursive: a list item's own `sublist` (real bug fix — a `<ul>` nested inside an `<li>`, the shape
/// Qt's rich-text serializer emits for a "category: sub-items" list, e.g. a channel followed by its
/// users) renders indented directly under that item, not flattened into it with no separator.
fn render_list(
    message_index: usize,
    row_counter: &mut usize,
    list: &List,
    base_style: &TextStyle,
    look: MessageLook,
    selection: &SelectionState,
) -> impl IntoElement {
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
    // collapse to the same near-minimum width regardless of content once nested under `main.rs`'s real
    // `h_resizable` roster/chat split (never caught by `ui::chat`'s own tests, which exercise `ChatView`
    // in isolation — `main.rs`'s `full_window_long_list_message_bubble_is_wider_than_a_short_message` is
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
                                .children(render_inline_flow(message_index, row_counter, &item.inlines, base_style, look.into(), selection)),
                        ),
                )
                .when_some(item.sublist.as_deref(), |parent, sublist| {
                    parent.child(
                        div()
                            .pl_4()
                            .child(render_list(message_index, row_counter, sublist, base_style, look, selection).into_any_element()),
                    )
                })
        }))
}

/// Splits a block's inlines into rows: a run of `Text`/`Link` items flows into one combined
/// [`SelectableTextRow`] (so wrapping works across adjacent runs), while [`Inline::Break`] ends the
/// current row and [`Inline::Image`] gets a row of its own — see this module's doc for why images
/// aren't laid out inline with surrounding text.
fn render_inline_flow(
    message_index: usize,
    row_counter: &mut usize,
    inlines: &[Inline],
    base_style: &TextStyle,
    flow: FlowLook,
    selection: &SelectionState,
) -> Vec<AnyElement> {
    let mut rows: Vec<AnyElement> = Vec::new();
    let mut text = String::new();
    let mut runs: Vec<gpui::TextRun> = Vec::new();
    let mut click_ranges: Vec<Range<usize>> = Vec::new();
    let mut click_hrefs: Vec<String> = Vec::new();
    // Bugfix (user-reported), see `flush_text_row!`'s own doc for the two-round history: whether an
    // `Inline::Break` should force an empty row through depends on "has this flow emitted anything yet
    // at all" — tracked directly here (set once, monotonic for the rest of this flow) rather than
    // re-derived at each break from `text`/`rows`' own emptiness, which stood in for the same fact via
    // two unrelated proxies.
    let mut has_content = false;

    // Bugfix (user-reported): a blank line between paragraphs (two consecutive `\n`, i.e. two adjacent
    // `Inline::Break`s with no text between them — see `markdown_to_html`'s own "every `\n` becomes a
    // `<br/>`" deviation) used to vanish entirely. `flush_text_row!()`'s own "only if there's something
    // to flush" guard is correct for the *final* flush after the whole loop (a message that doesn't end
    // in a break must not get a bogus trailing empty row) but was wrongly applied to every `Inline::
    // Break` too, silently dropping the empty row a genuine blank line needs. `flush_text_row!(true)` at
    // an explicit break forces the row even when empty; the plain `flush_text_row!()` at the end of the
    // loop keeps the original guarded behavior.
    //
    // Second bugfix, found live right after the first: forcing *every* break blindly over-corrected —
    // a block whose own inline flow *starts* with a break (e.g. a header followed by "\n\n" before the
    // next paragraph: the blank line ends up as leading breaks in the *next* block's own inlines, since
    // blocks are split at the header boundary) produced a spurious leading empty row on top of the
    // `gap_1()` `render_document` already puts between blocks, doubling the visual gap. A break should
    // only force an empty row when it's genuinely *between* two pieces of content already seen in this
    // same flow (`has_content`) — not when nothing has been emitted yet.
    macro_rules! flush_text_row {
        () => {
            flush_text_row!(false)
        };
        ($force:expr) => {
            if $force || !text.is_empty() {
                let id = next_row_id(message_index, row_counter);
                rows.push(
                    SelectableTextRow::new(
                        id,
                        std::mem::take(&mut text),
                        std::mem::take(&mut runs),
                        std::mem::take(&mut click_ranges),
                        std::mem::take(&mut click_hrefs),
                        selection.clone(),
                    )
                    .into_any_element(),
                );
            }
        };
    }

    for inline in inlines {
        match inline {
            Inline::Text(run) => {
                runs.push(text_run_for(base_style, run, flow.background));
                text.push_str(&run.text);
                has_content = true;
            }
            Inline::Link { href, runs: link_runs } => {
                let start = text.len();
                for run in link_runs {
                    // Bugfix (user-reported): link text used to render identically to plain text —
                    // `text_run_for` only applies bold/italic/color/etc. from the HTML formatting
                    // itself, nothing marked "this is a link". Colored + underlined here on top of
                    // whatever `text_run_for` produced, mirroring the conventional link affordance
                    // (and `PopupMenu`'s own `link` item styling elsewhere in `gpui-component`).
                    let mut text_run = text_run_for(base_style, run, flow.background);
                    text_run.color = flow.link;
                    text_run.underline = Some(gpui::UnderlineStyle { thickness: px(1.0), color: None, wavy: false });
                    runs.push(text_run);
                    text.push_str(&run.text);
                }
                if text.len() > start {
                    click_ranges.push(start..text.len());
                    click_hrefs.push(href.clone());
                    has_content = true;
                }
            }
            Inline::Break => flush_text_row!(has_content),
            Inline::Image(image) => {
                flush_text_row!();
                let id = next_row_id(message_index, row_counter);
                rows.push(render_image(id, image, flow.max_image_size));
                has_content = true;
            }
        }
    }
    flush_text_row!();
    rows
}

fn next_row_id(message_index: usize, row_counter: &mut usize) -> u64 {
    let id = ((message_index as u64) << 32) | (*row_counter as u64);
    *row_counter += 1;
    id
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
fn render_image(id: u64, image: &ChatImage, max_size: f32) -> AnyElement {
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
        bytes = image.bytes.len(),
        width = image.width,
        height = image.height,
        rendered_width,
        rendered_height,
        has_link = link.is_some(),
        "rendering chat image"
    );

    div()
        .id(("chat-image", id))
        .cursor_pointer()
        .debug_selector(move || format!("chat-image-{id}"))
        // Narrower when the bubble is, and then lower as well.
        .max_w_full()
        .child(img(gpui_image_source(image)).w(px(rendered_width)).max_w_full().aspect_ratio(rendered_width / rendered_height))
        .on_mouse_down(MouseButton::Left, move |_event, window, cx| {
            // STEP 5.5: without this, the container's own `on_mouse_down` (which starts a text
            // selection drag, see `ChatView::render`) would also see this same press.
            cx.stop_propagation();
            match &link {
                Some(href) => handle_link_click(href, window, cx),
                None => image_viewer::open(&image_for_click, window, cx),
            }
        })
        // STEP 5.8: right-click to save/copy, same menu as the fullscreen viewer (`ui::image_actions`).
        .context_menu(move |menu, _window, _cx| image_actions::context_menu_items(menu, &image_for_menu))
        .into_any_element()
}

fn gpui_image_source(image: &ChatImage) -> std::sync::Arc<gpui::Image> {
    std::sync::Arc::new(gpui::Image::from_bytes(image.mime.into(), image.bytes.to_vec()))
}

/// A formatted text outside the chat log (a comment, a channel description), with a text selection of its own.
pub(crate) struct DocumentView {
    document: Document,
    max_image_size: f32,
    selection: SelectionState,
    focus_handle: FocusHandle,
}

impl DocumentView {
    /// Reads untrusted `html` as a chat message is read: nothing is loaded from the network.
    pub(crate) fn new(html: &str, max_image_size: f32, cx: &mut Context<Self>) -> Self {
        Self { document: sanitize(html), max_image_size, selection: SelectionState::default(), focus_handle: cx.focus_handle() }
    }

    #[cfg(test)]
    pub(crate) fn plain_text(&self) -> String {
        self.document.to_plain_text()
    }

    fn on_copy_selection(&mut self, _action: &CopySelection, _window: &mut Window, cx: &mut Context<Self>) {
        let text = self.selection.selected_text();
        if !text.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }
}

impl Render for DocumentView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let look = MessageLook::new(cx.theme(), self.max_image_size);
        div()
            .id("document")
            .key_context(CHAT_LOG_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_copy_selection))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|view, event: &MouseDownEvent, window, cx| {
                    view.focus_handle.focus(window, cx);
                    view.selection.start(event.position);
                    cx.notify();
                }),
            )
            // GPUI does not expose the text rows to screen readers: the name carries the text, as in the log.
            .role(gpui::Role::Document)
            .aria_label(self.document.to_plain_text())
            .w_full()
            .child(render_document(0, &mut 0, &self.document, &message_text_style(window), look, &self.selection))
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::time::SystemTime;

    use gpui_component::Root;
    use mumble_client::mumble_proto::tcp::{ChannelState, UserState};

    use super::*;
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
    /// `ChatView` in isolation (no `h_resizable` split) — see `main.rs`'s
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
        let _chat = holder.borrow_mut().take().unwrap();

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
    /// same header format `format_selected_text` uses, and `None`s out gracefully for a stale index
    /// (e.g. the log was cleared between the right-click and the menu actually opening) instead of
    /// panicking.
    #[gpui::test]
    async fn format_message_for_clipboard_resolves_the_recorded_index_lazily(cx: &mut gpui::TestAppContext) {
        cx.update(gpui_component::init);
        let net_bridge = Rc::new(NetworkBridge::spawn(None, VoiceOptions { aec_enabled: false, ..Default::default() }, None).0);

        let (chat, cx) = {
            let net_bridge = net_bridge.clone();
            cx.add_window_view(move |window, cx| {
                let roster = cx.new(|cx| RosterView::new(net_bridge.clone(), Rc::new(None), false, false, cx));
                ChatView::new(window, cx, net_bridge.clone(), roster)
            })
        };

        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let time = format_timestamp(instant);

        chat.update(cx, |chat, cx| {
            let mut message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
            message.timestamp = instant;
            chat.log.messages.push(message);

            assert_eq!(chat.format_message_for_clipboard(0, cx), Some(format!("[{time}] Alice: ")));
            assert_eq!(chat.format_message_for_clipboard(1, cx), None, "index 1 names no message — must not panic");
        });
    }

    // -- message_accessible_name (F07, STEP 9.8) ---------------------------------------------------------

    #[test]
    fn a_message_is_named_by_sender_time_and_text() {
        let time = format_timestamp(SystemTime::UNIX_EPOCH);
        let users = BTreeMap::from([(2, "Bob".to_string())]);
        let channels = BTreeMap::from([(7, "Lobby".to_string())]);

        let mut message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
        message.document = crate::chat::sanitize::sanitize("hello <b>there</b>");
        assert_eq!(message_accessible_name(&message, &users, &channels), format!("Alice, {time}: hello there"));

        message.channel_id = Some(7);
        assert_eq!(message_accessible_name(&message, &users, &channels), format!("Alice (to #Lobby), {time}: hello there"));

        let mut private = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(2), None);
        private.document = crate::chat::sanitize::sanitize("hi");
        assert_eq!(message_accessible_name(&private, &users, &channels), format!("To Bob, {time}: hi"));

        // A notice has no sender on screen (F13), so none is spoken either.
        let mut notice = test_message(MessageScope::Unscoped, false, None, None, None, None);
        notice.is_system = true;
        notice.document = crate::chat::sanitize::sanitize("Connected.");
        assert_eq!(message_accessible_name(&notice, &users, &channels), format!("{time}: Connected."));
    }

    // -- message_sender_header / message_channel_suffix (bugfix: sender/recipient missing from copy) --

    #[test]
    fn a_channel_message_headers_with_just_the_sender_name() {
        let names = BTreeMap::new();
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_sender_header(&message, &names), "Alice");
    }

    #[test]
    fn an_own_private_message_headers_as_to_the_recipient() {
        let names = BTreeMap::from([(42, "Bob".to_string())]);
        let message = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(42), None);
        assert_eq!(message_sender_header(&message, &names), "To Bob");
    }

    #[test]
    fn an_own_private_message_to_an_unknown_session_falls_back_to_someone() {
        let names = BTreeMap::new();
        let message = test_message(MessageScope::Private, true, Some("me"), Some(1), Some(42), None);
        assert_eq!(message_sender_header(&message, &names), "To someone");
    }

    #[test]
    fn an_incoming_private_message_headers_as_from_the_sender() {
        let names = BTreeMap::new();
        let message = test_message(MessageScope::Private, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_sender_header(&message, &names), "From Alice");
    }

    #[test]
    fn a_channel_scoped_message_has_a_to_channel_suffix() {
        let names = BTreeMap::from([(7, "general".to_string())]);
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &names), Some(" (to #general)".to_string()));
    }

    #[test]
    fn a_tree_scoped_message_notes_the_tree_send_in_its_suffix() {
        let names = BTreeMap::from([(7, "general".to_string())]);
        let message = test_message(MessageScope::Tree, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &names), Some(" (to #general, tree)".to_string()));
    }

    #[test]
    fn a_private_message_has_no_channel_suffix() {
        let names = BTreeMap::new();
        let message = test_message(MessageScope::Private, false, Some("Alice"), Some(1), None, None);
        assert_eq!(message_channel_suffix(&message, &names), None);
    }

    #[test]
    fn a_channel_no_longer_known_locally_has_no_suffix_rather_than_a_stale_name() {
        let names = BTreeMap::new();
        let message = test_message(MessageScope::Channel, false, Some("Alice"), Some(1), None, Some(7));
        assert_eq!(message_channel_suffix(&message, &names), None);
    }

    // -- render_inline_flow (bugfix: a blank line between paragraphs used to vanish) --

    /// Regression test for the reported bug: a blank line between two paragraphs (two consecutive
    /// `Inline::Break`s with no text between them — see `markdown_to_html`'s "every `\n` becomes a
    /// `<br/>`" doc) used to be silently dropped, collapsing every paragraph together with no visible
    /// gap. `render_inline_flow` takes no `Window`/`cx` at all, so this exercises the real row-splitting
    /// logic directly, no gpui test harness needed.
    #[test]
    fn a_blank_line_between_paragraphs_produces_a_row_not_a_dropped_one() {
        let base_style = TextStyle::default();
        let selection = SelectionState::default();
        let inlines = vec![
            Inline::Text(ChatTextRun::plain("para one")),
            Inline::Break,
            Inline::Break,
            Inline::Text(ChatTextRun::plain("para two")),
        ];

        let rows = render_inline_flow(0, &mut 0, &inlines, &base_style, FlowLook::default(), &selection);

        assert_eq!(rows.len(), 3, "expected a row each for \"para one\", the blank line, and \"para two\"");
    }

    /// A single break (not two consecutive ones) must still behave exactly as before — only an empty
    /// row *between* two breaks is new behavior, a lone break with real text on both sides was already
    /// correct.
    #[test]
    fn a_single_break_between_two_lines_still_produces_exactly_two_rows() {
        let base_style = TextStyle::default();
        let selection = SelectionState::default();
        let inlines = vec![Inline::Text(ChatTextRun::plain("line one")), Inline::Break, Inline::Text(ChatTextRun::plain("line two"))];

        let rows = render_inline_flow(0, &mut 0, &inlines, &base_style, FlowLook::default(), &selection);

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
        let base_style = TextStyle::default();
        let selection = SelectionState::default();
        let inlines = vec![Inline::Break, Inline::Break, Inline::Text(ChatTextRun::plain("Bold"))];

        let rows = render_inline_flow(0, &mut 0, &inlines, &base_style, FlowLook::default(), &selection);

        assert_eq!(rows.len(), 1, "leading breaks before any content must not produce empty rows");
    }

    /// A message that doesn't end in a break must not gain a bogus trailing empty row — the *final*
    /// flush after the loop stays guarded (only the explicit `Inline::Break` case was changed to force
    /// the row through even when empty).
    #[test]
    fn a_message_not_ending_in_a_break_has_no_trailing_empty_row() {
        let base_style = TextStyle::default();
        let selection = SelectionState::default();
        let inlines = vec![Inline::Text(ChatTextRun::plain("just one line"))];

        let rows = render_inline_flow(0, &mut 0, &inlines, &base_style, FlowLook::default(), &selection);

        assert_eq!(rows.len(), 1);
    }

    // -- SelectionState::selected_text_by_message (bugfix: multi-message copy was undifferentiated) --

    #[test]
    fn rows_from_the_same_message_are_joined_into_one_group() {
        let selection = SelectionState::default();
        selection.set_row_selection(next_row_id(0, &mut 0), "first row", &Some(0.."first row".len()));
        selection.set_row_selection(next_row_id(0, &mut 1), "second row", &Some(0.."second row".len()));
        assert_eq!(selection.selected_text_by_message(), vec![(0, "first row\nsecond row".to_string())]);
    }

    #[test]
    fn rows_from_different_messages_stay_in_separate_groups_in_document_order() {
        let selection = SelectionState::default();
        selection.set_row_selection(next_row_id(0, &mut 0), "from message zero", &Some(0.."from message zero".len()));
        selection.set_row_selection(next_row_id(1, &mut 0), "from message one", &Some(0.."from message one".len()));
        assert_eq!(
            selection.selected_text_by_message(),
            vec![(0, "from message zero".to_string()), (1, "from message one".to_string())]
        );
    }

    // -- ChatView::format_selected_text (bugfix, end to end) --

    /// Regression test for the reported bug: selecting text across a channel message and a private
    /// message used to copy as a bare, undifferentiated wall of text — no way to tell who said what
    /// or who a private message was to. Directly seeds `chat.log`/`chat.selection` (bypassing the
    /// real mouse-drag geometry, which `range_in`'s own tests already cover) to isolate the actual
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
            chat.log.messages.push(channel_message);
            chat.log.messages.push(private_message);
            chat.selection.set_row_selection(next_row_id(0, &mut 0), "hello everyone", &Some(0.."hello everyone".len()));
            chat.selection.set_row_selection(next_row_id(1, &mut 0), "hey Bob", &Some(0.."hey Bob".len()));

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

    // -- selection geometry (STEP 5.5) ---------------------------------------------------------------
    //
    // `point_in_text_selection` is pure (no `Window`/`App` needed) — ported test cases from
    // `gpui-component`'s own `text::inline::tests::test_point_in_text_selection`
    // (`gpui-component-0.5.1/src/text/inline.rs`), read directly from the vendored dependency source,
    // covering first/middle/last line and above/below-bounds cases for a multi-line selection.

    #[test]
    fn point_in_text_selection_multi_line_cases() {
        let line_height = px(20.);
        let char_width = px(10.);
        let bounds = Bounds { origin: point(px(50.), px(50.)), size: gpui::size(px(100.), px(100.)) };

        // First line, at the top edge: in bounds.
        assert!(point_in_text_selection(point(px(50.), px(50.)), char_width, &bounds, line_height));
        // First line, left of the selection: out.
        assert!(!point_in_text_selection(point(px(40.), px(50.)), char_width, &bounds, line_height));
        // First line, right of the selection start (still within the row, which spans to the far
        // right on a multi-line selection): in.
        assert!(point_in_text_selection(point(px(160.), px(50.)), char_width, &bounds, line_height));
        // A middle line: unconditionally in, regardless of x.
        assert!(point_in_text_selection(point(px(40.), px(70.)), char_width, &bounds, line_height));
        assert!(point_in_text_selection(point(px(160.), px(70.)), char_width, &bounds, line_height));
        // Last line, within the selection's end x: in.
        assert!(point_in_text_selection(point(px(100.), px(140.)), char_width, &bounds, line_height));
        // Last line, past the selection's end x: out.
        assert!(!point_in_text_selection(point(px(160.), px(140.)), char_width, &bounds, line_height));
        // Above the whole selection: out.
        assert!(!point_in_text_selection(point(px(100.), px(20.)), char_width, &bounds, line_height));
        // Below the whole selection: out.
        assert!(!point_in_text_selection(point(px(100.), px(160.)), char_width, &bounds, line_height));
    }

    #[test]
    fn point_in_text_selection_single_line_only_checks_horizontal_bounds() {
        let line_height = px(20.);
        let char_width = px(10.);
        let bounds = Bounds { origin: point(px(50.), px(50.)), size: gpui::size(px(100.), px(20.)) };
        assert!(point_in_text_selection(point(px(100.), px(55.)), char_width, &bounds, line_height));
        assert!(!point_in_text_selection(point(px(30.), px(55.)), char_width, &bounds, line_height));
    }

    // -- SelectionState click-vs-drag threshold --------------------------------------------------------

    #[test]
    fn a_plain_click_with_no_movement_is_a_click_not_a_drag() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)));
        assert!(selection.is_click(point(px(10.), px(10.))));
    }

    #[test]
    fn a_small_jitter_below_the_tolerance_is_still_a_click() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)));
        assert!(selection.is_click(point(px(11.), px(10.))));
    }

    #[test]
    fn moving_past_the_tolerance_is_a_drag_not_a_click() {
        let selection = SelectionState::default();
        selection.start(point(px(10.), px(10.)));
        assert!(!selection.is_click(point(px(20.), px(10.))));
    }

    #[test]
    fn with_no_drag_started_at_all_a_mouse_up_is_a_click() {
        let selection = SelectionState::default();
        assert!(selection.is_click(point(px(10.), px(10.))));
    }

    // -- SelectionState row bookkeeping / copy text ----------------------------------------------------

    #[test]
    fn selected_text_joins_rows_in_row_id_order_regardless_of_insertion_order() {
        let selection = SelectionState::default();
        selection.set_row_selection(2, "second row", &Some(0..6));
        selection.set_row_selection(1, "first row", &Some(0..5));
        assert!(selection.has_selection());
        assert_eq!(selection.selected_text(), "first\nsecond");
    }

    #[test]
    fn clearing_a_rows_selection_removes_it_from_the_copied_text() {
        let selection = SelectionState::default();
        selection.set_row_selection(1, "first row", &Some(0..5));
        selection.set_row_selection(2, "second row", &Some(0..6));
        selection.set_row_selection(2, "second row", &None);
        assert_eq!(selection.selected_text(), "first");
    }

    #[test]
    fn no_rows_selected_means_no_selection() {
        let selection = SelectionState::default();
        assert!(!selection.has_selection());
        assert_eq!(selection.selected_text(), "");
    }

    // -- SelectionState select-all / clear (STEP 8.1) ---------------------------------------------------

    #[test]
    fn select_all_sets_the_flag_and_starting_a_new_drag_clears_it_again() {
        let selection = SelectionState::default();
        selection.select_all();
        assert!(selection.0.borrow().select_all);

        selection.start(point(px(10.), px(10.)));
        assert!(!selection.0.borrow().select_all, "beginning a fresh drag must exit select-all mode");
    }

    #[test]
    fn select_all_does_not_itself_populate_selected_text() {
        // `select_all` only flips the flag — `range_in`/`set_row_selection` refilling `selected_text`
        // for every row happens on the next paint pass, driven by the caller's own `cx.notify()`
        // (documented on `select_all`'s own doc); this proves the flag alone isn't mistaken for content.
        let selection = SelectionState::default();
        selection.select_all();
        assert!(!selection.has_selection());
    }

    #[test]
    fn clear_resets_a_populated_selection() {
        let selection = SelectionState::default();
        selection.set_row_selection(1, "first row", &Some(0..5));
        assert!(selection.has_selection());

        selection.clear();
        assert!(!selection.has_selection());
        assert_eq!(selection.selected_text(), "");
    }

    #[test]
    fn clear_also_exits_select_all_mode() {
        let selection = SelectionState::default();
        selection.select_all();
        selection.clear();
        assert!(!selection.0.borrow().select_all);
    }
}
