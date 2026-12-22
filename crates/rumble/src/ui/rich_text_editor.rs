//! An editor for formatted text, on the text field of `gpui-component` (`planning/WP-R07-rich-text-editor.md`).
//!
//! "Display" shows the text as it will look, "Source" its HTML with a preview. The field knows only plain text: what it
//! reports goes into a [`RichTextBuffer`], and the buffer's formatting comes back as decorations. Undo is the buffer's,
//! because the field would bring back the text without its formatting.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    actions, div, img, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, FontStyle, FontWeight, HighlightStyle,
    Hsla, KeyBinding, SharedString, StrikethroughStyle, Subscription, UnderlineStyle, Window,
};
use gpui_component::button::{Button, ButtonVariants};
use gpui_component::color_picker::{ColorPicker, ColorPickerEvent, ColorPickerState};
use gpui_component::dialog::DialogButtonProps;
use gpui_component::input::{
    InlineToken, Input, InputContent, InputEditsEvent, InputEvent, InputState, Redo, TextDecoration, Textarea, TextareaState, Undo,
};
use gpui_component::tab::{Tab, TabBar};
use gpui_component::{h_flex, v_flex, ActiveTheme, Icon, Selectable, Sizable, Theme, WindowExt};

use crate::chat::model::{Image, Rgb};
use crate::chat::rich_text::{image_bytes_for, Edit, Fidelity, Format, HtmlLength, RichText, RichTextBuffer, Toggle, IMAGE_CHARACTER};
use crate::chat::sanitize::{check_image, link_address};
use crate::state::{ServerLimits, TooLong};
use crate::ui::chat::DocumentView;
use crate::ui::colors;
use crate::ui::pick_image::{pick_image, prepare_image, room_for_image, ImageSource};

const CONTEXT: &str = "RichTextEditor";
const IMAGE_PROBLEM: &str = "Unable to add the image";
/// The longest side of an image in the preview, in pixels.
const PREVIEW_IMAGE_SIZE: f32 = 240.0;

/// The colours offered first: one of each hue, dark enough for a light theme. Other themes show them lighter.
const READY_COLORS: [u32; 8] = [0xc62828, 0xd84315, 0x9e6a00, 0x2e7d32, 0x00796b, 0x1565c0, 0x6a1b9a, 0xad1457];

actions!(rich_text_editor, [ToggleBold, ToggleItalic, ToggleUnderline, EditLink]);

pub(crate) fn init(cx: &mut App) {
    // The original client's shortcuts.
    cx.bind_keys([
        KeyBinding::new("ctrl-b", ToggleBold, Some(CONTEXT)),
        KeyBinding::new("cmd-b", ToggleBold, Some(CONTEXT)),
        KeyBinding::new("ctrl-i", ToggleItalic, Some(CONTEXT)),
        KeyBinding::new("cmd-i", ToggleItalic, Some(CONTEXT)),
        KeyBinding::new("ctrl-u", ToggleUnderline, Some(CONTEXT)),
        KeyBinding::new("cmd-u", ToggleUnderline, Some(CONTEXT)),
        KeyBinding::new("ctrl-l", EditLink, Some(CONTEXT)),
        KeyBinding::new("cmd-l", EditLink, Some(CONTEXT)),
    ]);
}

/// What the owner of an editor hears from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RichTextEvent {
    Changed,
    /// Ctrl+Enter.
    Submitted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tabs {
    Display,
    Source,
}

struct Picture {
    image: Image,
    drawn: Arc<gpui::Image>,
}

/// The images of the text by the name of their token in the field. They stay for undo and paste until the editor closes.
type Pictures = Rc<RefCell<HashMap<SharedString, Picture>>>;

pub(crate) struct RichTextEditor {
    limits: ServerLimits,
    /// The text as it was given, and as "Display" read it: what is not changed is not written anew.
    original: String,
    original_content: RichText,
    tab: Tabs,
    display: Entity<TextareaState>,
    buffer: RichTextBuffer,
    pictures: Pictures,
    source: Entity<TextareaState>,
    /// The HTML that "Display" last read or wrote.
    shared_html: String,
    preview: Option<Entity<DocumentView>>,
    /// The text as HTML and what is too long in it, worked out once for each change: images make both slow.
    html: String,
    too_long: Option<TooLong>,
    color: Entity<ColorPickerState>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<RichTextEvent> for RichTextEditor {}

impl Focusable for RichTextEditor {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.field().focus_handle(cx)
    }
}

impl RichTextEditor {
    pub(crate) fn new(html: &str, limits: ServerLimits, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (mut content, mut fidelity) = RichText::from_html(html);
        if !limits.html {
            content = content.into_plain();
            fidelity = Fidelity::Complete;
        }
        let display = cx.new(|cx| TextareaState::new(window, cx).rows(10));
        let source = cx.new(|cx| TextareaState::new(window, cx).rows(10).default_value(html.to_string()));
        let color = cx.new(|cx| ColorPickerState::new(window, cx));
        let subscriptions = vec![
            cx.subscribe(&display, Self::on_display_edited),
            cx.subscribe(&display, Self::on_field_event),
            cx.subscribe(&source, Self::on_field_event),
            cx.subscribe(&source, |editor, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    editor.refresh_preview(cx);
                    editor.changed(cx);
                }
            }),
            // The cursor moves without a change of the text, and the toolbar shows the formatting at the cursor.
            cx.observe(&display, |_, _, cx| cx.notify()),
            cx.subscribe_in(&color, window, |editor, _, ColorPickerEvent::Change(color), _window, cx| {
                editor.format(cx, |buffer, selection| buffer.set_color(selection, color.map(rgb_of)));
            }),
            cx.observe_global::<Theme>(|editor, cx| editor.refresh_decorations(cx)),
        ];
        let mut editor = Self {
            limits,
            original: html.to_string(),
            original_content: content.clone(),
            tab: if fidelity == Fidelity::Complete { Tabs::Display } else { Tabs::Source },
            display,
            buffer: RichTextBuffer::new(content),
            pictures: Pictures::default(),
            source,
            shared_html: html.to_string(),
            preview: None,
            html: String::new(),
            too_long: None,
            color,
            _subscriptions: subscriptions,
        };
        editor.show_buffer(0..0, window, cx);
        editor.refresh_preview(cx);
        editor.changed(cx);
        editor
    }

    fn field(&self) -> &Entity<TextareaState> {
        match self.tab {
            Tabs::Display => &self.display,
            Tabs::Source => &self.source,
        }
    }

    /// The text as HTML; empty when there is nothing in it.
    pub(crate) fn html(&self) -> &str {
        &self.html
    }

    pub(crate) fn is_modified(&self) -> bool {
        self.html != self.original
    }

    /// The server's limit that the text exceeds.
    pub(crate) fn too_long(&self) -> Option<TooLong> {
        self.too_long
    }

    /// Has to follow every change of the text, of its formatting or of the tab.
    fn changed(&mut self, cx: &mut Context<Self>) {
        self.html = match self.tab {
            Tabs::Display if self.shared_html == self.original && *self.buffer.content() == self.original_content => self.original.clone(),
            Tabs::Display => self.buffer.content().to_html(),
            Tabs::Source => {
                let html = self.source.read(cx).value();
                if html.trim().is_empty() { String::new() } else { html.to_string() }
            }
        };
        let HtmlLength { whole, without_images } = HtmlLength::of(&self.html);
        self.too_long = self.limits.exceeded_by(whole, without_images);
        cx.emit(RichTextEvent::Changed);
        cx.notify();
    }

    fn selection(&self, cx: &App) -> Range<usize> {
        self.display.read(cx).selected_range()
    }

    fn on_field_event(&mut self, _field: Entity<TextareaState>, event: &InputEvent, cx: &mut Context<Self>) {
        if matches!(event, InputEvent::PressEnter { secondary: true, .. }) {
            cx.emit(RichTextEvent::Submitted);
        }
    }

    fn on_display_edited(&mut self, field: Entity<TextareaState>, event: &InputEditsEvent, cx: &mut Context<Self>) {
        let Some((_, text)) = event.edits().last() else { return };
        let edits = event
            .edits()
            .iter()
            .map(|(edit, after)| Edit {
                range: edit.start_byte..edit.old_end_byte,
                inserted: after.slice(edit.start_byte..edit.new_end_byte).to_string(),
            })
            .collect();
        self.buffer.follow(edits, &text.to_string());
        let field = field.read(cx);
        // A later change may be on its way already: then the tokens are not those of this text.
        if *field.text() == self.buffer.content().text() {
            let pictures = self.pictures.borrow();
            let images = field.tokens().iter().filter_map(|span| Some((span.range(), pictures.get(span.token().id())?.image.clone())));
            self.buffer.restore_images(images.collect::<Vec<_>>());
        }
        self.refresh_decorations(cx);
        self.changed(cx);
    }

    /// Changes the formatting of what is selected, or of what is written next.
    fn format(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut RichTextBuffer, &Range<usize>)) {
        if !self.limits.html || self.tab != Tabs::Display {
            return;
        }
        let selection = self.selection(cx);
        change(&mut self.buffer, &selection);
        self.refresh_decorations(cx);
        self.changed(cx);
    }

    fn toggle(&mut self, toggle: Toggle, window: &mut Window, cx: &mut Context<Self>) {
        self.format(cx, |buffer, selection| buffer.toggle(selection, toggle));
        self.display.update(cx, |field, cx| field.focus(window, cx));
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.selection(cx);
        if let Some(selection) = self.buffer.undo(selection) {
            self.after_buffer_change(selection, window, cx);
        }
    }

    fn redo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let selection = self.selection(cx);
        if let Some(selection) = self.buffer.redo(selection) {
            self.after_buffer_change(selection, window, cx);
        }
    }

    fn after_buffer_change(&mut self, selection: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        self.show_buffer(selection, window, cx);
        self.display.update(cx, |field, cx| field.focus(window, cx));
        self.changed(cx);
    }

    /// Puts the buffer's text and images in the field.
    fn show_buffer(&mut self, selection: Range<usize>, window: &mut Window, cx: &mut Context<Self>) {
        let content = self.buffer.content();
        let mut shown = InputContent::new(content.text().to_string());
        let mut pictures = self.pictures.borrow_mut();
        for span in content.spans() {
            let Some(image) = &span.attributes.image else { continue };
            let known = pictures.iter().find(|(_, picture)| Arc::ptr_eq(&picture.image.bytes, &image.bytes)).map(|(id, _)| id.clone());
            let id = known.unwrap_or_else(|| {
                let id = SharedString::from(format!("image-{}", pictures.len()));
                let drawn = Arc::new(gpui::Image::from_bytes(image.mime.into(), image.bytes.to_vec()));
                pictures.insert(id.clone(), Picture { image: image.clone(), drawn });
                id
            });
            for start in span.range.clone().step_by(IMAGE_CHARACTER.len_utf8()) {
                let token = InlineToken::new(id.clone(), IMAGE_CHARACTER.to_string()).with_label("Image");
                match shown.clone().with_token(start..start + IMAGE_CHARACTER.len_utf8(), token) {
                    Ok(with_token) => shown = with_token,
                    Err(e) => tracing::warn!("unable to show an image in the text: {e:?}"),
                }
            }
        }
        drop(pictures);
        self.display.update(cx, |field, cx| {
            field.set_value(shown, window, cx);
            field.set_selected_range(selection, cx);
        });
        self.refresh_decorations(cx);
    }

    fn refresh_decorations(&mut self, cx: &mut Context<Self>) {
        let background = cx.theme().background;
        let link = colors::readable_on(cx.theme().link, background, colors::TEXT);
        let decorations = self
            .buffer
            .content()
            .spans()
            .iter()
            .map(|span| TextDecoration::new(span.range.clone(), highlight(&span.attributes.format, background, link)))
            .collect();
        self.display.update(cx, |field, cx| field.set_decorations(decorations, cx));
        cx.notify();
    }

    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let html = self.source.read(cx).value();
        self.preview = (!html.trim().is_empty()).then(|| cx.new(|cx| DocumentView::new(&html, PREVIEW_IMAGE_SIZE, cx)));
        cx.notify();
    }

    fn open_tab(&mut self, tab: Tabs, window: &mut Window, cx: &mut Context<Self>) {
        if tab == self.tab {
            return;
        }
        match tab {
            Tabs::Source => {
                self.shared_html = self.html.clone();
                let html = self.shared_html.clone();
                self.source.update(cx, |field, cx| field.set_value(html, window, cx));
                self.refresh_preview(cx);
                self.finish_opening(tab, window, cx);
            }
            Tabs::Display => {
                let html = self.source.read(cx).value().to_string();
                // Nothing written in the source: "Display" goes on where it was, with its undo.
                if html == self.shared_html && !self.never_displayed() {
                    return self.finish_opening(tab, window, cx);
                }
                let (content, fidelity) = RichText::from_html(&html);
                if fidelity == Fidelity::Complete {
                    self.display_content(content, html, window, cx);
                } else {
                    let editor = cx.entity();
                    window.open_alert_dialog(cx, move |alert, _window, _cx| {
                        let (editor, content, html) = (editor.clone(), content.clone(), html.clone());
                        alert
                            .title("Lose some of the formatting?")
                            .description("Headings, lists, tables and other formatting that \u{201c}Display\u{201d} can't edit become plain text.")
                            .button_props(DialogButtonProps::default().ok_text("Open Display").show_cancel(true))
                            .on_ok(move |_, window, cx| {
                                editor.update(cx, |editor, cx| editor.display_content(content.clone(), html.clone(), window, cx));
                                true
                            })
                    });
                }
            }
        }
    }

    /// Whether the text was given in a form that only "Source" can show.
    fn never_displayed(&self) -> bool {
        self.shared_html == self.original && RichText::from_html(&self.original).1 == Fidelity::Partial
    }

    fn display_content(&mut self, content: RichText, html: String, window: &mut Window, cx: &mut Context<Self>) {
        self.shared_html = html;
        self.original_content = content.clone();
        self.buffer = RichTextBuffer::new(content);
        self.show_buffer(0..0, window, cx);
        self.finish_opening(Tabs::Display, window, cx);
    }

    fn finish_opening(&mut self, tab: Tabs, window: &mut Window, cx: &mut Context<Self>) {
        self.tab = tab;
        self.field().clone().update(cx, |field, cx| field.focus(window, cx));
        self.changed(cx);
    }

    fn edit_link(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.limits.html || self.tab != Tabs::Display {
            return;
        }
        let range = self.buffer.link_range(&self.selection(cx));
        let current = self.buffer.format(&range).link;
        let title = if current.is_some() { "Edit link" } else { "Add link" };
        let removable = current.is_some();
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("https://").default_value(current.map(|link| link.to_string()).unwrap_or_default()));
        let refused = cx.new(|_| false);
        let editor = cx.entity();
        let field = address.clone();
        window.open_alert_dialog(cx, move |alert, _window, cx| {
            let (editor, range, address, refused) = (editor.clone(), range.clone(), address.clone(), refused.clone());
            let problem = refused.read(cx).then(|| {
                div().text_sm().text_color(colors::status_text(cx.theme().danger, cx)).child("Mumble can't open this address.")
            });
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
                    editor.update(cx, |editor, cx| {
                        let selection = editor.buffer.set_link(&range, link.as_deref());
                        editor.after_buffer_change(selection, window, cx);
                    });
                    true
                })
        });
        field.update(cx, |field, cx| field.focus(window, cx));
    }

    fn add_image(&mut self, source: Option<ImageSource>, window: &mut Window, cx: &mut Context<Self>) {
        let editor = cx.entity();
        let done = {
            let editor = editor.clone();
            move |bytes: Vec<u8>, window: &mut Window, cx: &mut App| editor.update(cx, |editor, cx| editor.insert_image(bytes, window, cx))
        };
        match source {
            Some(source) => {
                let room = self.room_for_image();
                prepare_image(window, cx, source, IMAGE_PROBLEM, room, done);
            }
            None => pick_image(window, cx, IMAGE_PROBLEM, move |cx| editor.read(cx).room_for_image(), done),
        }
    }

    /// How many bytes one more image may have.
    fn room_for_image(&self) -> usize {
        image_bytes_for(room_for_image(self.limits).saturating_sub(HtmlLength::of(&self.html).whole))
    }

    fn insert_image(&mut self, bytes: Vec<u8>, window: &mut Window, cx: &mut Context<Self>) {
        let Some((mime, width, height)) = check_image(&bytes) else {
            tracing::warn!("an image rumble wrote itself is not one it can read");
            return;
        };
        let image = Image { mime, bytes: bytes.into(), width, height, link: None };
        let selection = self.buffer.insert_image(&self.selection(cx), image);
        self.after_buffer_change(selection, window, cx);
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let format = self.buffer.format(&self.selection(cx));
        let icon = |path: &'static str| Icon::empty().path(path);
        let toggle = |id: &'static str, path: &'static str, name: &'static str, toggle: Toggle| {
            Button::new(id)
                .ghost()
                .small()
                .icon(icon(path))
                .tooltip(name)
                .selected(format.has(toggle))
                .on_click(cx.listener(move |editor, _, window, cx| editor.toggle(toggle, window, cx)))
        };
        let toggles = [
            toggle("bold", "icons/rumble/bold.svg", "Bold", Toggle::Bold),
            toggle("italic", "icons/rumble/italic.svg", "Italic", Toggle::Italic),
            toggle("underline", "icons/rumble/underline.svg", "Underline", Toggle::Underline),
            toggle("strikethrough", "icons/rumble/strikethrough.svg", "Strikethrough", Toggle::Strikethrough),
        ];
        h_flex()
            .gap_0p5()
            .items_center()
            .children(toggles)
            .child(
                ColorPicker::new(&self.color)
                    .small()
                    .icon(icon("icons/rumble/baseline.svg"))
                    .accessibility_label("Text color")
                    .featured_colors(READY_COLORS.iter().map(|color| gpui::rgb(*color).into()).collect()),
            )
            .child(super::toolbar_divider(cx))
            .child(
                Button::new("link")
                    .ghost()
                    .small()
                    .icon(icon("icons/rumble/link.svg"))
                    .tooltip("Link…")
                    .selected(format.link.is_some())
                    .on_click(cx.listener(|editor, _, window, cx| editor.edit_link(window, cx))),
            )
            .child(
                Button::new("image")
                    .ghost()
                    .small()
                    .icon(icon("icons/rumble/image.svg"))
                    .tooltip("Image…")
                    .on_click(cx.listener(|editor, _, window, cx| editor.add_image(None, window, cx))),
            )
            .child(super::toolbar_divider(cx))
            .child(
                Button::new("clear-formatting")
                    .ghost()
                    .small()
                    .icon(icon("icons/rumble/remove-formatting.svg"))
                    .tooltip("Clear formatting")
                    .on_click(cx.listener(|editor, _, window, cx| {
                        editor.format(cx, RichTextBuffer::clear_format);
                        editor.display.update(cx, |field, cx| field.focus(window, cx));
                    })),
            )
    }

    fn display_field(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let pictures = self.pictures.clone();
        let editor = cx.entity();
        let accepts_images = self.limits.html;
        Textarea::new(&self.display)
            .token(move |token, _window, _cx| {
                let picture = pictures.borrow().get(token.token().id()).map(|picture| img(picture.drawn.clone()).h(token.line_height()));
                div().rounded(px(2.)).when(token.is_selected(), |el| el.opacity(0.6)).children(picture)
            })
            .on_paste(move |item, window, cx| {
                let Some(source) = ImageSource::from_clipboard(item).filter(|_| accepts_images) else { return false };
                editor.update(cx, |editor, cx| editor.add_image(Some(source), window, cx));
                true
            })
    }

    fn source_and_preview(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex().gap_2().child(Textarea::new(&self.source)).children(self.preview.clone().map(|preview| {
            v_flex().gap_1().child(div().text_sm().text_color(cx.theme().muted_foreground).child("Preview")).child(
                div().id("preview").max_h(px(200.)).overflow_y_scroll().p_2().border_1().border_color(cx.theme().border).rounded(cx.theme().radius).child(preview),
            )
        }))
    }
}

impl Render for RichTextEditor {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tabs = self.limits.html.then(|| {
            TabBar::new("rich-text-tabs")
                .segmented()
                .small()
                .selected_index(if self.tab == Tabs::Display { 0 } else { 1 })
                .on_click(cx.listener(|editor, index: &usize, window, cx| {
                    editor.open_tab(if *index == 0 { Tabs::Display } else { Tabs::Source }, window, cx);
                }))
                .child(Tab::new().label("Display"))
                .child(Tab::new().label("Source"))
        });
        let toolbar = (self.limits.html && self.tab == Tabs::Display).then(|| self.toolbar(cx));
        let text = match self.tab {
            Tabs::Display => self.display_field(cx).into_any_element(),
            Tabs::Source => self.source_and_preview(cx).into_any_element(),
        };
        v_flex()
            .key_context(CONTEXT)
            .on_action(cx.listener(|editor, _: &ToggleBold, window, cx| editor.toggle(Toggle::Bold, window, cx)))
            .on_action(cx.listener(|editor, _: &ToggleItalic, window, cx| editor.toggle(Toggle::Italic, window, cx)))
            .on_action(cx.listener(|editor, _: &ToggleUnderline, window, cx| editor.toggle(Toggle::Underline, window, cx)))
            .on_action(cx.listener(|editor, _: &EditLink, window, cx| editor.edit_link(window, cx)))
            // Before the field sees them; "Source" keeps the field's own undo.
            .capture_action(cx.listener(|editor, _: &Undo, window, cx| {
                if editor.tab == Tabs::Display {
                    cx.stop_propagation();
                    editor.undo(window, cx);
                }
            }))
            .capture_action(cx.listener(|editor, _: &Redo, window, cx| {
                if editor.tab == Tabs::Display {
                    cx.stop_propagation();
                    editor.redo(window, cx);
                }
            }))
            .gap_2()
            .when(tabs.is_some(), |el| el.child(h_flex().justify_between().items_center().min_h_8().children(toolbar.map(IntoElement::into_any_element).or_else(|| Some(div().into_any_element()))).children(tabs)))
            .child(text)
    }
}

fn rgb_of(color: Hsla) -> Rgb {
    let color = color.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Rgb { r: channel(color.r), g: channel(color.g), b: channel(color.b) }
}

fn highlight(format: &Format, background: Hsla, link: Hsla) -> HighlightStyle {
    let line = UnderlineStyle { thickness: px(1.), ..Default::default() };
    HighlightStyle {
        color: if format.link.is_some() { Some(link) } else { format.color.map(|color| colors::chosen_text(color, background)) },
        font_weight: format.bold.then_some(FontWeight::BOLD),
        font_style: format.italic.then_some(FontStyle::Italic),
        underline: (format.underline || format.link.is_some()).then_some(line),
        strikethrough: format.strikethrough.then_some(StrikethroughStyle { thickness: px(1.), color: None }),
        ..Default::default()
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, VisualTestContext};

    use super::*;

    struct Host(Entity<RichTextEditor>);

    impl Render for Host {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(self.0.clone())
        }
    }

    fn open<'a>(cx: &'a mut TestAppContext, html: &str, limits: ServerLimits) -> (Entity<RichTextEditor>, &'a mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            init(cx);
        });
        let html = html.to_string();
        let mut editor = None;
        let (_root, cx) = cx.add_window_view(|window, cx| {
            let created = cx.new(|cx| RichTextEditor::new(&html, limits, window, cx));
            created.focus_handle(cx).focus(window, cx);
            editor = Some(created.clone());
            let host = cx.new(|_| Host(created));
            gpui_component::Root::new(host, window, cx)
        });
        cx.run_until_parked();
        (editor.expect("created above"), cx)
    }

    fn html(editor: &Entity<RichTextEditor>, cx: &mut VisualTestContext) -> String {
        editor.read_with(cx, |editor, _| editor.html().to_string())
    }

    fn select(editor: &Entity<RichTextEditor>, range: Range<usize>, cx: &mut VisualTestContext) {
        editor.update(cx, |editor, cx| editor.display.update(cx, |field, cx| field.set_selected_range(range, cx)));
        cx.run_until_parked();
    }

    #[gpui::test]
    fn typing_formatting_and_undo_go_through_the_field(cx: &mut TestAppContext) {
        let (editor, cx) = open(cx, "", ServerLimits::default());
        assert!(!editor.read_with(cx, |editor, _| editor.is_modified()));
        cx.simulate_input("one ");
        cx.simulate_keystrokes("ctrl-b");
        cx.simulate_input("two");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "one <b>two</b>");
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "one ");
        cx.simulate_keystrokes("ctrl-y");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "one <b>two</b>");
        assert_eq!(editor.read_with(cx, |editor, cx| editor.display.read(cx).value()), "one two");
    }

    #[gpui::test]
    fn an_unchanged_text_stays_as_it_was_written(cx: &mut TestAppContext) {
        let written = "<p><STRONG>a</STRONG></p>";
        let (editor, cx) = open(cx, written, ServerLimits::default());
        assert_eq!(editor.read_with(cx, |editor, _| editor.tab), Tabs::Display);
        assert_eq!(html(&editor, cx), written);
        for tab in [Tabs::Source, Tabs::Display] {
            editor.update_in(cx, |editor, window, cx| editor.open_tab(tab, window, cx));
            cx.run_until_parked();
            assert_eq!(html(&editor, cx), written);
        }
        select(&editor, 1..1, cx);
        cx.simulate_input("b");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "<b>ab</b>");
    }

    #[gpui::test]
    fn what_display_cannot_edit_opens_in_source_and_asks(cx: &mut TestAppContext) {
        let written = "<h1>Title</h1>text";
        let (editor, cx) = open(cx, written, ServerLimits::default());
        assert_eq!(editor.read_with(cx, |editor, _| editor.tab), Tabs::Source);
        editor.update_in(cx, |editor, window, cx| editor.open_tab(Tabs::Display, window, cx));
        cx.run_until_parked();
        assert!(cx.update(|window, cx| window.has_active_dialog(cx)));
        assert_eq!(editor.read_with(cx, |editor, _| editor.tab), Tabs::Source, "nothing is lost before the answer");
        assert_eq!(html(&editor, cx), written);
    }

    #[gpui::test]
    fn an_image_is_put_in_the_text_and_survives_undo(cx: &mut TestAppContext) {
        let (editor, cx) = open(cx, "ab", ServerLimits::default());
        select(&editor, 1..1, cx);
        let png = crate::state::avatar_test_support::png(4, 4);
        editor.update_in(cx, |editor, window, cx| editor.insert_image(png, window, cx));
        cx.run_until_parked();
        let with_image = html(&editor, cx);
        assert!(with_image.starts_with("a<img src=\"data:image/png;base64,") && with_image.ends_with('b'), "{with_image}");
        cx.simulate_keystrokes("backspace");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "ab");
        cx.simulate_keystrokes("ctrl-z");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), with_image);
    }

    #[gpui::test]
    fn without_formatting_on_the_server_the_text_is_plain(cx: &mut TestAppContext) {
        let limits = ServerLimits { html: false, text: Some(5), ..Default::default() };
        let (editor, cx) = open(cx, "", limits);
        cx.simulate_keystrokes("ctrl-b");
        cx.simulate_input("abcde");
        cx.run_until_parked();
        assert_eq!(html(&editor, cx), "abcde");
        assert_eq!(editor.read_with(cx, |editor, _| editor.too_long()), None);
        cx.simulate_input("f");
        cx.run_until_parked();
        assert_eq!(editor.read_with(cx, |editor, _| editor.too_long()), Some(TooLong::Text { length: 6, limit: 5 }));
    }
}
