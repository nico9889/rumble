//! The box under the chat in which messages are written (`planning/WP-R10-writing-messages.md`).
//!
//! The text is Markdown and stays so: the field only shows how it will look, from the same scan that makes the HTML
//! (`chat::markdown::read`). While a name is typed after `:` or `@`, a list over the field offers what it may become. Where a message goes, and whether it may, is `ui::chat`'s business.

use std::collections::VecDeque;
use std::ops::Range;

use gpui::{
    actions, deferred, div, img, prelude::*, px, App, Context, Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FontStyle, FontWeight,
    HighlightStyle, KeyBinding, MouseButton, SharedString, StrikethroughStyle, Subscription, UnderlineStyle, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{Enter, Escape, IndentInline, Input, InputEvent, InputState, MoveDown, MoveUp, TextDecoration, Textarea, TextareaState};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, IconName, Selectable, Sizable, Theme, WindowExt};

use crate::chat::markdown::{self, MarkdownStyle};
use crate::chat::markdown_edit::{self, Command, Link, Replacement};
use crate::chat::model::Image;
use crate::chat::rich_text::{image_bytes_for, image_html, HtmlLength};
use crate::chat::sanitize::{check_image, link_address};
use crate::chat::suggestions::{self, Suggestion};
use crate::chat::{markdown_to_html, plain_to_html};
use crate::state::{ServerLimits, SettingsStore};
use crate::ui::pick_image::{pick_image, prepare_image, room_for_image, ImageSource};
use crate::ui::{colors, RosterView};

const CONTEXT: &str = "MessageBox";
const IMAGE_PROBLEM: &str = "Unable to add the image";
/// How many sent texts come back with Ctrl+Up, as in the original client.
const HISTORY: usize = 50;
/// A longer text shows no formatting while it is written: each change reads all of it.
const MAX_STYLED_LENGTH: usize = 20_000;

actions!(message_box, [InsertNewline, ToggleBold, ToggleItalic, EditLink, EarlierMessage, LaterMessage]);

/// Shift+Enter adds a line. The field binds it as well, but there it also counts as Enter.
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("shift-enter", InsertNewline, Some("Input")),
        KeyBinding::new("ctrl-b", ToggleBold, Some(CONTEXT)),
        KeyBinding::new("cmd-b", ToggleBold, Some(CONTEXT)),
        KeyBinding::new("ctrl-i", ToggleItalic, Some(CONTEXT)),
        KeyBinding::new("cmd-i", ToggleItalic, Some(CONTEXT)),
        KeyBinding::new("ctrl-l", EditLink, Some(CONTEXT)),
        KeyBinding::new("cmd-l", EditLink, Some(CONTEXT)),
        KeyBinding::new("ctrl-up", EarlierMessage, Some(CONTEXT)),
        KeyBinding::new("ctrl-down", LaterMessage, Some(CONTEXT)),
    ]);
}

/// How the text becomes a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reading {
    Markdown,
    /// Ctrl+Enter: exactly as written.
    Plain,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MessageBoxEvent {
    Submitted(Reading),
    /// The text or the images changed.
    Changed,
    /// An image was offered to a server that takes none.
    ImageRefused,
}

/// The texts sent since rumble started, the latest last.
#[derive(Default)]
struct History {
    sent: VecDeque<String>,
    /// Which of them is in the box, and the text that was there before.
    shown: Option<(usize, String)>,
}

impl History {
    fn push(&mut self, text: String) {
        self.shown = None;
        if text.trim().is_empty() || self.sent.back() == Some(&text) {
            return;
        }
        if self.sent.len() == HISTORY {
            self.sent.pop_front();
        }
        self.sent.push_back(text);
    }

    /// What Ctrl+Up shows when `current` is in the box.
    fn earlier(&mut self, current: &str) -> Option<String> {
        let (index, draft) = match self.shown.take() {
            Some((index, draft)) => (index.saturating_sub(1), draft),
            None => (self.sent.len().checked_sub(1)?, current.to_string()),
        };
        self.shown = Some((index, draft));
        self.sent.get(index).cloned()
    }

    /// What Ctrl+Down shows: at the end, the text that was being written.
    fn later(&mut self) -> Option<String> {
        let (index, draft) = self.shown.take()?;
        match self.sent.get(index + 1) {
            Some(text) => {
                self.shown = Some((index + 1, draft));
                Some(text.clone())
            }
            None => Some(draft),
        }
    }
}

/// The open list of suggestions.
struct Offer {
    /// What a suggestion takes the place of.
    range: Range<usize>,
    /// Never empty.
    rows: Vec<Suggestion>,
    chosen: usize,
}

pub(crate) struct MessageBox {
    field: Entity<TextareaState>,
    roster: Entity<RosterView>,
    offer: Option<Offer>,
    /// Where the name starts whose list was closed with Escape.
    declined: Option<usize>,
    /// The text before the last change.
    previous_text: String,
    limits: ServerLimits,
    images: Vec<Image>,
    history: History,
    bar_shown: bool,
    /// To the field, which belongs to one window.
    _field_subscriptions: [Subscription; 2],
    _subscriptions: [Subscription; 2],
}

impl EventEmitter<MessageBoxEvent> for MessageBox {}

impl Focusable for MessageBox {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field.focus_handle(cx)
    }
}

impl MessageBox {
    pub(crate) fn new(roster: &Entity<RosterView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (field, field_subscriptions) = Self::new_field(window, cx);
        let subscriptions = [
            cx.observe(roster, |message_box, roster, cx| {
                let limits = roster.read(cx).roster().limits;
                if limits != message_box.limits {
                    message_box.limits = limits;
                    message_box.refresh_styles(cx);
                }
            }),
            cx.observe_global::<Theme>(|message_box, cx| message_box.refresh_styles(cx)),
        ];
        let limits = roster.read(cx).roster().limits;
        let bar_shown = cx.try_global::<SettingsStore>().is_some_and(|store| store.settings().show_formatting_bar);
        Self {
            field,
            roster: roster.clone(),
            offer: None,
            declined: None,
            previous_text: String::new(),
            limits,
            images: Vec::new(),
            history: History::default(),
            bar_shown,
            _field_subscriptions: field_subscriptions,
            _subscriptions: subscriptions,
        }
    }

    /// Moves to `window` with what is being written.
    pub(crate) fn rehost(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.field.read(cx).text().to_string();
        (self.field, self._field_subscriptions) = Self::new_field(window, cx);
        self.show_text(text, window, cx);
    }

    fn new_field(window: &mut Window, cx: &mut Context<Self>) -> (Entity<TextareaState>, [Subscription; 2]) {
        // Grows with the text (STEP 5.3), then scrolls.
        let field = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 5));
        let subscriptions = [
            cx.subscribe_in(&field, window, |message_box, _, event: &InputEvent, window, cx| match event {
                InputEvent::Change => {
                    message_box.changed(cx);
                    message_box.suggest(window, cx);
                }
                InputEvent::Blur => message_box.close_offer(cx),
                InputEvent::Focus | InputEvent::PressEnter { .. } => {}
            }),
            // The cursor moves without a change of the text, and the bar shows the formatting at the cursor.
            cx.observe(&field, |message_box, field, cx| {
                let cursor = field.read(cx).cursor();
                message_box.offer.take_if(|offer| offer.range.end != cursor);
                cx.notify();
            }),
        ];
        (field, subscriptions)
    }

    #[cfg(test)]
    pub(crate) fn text(&self, cx: &App) -> String {
        self.field.read(cx).text().to_string()
    }

    pub(crate) fn set_placeholder(&self, placeholder: String, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |field, cx| field.set_placeholder(placeholder, window, cx));
    }

    /// The message as HTML with its images, `None` when there is nothing to send.
    pub(crate) fn html(&self, reading: Reading, cx: &App) -> Option<String> {
        let text = self.field.read(cx).text().to_string();
        let mut parts = Vec::with_capacity(1 + self.images.len());
        if !text.trim().is_empty() {
            parts.push(match reading {
                Reading::Markdown => markdown_to_html(&text),
                Reading::Plain => plain_to_html(&text),
            });
        }
        parts.extend(self.images.iter().map(image_html));
        (!parts.is_empty()).then(|| parts.join("<br/>"))
    }

    pub(crate) fn has_images(&self) -> bool {
        !self.images.is_empty()
    }

    /// Empties the box after the message was sent.
    pub(crate) fn sent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.history.push(self.field.read(cx).text().to_string());
        self.images.clear();
        self.show_text(String::new(), window, cx);
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        self.refresh_styles(cx);
        cx.emit(MessageBoxEvent::Changed);
    }

    fn refresh_styles(&mut self, cx: &mut Context<Self>) {
        let muted = colors::readable_on(cx.theme().muted_foreground, cx.theme().background, colors::TEXT);
        let link = colors::readable_on(cx.theme().link, cx.theme().background, colors::TEXT);
        let code_background = cx.theme().muted;
        let highlight = |style: MarkdownStyle| HighlightStyle {
            color: if style.syntax { Some(muted) } else { style.link.then_some(link) },
            font_weight: (style.bold || style.heading).then_some(FontWeight::BOLD),
            font_style: (style.italic || style.quote).then_some(FontStyle::Italic),
            underline: style.link.then_some(UnderlineStyle { thickness: px(1.), ..Default::default() }),
            strikethrough: style.strikethrough.then_some(StrikethroughStyle { thickness: px(1.), color: None }),
            background_color: style.code.then_some(code_background),
            ..Default::default()
        };
        let text = self.field.read(cx).text().to_string();
        let styles = if self.limits.html && text.len() <= MAX_STYLED_LENGTH { markdown::read(&text).styles } else { Vec::new() };
        let decorations = styles.into_iter().map(|(range, style)| TextDecoration::new(range, highlight(style))).collect();
        self.field.update(cx, |field, cx| field.set_decorations(decorations, cx));
        cx.notify();
    }

    /// Looks at what was just typed: a complete `:name:` becomes its emoji, the beginning of a name opens the list.
    fn suggest(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let field = self.field.read(cx);
        let (text, cursor, selects) = (field.text().to_string(), field.cursor(), !field.selected_range().is_empty());
        let previous = std::mem::replace(&mut self.previous_text, text.clone());
        if previous == text {
            return;
        }
        self.offer = None;
        cx.notify();
        if text.len() > MAX_STYLED_LENGTH || selects {
            return;
        }
        // Only when the last `:` was typed now: Ctrl+Z gives the name back and must not lose it again.
        let typed_colon = text[..cursor].strip_suffix(':').is_some_and(|before| previous.strip_prefix(before) == Some(&text[cursor..]));
        if let Some((range, emoji)) = typed_colon.then(|| suggestions::complete_emoji_at(&text, cursor)).flatten() {
            self.insert(range, emoji.to_string(), window, cx);
            return;
        }
        let query = suggestions::query_at(&text, cursor);
        self.declined.take_if(|start| query.as_ref().is_none_or(|query| query.range.start != *start));
        let Some(query) = query.filter(|_| self.declined.is_none()) else { return };
        let roster = self.roster.read(cx).roster();
        let others = roster.users.values().filter(|user| Some(user.session) != roster.my_session).map(|user| user.name.as_str());
        let rows = suggestions::suggestions(&query, others);
        self.offer = (!rows.is_empty()).then_some(Offer { range: query.range, rows, chosen: 0 });
    }

    fn insert(&mut self, range: Range<usize>, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let end = range.start + text.len();
        self.replace(Replacement { range, text, selection: end..end }, window, cx);
        // Not a text to suggest something for, even if it reads like one.
        self.previous_text = self.field.read(cx).text().to_string();
        self.offer = None;
    }

    fn accept(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Offer { range, mut rows, .. }) = self.offer.take() else { return };
        if row < rows.len() {
            self.insert(range, rows.swap_remove(row).text, window, cx);
        }
    }

    /// Chooses the next row, or the one before, round the ends.
    fn choose_row(&mut self, forward: bool, cx: &mut Context<Self>) {
        if let Some(Offer { rows, chosen, .. }) = &mut self.offer {
            let step = if forward { 1 } else { rows.len() - 1 };
            *chosen = (*chosen + step) % rows.len();
            cx.notify();
        }
    }

    fn close_offer(&mut self, cx: &mut Context<Self>) {
        if self.offer.take().is_some() {
            cx.notify();
        }
    }

    fn show_text(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let end = text.len();
        self.field.update(cx, |field, cx| {
            field.set_value(text, window, cx);
            field.set_selected_range(end..end, cx);
        });
        // The field reports only what the user changes.
        self.previous_text = self.field.read(cx).text().to_string();
        self.offer = None;
        self.changed(cx);
    }

    fn show_from_history(&mut self, text: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = text {
            self.show_text(text, window, cx);
        }
    }

    fn source_and_selection(&self, cx: &App) -> (String, Range<usize>) {
        let field = self.field.read(cx);
        (field.text().to_string(), field.selected_range())
    }

    /// Changes the text as the user would, so that Ctrl+Z takes it back.
    fn replace(&mut self, change: Replacement, window: &mut Window, cx: &mut Context<Self>) {
        let Replacement { range, text, selection } = change;
        self.field.update(cx, |field, cx| {
            if !(range.is_empty() && text.is_empty()) {
                field.set_selected_range(range, cx);
                field.replace(text, window, cx);
            }
            field.set_selected_range(selection, cx);
            field.focus(window, cx);
        });
        self.changed(cx);
    }

    fn run(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        if self.limits.html {
            let (source, selection) = self.source_and_selection(cx);
            self.replace(markdown_edit::apply(&source, &selection, command), window, cx);
        }
    }

    fn edit_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.limits.html {
            return;
        }
        let (source, selection) = self.source_and_selection(cx);
        let link = Link::at(&source, &selection);
        let message_box = cx.entity();
        ask_link_address(window, cx, &link.address.clone(), move |address, window, cx| {
            let change = link.clone().lead_to(address);
            message_box.update(cx, |message_box, cx| message_box.replace(change, window, cx));
        });
    }

    /// Adds images that were pasted or dropped.
    pub(crate) fn add_images(&mut self, sources: Vec<ImageSource>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.limits.html {
            cx.emit(MessageBoxEvent::ImageRefused);
            return;
        }
        let Some(room) = self.room_for_image(cx).checked_div(sources.len()) else { return };
        for source in sources {
            let message_box = cx.entity();
            prepare_image(window, cx, source, IMAGE_PROBLEM, room, move |bytes, _window, cx| {
                message_box.update(cx, |message_box, cx| message_box.attach(bytes, cx));
            });
        }
    }

    fn choose_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message_box = cx.entity();
        let room = {
            let message_box = message_box.clone();
            move |cx: &mut App| message_box.read(cx).room_for_image(cx)
        };
        pick_image(window, cx, IMAGE_PROBLEM, room, move |bytes, window, cx| {
            message_box.update(cx, |message_box, cx| {
                message_box.attach(bytes, cx);
                message_box.focus_handle(cx).focus(window, cx);
            });
        });
    }

    /// How many bytes one more image may have.
    fn room_for_image(&self, cx: &App) -> usize {
        let taken = self.html(Reading::Markdown, cx).map_or(0, |html| HtmlLength::of(&html).whole);
        image_bytes_for(room_for_image(self.limits).saturating_sub(taken))
    }

    fn attach(&mut self, bytes: Vec<u8>, cx: &mut Context<Self>) {
        let Some(checked) = check_image(&bytes) else {
            tracing::warn!("an image rumble wrote itself is not one it can read");
            return;
        };
        self.images.push(Image::new(bytes, checked));
        cx.emit(MessageBoxEvent::Changed);
        cx.notify();
    }

    fn attachments(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex().flex_wrap().gap_2().children(self.images.iter().enumerate().map(|(index, image)| {
            h_flex()
                .debug_selector(move || format!("message-image-{index}"))
                .gap_1()
                .items_start()
                .p_1()
                .border_1()
                .border_color(cx.theme().border)
                .rounded(cx.theme().radius)
                .child(img(image.source.clone()).h(px(64.)).max_w(px(160.)).object_fit(gpui::ObjectFit::Contain))
                .child(
                    Button::new(("remove-image", index))
                        .ghost()
                        .xsmall()
                        .icon(IconName::Close)
                        .tooltip("Remove image")
                        .on_click(cx.listener(move |message_box, _, window, cx| {
                            message_box.images.remove(index);
                            message_box.focus_handle(cx).focus(window, cx);
                            cx.emit(MessageBoxEvent::Changed);
                            cx.notify();
                        })),
                )
        }))
    }

    fn bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let (source, selection) = self.source_and_selection(cx);
        let button = |id: &'static str, icon: &'static str, name: &'static str, command: Command| {
            Button::new(id)
                .ghost()
                .small()
                .icon(Icon::empty().path(icon))
                .tooltip(name)
                .selected(source.len() <= MAX_STYLED_LENGTH && markdown_edit::is_active(&source, &selection, command))
                .on_click(cx.listener(move |message_box, _, window, cx| message_box.run(command, window, cx)))
        };
        h_flex()
            .debug_selector(|| "formatting-bar".to_string())
            .gap_0p5()
            .items_center()
            .child(button("bold", "icons/rumble/bold.svg", "Bold", Command::Bold))
            .child(button("italic", "icons/rumble/italic.svg", "Italic", Command::Italic))
            .child(button("strikethrough", "icons/rumble/strikethrough.svg", "Strikethrough", Command::Strikethrough))
            .child(button("code", "icons/rumble/code.svg", "Code", Command::Code))
            .child(
                Button::new("link")
                    .ghost()
                    .small()
                    .icon(Icon::empty().path("icons/rumble/link.svg"))
                    .tooltip("Link…")
                    .on_click(cx.listener(|message_box, _, window, cx| message_box.edit_link(window, cx))),
            )
            .child(super::toolbar_divider(cx))
            .child(button("list", "icons/rumble/list.svg", "List", Command::List))
            .child(button("quote", "icons/rumble/text-quote.svg", "Quote", Command::Quote))
    }

    fn toggle_bar(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.bar_shown = !self.bar_shown;
        if cx.has_global::<SettingsStore>() {
            cx.global_mut::<SettingsStore>().set_show_formatting_bar(self.bar_shown);
        }
        self.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// The suggestions, along the top edge of the field and over the messages.
    fn suggestion_list(&self, offer: &Offer, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus_handle(cx).is_focused(window);
        let count = offer.rows.len();
        let rows = offer.rows.iter().enumerate().map(|(index, row)| {
            let chosen = index == offer.chosen;
            h_flex()
                .id(("suggestion", index))
                .debug_selector(move || format!("suggestion-{index}"))
                .role(gpui::Role::ListBoxOption)
                .aria_label(row.name.map_or_else(|| row.text.clone(), |name| name.replace('_', " ")))
                .aria_selected(chosen)
                .aria_position_in_set(index + 1)
                .aria_size_of_set(count)
                // The field keeps the keyboard, so the row has to be named to screen readers.
                .when(chosen && focused, |el| el.aria_active_descendant())
                .gap_2()
                .px_2()
                .py_1()
                .rounded(cx.theme().radius)
                .when(chosen, |el| el.bg(cx.theme().accent).text_color(cx.theme().accent_foreground))
                .hover(|style| style.bg(cx.theme().accent))
                .when(row.name.is_some(), |el| el.child(div().w_6().flex_shrink_0().child(row.text.clone())))
                .child(div().min_w_0().truncate().child(row.name.map_or_else(|| row.text.clone(), str::to_string)))
                // On the press, and without its usual effect: the field would lose the focus and the list close.
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |message_box, _, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                        message_box.accept(index, window, cx);
                    }),
                )
        });
        let list = v_flex()
            .id("suggestions")
            .role(gpui::Role::ListBox)
            .aria_label("Suggestions")
            .occlude()
            .w(px(280.))
            .max_w_full()
            .p_1()
            .text_sm()
            .bg(cx.theme().popover)
            .text_color(cx.theme().popover_foreground)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .shadow_md()
            .children(rows);
        div().absolute().bottom_full().left_0().right_0().pb_1().child(deferred(list))
    }

    fn textarea(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message_box = cx.entity();
        div()
            .relative()
            .flex_1()
            .min_w_0()
            .children(self.offer.as_ref().map(|offer| self.suggestion_list(offer, window, cx)))
            // The keys of the list, before the field uses them.
            .capture_action(cx.listener(|message_box, _: &MoveUp, _window, cx| {
                if message_box.offer.is_some() {
                    cx.stop_propagation();
                    message_box.choose_row(false, cx);
                }
            }))
            .capture_action(cx.listener(|message_box, _: &MoveDown, _window, cx| {
                if message_box.offer.is_some() {
                    cx.stop_propagation();
                    message_box.choose_row(true, cx);
                }
            }))
            .capture_action(cx.listener(|message_box, _: &IndentInline, window, cx| {
                if let Some(row) = message_box.offer.as_ref().map(|offer| offer.chosen) {
                    cx.stop_propagation();
                    message_box.accept(row, window, cx);
                }
            }))
            .capture_action(cx.listener(|message_box, _: &Escape, _window, cx| {
                if let Some(offer) = message_box.offer.take() {
                    cx.stop_propagation();
                    message_box.declined = Some(offer.range.start);
                    cx.notify();
                }
            }))
            // Before the field, which would write a line break first.
            .capture_action(cx.listener(|message_box, action: &Enter, window, cx| {
                if !action.shift {
                    cx.stop_propagation();
                    if let Some(row) = message_box.offer.as_ref().filter(|_| !action.secondary).map(|offer| offer.chosen) {
                        message_box.accept(row, window, cx);
                        return;
                    }
                    cx.emit(MessageBoxEvent::Submitted(if action.secondary { Reading::Plain } else { Reading::Markdown }));
                }
            }))
            .child(Textarea::new(&self.field).on_paste(move |item, window, cx| {
                let Some(source) = ImageSource::from_clipboard(item) else { return false };
                message_box.update(cx, |message_box, cx| message_box.add_images(vec![source], window, cx));
                true
            }))
    }
}

impl Render for MessageBox {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let formats = self.limits.html;
        let drop_background = cx.theme().drop_target;
        v_flex()
            .key_context(CONTEXT)
            .on_action(cx.listener(|message_box, _: &InsertNewline, window, cx| {
                message_box.field.update(cx, |field, cx| field.insert("\n", window, cx));
            }))
            .on_action(cx.listener(|message_box, _: &ToggleBold, window, cx| message_box.run(Command::Bold, window, cx)))
            .on_action(cx.listener(|message_box, _: &ToggleItalic, window, cx| message_box.run(Command::Italic, window, cx)))
            .on_action(cx.listener(|message_box, _: &EditLink, window, cx| message_box.edit_link(window, cx)))
            .on_action(cx.listener(|message_box, _: &EarlierMessage, window, cx| {
                let current = message_box.field.read(cx).text().to_string();
                let text = message_box.history.earlier(&current);
                message_box.show_from_history(text, window, cx);
            }))
            .on_action(cx.listener(|message_box, _: &LaterMessage, window, cx| {
                let text = message_box.history.later();
                message_box.show_from_history(text, window, cx);
            }))
            .p_2()
            .gap_2()
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drop_background))
            .on_drop(cx.listener(|message_box, paths: &ExternalPaths, window, cx| {
                let files = paths.paths().iter().cloned().map(ImageSource::File).collect();
                message_box.add_images(files, window, cx);
            }))
            .when(self.has_images(), |el| el.child(self.attachments(cx)))
            .when(formats && self.bar_shown, |el| el.child(self.bar(cx)))
            .child(
                h_flex().gap_1().items_end().child(self.textarea(window, cx)).when(formats, |el| {
                    el.child(
                        Button::new("add-image")
                            .ghost()
                            .icon(Icon::empty().path("icons/rumble/image.svg"))
                            .tooltip("Image…")
                            .on_click(cx.listener(|message_box, _, window, cx| message_box.choose_image(window, cx))),
                    )
                    .child(
                        Button::new("formatting")
                            .ghost()
                            .icon(Icon::empty().path("icons/rumble/type.svg"))
                            .tooltip("Formatting")
                            .selected(self.bar_shown)
                            .on_click(cx.listener(|message_box, _, window, cx| message_box.toggle_bar(window, cx))),
                    )
                }),
            )
    }
}

/// Asks where a link leads, starting from `current`. `done` gets the address, or `None` to take the link away.
pub(crate) fn ask_link_address(window: &mut Window, cx: &mut App, current: &str, done: impl Fn(Option<&str>, &mut Window, &mut App) + 'static) {
    let removable = !current.is_empty();
    let title = if removable { "Edit link" } else { "Add link" };
    let address = cx.new(|cx| InputState::new(window, cx).placeholder("https://").default_value(SharedString::from(current.to_string())));
    let refused = cx.new(|_| false);
    let done = std::rc::Rc::new(done);
    let field = address.clone();
    window.open_alert_dialog(cx, move |alert, _window, cx| {
        let (done, address, refused) = (done.clone(), address.clone(), refused.clone());
        let problem = refused
            .read(cx)
            .then(|| div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child("Mumble can't open this address."));
        alert
            .title(title)
            .child(v_flex().gap_1().child(div().text_sm().child("Address")).child(Input::new(&address).aria_label("Address")).children(problem))
            .button_props(DialogButtonProps::default().ok_text("Save").show_cancel(true))
            .on_ok(move |_, window, cx| {
                let typed = address.read(cx).value();
                let link = link_address(&typed);
                // Nothing typed takes the link away.
                if link.is_none() && !(removable && typed.trim().is_empty()) {
                    refused.update(cx, |refused, _| *refused = true);
                    window.refresh();
                    return false;
                }
                done(link.as_deref(), window, cx);
                true
            })
    });
    field.update(cx, |field, cx| field.focus(window, cx));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sent_texts_come_back_and_so_does_the_one_being_written() {
        let mut history = History::default();
        assert_eq!(history.earlier("draft"), None);
        assert_eq!(history.later(), None);
        for text in ["a", "b", "b", " "] {
            history.push(text.into());
        }
        assert_eq!(history.earlier("draft").as_deref(), Some("b"));
        assert_eq!(history.earlier("b").as_deref(), Some("a"));
        assert_eq!(history.earlier("a").as_deref(), Some("a"), "nothing before the first");
        assert_eq!(history.later().as_deref(), Some("b"));
        assert_eq!(history.later().as_deref(), Some("draft"));
        assert_eq!(history.later(), None);
        for number in 0..HISTORY + 5 {
            history.push(number.to_string());
        }
        assert_eq!((history.sent.len(), history.sent.front().map(String::as_str)), (HISTORY, Some("5")));
    }
}
