//! Text with formatting that can be edited: the part of the comment editor that knows nothing of the interface.
//!
//! [`RichText`] is the text with its formatting and images, read from and written to the HTML that Mumble uses.
//! [`RichTextBuffer`] follows what the user does to it and undoes it. The text field remembers only plain text, so undo
//! lives here, where text, formatting and images go back together.

use std::ops::Range;
use std::sync::Arc;

use base64::Engine as _;

use super::escape::html_escape;
use super::model::{Block, Document, Image, ImageMime, Inline, List, Rgb, TextRun};
use super::sanitize::{keeps_everything, sanitize};

/// Stands for an image in the text. Whoever draws the text puts the image in its place.
pub(crate) const IMAGE_CHARACTER: char = '\u{fffc}';

/// How many steps can be undone. A step holds the whole text, which is a few kilobytes.
const MAX_UNDO_STEPS: usize = 200;

/// How a piece of text looks and where it leads.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Format {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub color: Option<Rgb>,
    pub link: Option<Arc<str>>,
}

/// A part of [`Format`] that is either on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Toggle {
    Bold,
    Italic,
    Underline,
    Strikethrough,
}

impl Format {
    pub fn has(&self, toggle: Toggle) -> bool {
        match toggle {
            Toggle::Bold => self.bold,
            Toggle::Italic => self.italic,
            Toggle::Underline => self.underline,
            Toggle::Strikethrough => self.strikethrough,
        }
    }

    fn set(&mut self, toggle: Toggle, on: bool) {
        match toggle {
            Toggle::Bold => self.bold = on,
            Toggle::Italic => self.italic = on,
            Toggle::Underline => self.underline = on,
            Toggle::Strikethrough => self.strikethrough = on,
        }
    }
}

/// What applies to a range of the text.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct Attributes {
    pub format: Format,
    /// The image an [`IMAGE_CHARACTER`] stands for.
    pub image: Option<Image>,
}

impl Attributes {
    fn is_plain(&self) -> bool {
        self.image.is_none() && self.format == Format::default()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Span {
    /// In bytes of the text.
    pub range: Range<usize>,
    pub attributes: Attributes,
}

/// A text with its formatting and images.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct RichText {
    text: String,
    /// In order, apart from each other, and only where there is something else than plain text.
    spans: Vec<Span>,
}

impl RichText {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn spans(&self) -> &[Span] {
        &self.spans
    }

    /// Reads `html`, and says whether writing it again would keep everything in it.
    pub fn from_html(html: &str) -> (Self, Fidelity) {
        let mut rich = Self::default();
        let mut fidelity = if keeps_everything(html) { Fidelity::Complete } else { Fidelity::Partial };
        let Document(blocks) = sanitize(html);
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 {
                rich.push("\n", Attributes::default());
            }
            match block {
                Block::Paragraph(inlines) => rich.push_inlines(inlines),
                Block::Header(_, inlines) | Block::Blockquote(inlines) => {
                    fidelity = Fidelity::Partial;
                    rich.push_inlines(inlines);
                }
                Block::CodeBlock(code) => {
                    fidelity = Fidelity::Partial;
                    rich.push(code, Attributes::default());
                }
                Block::List(list) => {
                    fidelity = Fidelity::Partial;
                    rich.push_list(list, 0);
                }
            }
        }
        rich.normalize();
        (rich, fidelity)
    }

    /// The text alone, for a server that takes nothing else.
    pub fn into_plain(self) -> Self {
        Self { text: self.text.replace(IMAGE_CHARACTER, ""), spans: Vec::new() }
    }

    /// Adds `text` at the end. [`Self::normalize`] has to follow the last one.
    fn push(&mut self, text: &str, attributes: Attributes) {
        let start = self.text.len();
        self.text.push_str(text);
        if !text.is_empty() {
            self.spans.push(Span { range: start..self.text.len(), attributes });
        }
    }

    fn push_inlines(&mut self, inlines: &[Inline]) {
        let format = |run: &TextRun, link: Option<&str>| Attributes {
            format: Format {
                bold: run.bold,
                italic: run.italic,
                underline: run.underline,
                strikethrough: run.strikethrough,
                color: run.color,
                link: link.map(Arc::from),
            },
            image: None,
        };
        for inline in inlines {
            match inline {
                Inline::Text(run) => self.push(&run.text, format(run, None)),
                Inline::Link { href, runs } => runs.iter().for_each(|run| self.push(&run.text, format(run, Some(href)))),
                Inline::Break => self.push("\n", Attributes::default()),
                Inline::Image(image) => {
                    let link = image.link.as_deref().map(Arc::from);
                    let image = Image { link: None, ..image.clone() };
                    let attributes = Attributes { format: Format { link, ..Default::default() }, image: Some(image) };
                    self.push(IMAGE_CHARACTER.encode_utf8(&mut [0; 4]), attributes);
                }
            }
        }
    }

    fn push_list(&mut self, list: &List, depth: usize) {
        for (index, item) in list.items.iter().enumerate() {
            if index > 0 {
                self.push("\n", Attributes::default());
            }
            self.push(&format!("{}{} ", "  ".repeat(depth), list.marker(index, "-")), Attributes::default());
            self.push_inlines(&item.inlines);
            if let Some(sublist) = &item.sublist {
                self.push("\n", Attributes::default());
                self.push_list(sublist, depth + 1);
            }
        }
    }

    /// The text as HTML that the official client and server read too, which means well-formed XML. Empty when there is
    /// nothing to see.
    pub fn to_html(&self) -> String {
        let has_image = self.spans.iter().any(|span| span.attributes.image.is_some());
        if self.text.trim().is_empty() && !has_image {
            return String::new();
        }
        let mut html = String::new();
        // HTML shows several spaces as one, and none at the start of a line, unless they are written as fixed spaces.
        let mut after_space = true;
        for Span { range, attributes } in self.segments(0..self.text.len()) {
            for (index, line) in self.text[range].split('\n').enumerate() {
                if index > 0 {
                    html.push_str("<br/>");
                    after_space = true;
                }
                let content = match &attributes.image {
                    Some(image) => {
                        after_space = false;
                        image_html(image).repeat(line.chars().count())
                    }
                    None => html_escape(&with_fixed_spaces(line, &mut after_space)),
                };
                if !content.is_empty() {
                    push_formatted(&mut html, &content, &attributes.format);
                }
            }
        }
        html
    }

    /// The formatting everywhere in `range`, plain stretches included.
    fn segments(&self, range: Range<usize>) -> Vec<Span> {
        let mut segments = Vec::new();
        let mut at = range.start;
        for span in &self.spans {
            let covered = span.range.start.max(range.start)..span.range.end.min(range.end);
            if covered.is_empty() {
                continue;
            }
            if at < covered.start {
                segments.push(Span { range: at..covered.start, attributes: Attributes::default() });
            }
            at = covered.end;
            segments.push(Span { range: covered, attributes: span.attributes.clone() });
        }
        if at < range.end {
            segments.push(Span { range: at..range.end, attributes: Attributes::default() });
        }
        segments
    }

    /// The text without `range` and with `inserted` in its place.
    fn replace(&mut self, range: Range<usize>, inserted: &str, attributes: Attributes) {
        let end = range.start + inserted.len();
        let mut spans = self.segments(0..range.start);
        spans.push(Span { range: range.start..end, attributes });
        spans.extend(self.segments(range.end..self.text.len()).into_iter().map(|span| Span {
            range: span.range.start - range.end + end..span.range.end - range.end + end,
            ..span
        }));
        self.text.replace_range(range, inserted);
        self.spans = spans;
        self.normalize();
    }

    /// Changes the attributes of everything in `range`.
    fn change(&mut self, range: Range<usize>, change: impl Fn(&mut Attributes)) {
        let mut spans = self.segments(0..range.start);
        spans.extend(self.segments(range.clone()).into_iter().map(|mut span| {
            change(&mut span.attributes);
            span
        }));
        spans.extend(self.segments(range.end..self.text.len()));
        self.spans = spans;
        self.normalize();
    }

    fn normalize(&mut self) {
        let mut spans: Vec<Span> = Vec::with_capacity(self.spans.len());
        for span in std::mem::take(&mut self.spans) {
            if span.range.is_empty() || span.attributes.is_plain() {
                continue;
            }
            match spans.last_mut() {
                // Two images side by side stay two.
                Some(last)
                    if last.range.end == span.range.start
                        && last.attributes.image.is_none()
                        && last.attributes == span.attributes =>
                {
                    last.range.end = span.range.end;
                }
                _ => spans.push(span),
            }
        }
        self.spans = spans;
    }

    /// The formatting of the character before `at`, or after it at the start of the text.
    fn format_beside(&self, at: usize) -> Format {
        let before = self.text[..at].chars().next_back().map(|c| at - c.len_utf8()..at);
        let after = self.text[at..].chars().next().map(|c| at..at + c.len_utf8());
        let attributes = |range: Range<usize>| self.segments(range).into_iter().next().map(|span| span.attributes).unwrap_or_default();
        let next = after.clone().map(attributes).unwrap_or_default();
        let at_start = before.is_none();
        let Attributes { mut format, image } = before.or(after).map(attributes).unwrap_or_default();
        // Writing beside a link does not make it longer; writing inside it does.
        if at_start || image.is_some() || next.format.link != format.link {
            format.link = None;
        }
        format
    }
}

/// Whether an editor of [`RichText`] shows all there is in an HTML text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Fidelity {
    Complete,
    /// Something, such as a heading, a list or a table, would be lost by writing it again.
    Partial,
}

fn with_fixed_spaces(line: &str, after_space: &mut bool) -> String {
    let mut out = String::with_capacity(line.len());
    for c in line.chars() {
        match c {
            ' ' if !*after_space => {
                *after_space = true;
                out.push(' ');
            }
            ' ' => {
                *after_space = false;
                out.push('\u{a0}');
            }
            '\t' => {
                *after_space = false;
                out.push_str(&"\u{a0}".repeat(4));
            }
            // XML, which the server reads, has no place for control characters; an image character without its image is nothing.
            IMAGE_CHARACTER => {}
            c if c.is_control() => {}
            c => {
                *after_space = false;
                out.push(c);
            }
        }
    }
    out
}

fn push_formatted(html: &mut String, content: &str, format: &Format) {
    let mut closing = Vec::new();
    let mut open = |html: &mut String, tag: &str, attributes: &str| {
        html.push_str(&format!("<{tag}{attributes}>"));
        closing.push(format!("</{tag}>"));
    };
    if let Some(link) = &format.link {
        open(html, "a", &format!(" href=\"{}\"", html_escape(link)));
    }
    if let Some(Rgb { r, g, b }) = format.color {
        open(html, "span", &format!(" style=\"color:#{r:02x}{g:02x}{b:02x}\""));
    }
    for (on, tag) in [(format.bold, "b"), (format.italic, "i"), (format.underline, "u"), (format.strikethrough, "s")] {
        if on {
            open(html, tag, "");
        }
    }
    html.push_str(content);
    closing.iter().rev().for_each(|tag| html.push_str(tag));
}

pub(crate) fn image_html(image: &Image) -> String {
    let mime = match image.mime {
        ImageMime::Png => "png",
        ImageMime::Jpeg => "jpeg",
        ImageMime::Gif => "gif",
        ImageMime::Webp => "webp",
        ImageMime::Bmp => "bmp",
    };
    // The official client writes the characters that have a meaning in an address in this form.
    let data = base64::engine::general_purpose::STANDARD.encode(&image.bytes);
    let data = data.replace('+', "%2B").replace('/', "%2F").replace('=', "%3D");
    format!("<img src=\"data:image/{mime};base64,{data}\"/>")
}

/// How many bytes an image may have so that it takes at most `room` characters of HTML.
pub(crate) fn image_bytes_for(room: usize) -> usize {
    // Three bytes become four characters, and two characters in 64 take two more places each.
    const TAG: usize = 64;
    room.saturating_sub(TAG) * 2 / 3
}

/// How long the server takes `html` to be: in UTF-16 units, whole and without the data of its images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct HtmlLength {
    pub whole: usize,
    pub without_images: usize,
}

impl HtmlLength {
    pub fn of(html: &str) -> Self {
        let length = |text: &str| text.encode_utf16().count();
        let whole = length(html);
        let mut images = 0;
        let mut rest = html;
        while let Some(start) = rest.find("<img") {
            let tag = &rest[start..];
            let tag = &tag[..tag.find('>').map_or(tag.len(), |end| end + 1)];
            images += image_source(tag).map_or(0, length);
            rest = &rest[start + tag.len()..];
        }
        Self { whole, without_images: whole - images }
    }
}

/// The `src` attribute of an `<img>` tag, name and quotes included.
fn image_source(tag: &str) -> Option<&str> {
    let start = tag.find(" src=")?;
    let value = &tag[start + " src=".len()..];
    let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''))?;
    let end = value[1..].find(quote)?;
    Some(&tag[start..start + " src=".len() + end + 2])
}

/// One change made in the text field: `inserted` took the place of `range`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Edit {
    pub range: Range<usize>,
    pub inserted: String,
}

#[derive(Debug, Clone)]
struct Step {
    content: RichText,
    selection: Range<usize>,
}

/// What the next change must continue to be undone together with the last one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Group {
    Typing { end: usize, after_space: bool },
    Deleting { at: usize },
    /// Dragging in the colour picker chooses many colours one after the other.
    Coloring { start: usize, end: usize },
}

/// A [`RichText`] being edited, with undo and redo.
///
/// Ranges are in bytes of the text and must not split a character; the text field gives only such ranges.
#[derive(Debug, Default)]
pub(crate) struct RichTextBuffer {
    content: RichText,
    /// Chosen with nothing selected: for what is written next at this place.
    pending: Option<(usize, Format)>,
    undo: Vec<Step>,
    redo: Vec<Step>,
    group: Option<Group>,
}

impl RichTextBuffer {
    pub fn new(content: RichText) -> Self {
        Self { content, ..Default::default() }
    }

    pub fn content(&self) -> &RichText {
        &self.content
    }

    /// The formatting to show as active for `selection`: what all of it has in common, or what would be written next.
    pub fn format(&self, selection: &Range<usize>) -> Format {
        if selection.is_empty() {
            return match &self.pending {
                Some((at, format)) if *at == selection.start => format.clone(),
                _ => self.content.format_beside(selection.start),
            };
        }
        let text = &self.content.text;
        self.content
            .segments(selection.clone())
            .into_iter()
            // The end of a line has no look of its own.
            .filter(|span| text[span.range.clone()].chars().any(|c| c != '\n'))
            .map(|span| span.attributes.format)
            .reduce(|all, format| Format {
                bold: all.bold && format.bold,
                italic: all.italic && format.italic,
                underline: all.underline && format.underline,
                strikethrough: all.strikethrough && format.strikethrough,
                color: all.color.filter(|color| format.color == Some(*color)),
                link: all.link.filter(|link| format.link.as_ref() == Some(link)),
            })
            .unwrap_or_default()
    }

    /// The whole link around the cursor, or `selection` itself.
    pub fn link_range(&self, selection: &Range<usize>) -> Range<usize> {
        let Some(link) = self.format(selection).link.filter(|_| selection.is_empty()) else { return selection.clone() };
        let of_link = |span: &&Span| span.attributes.format.link.as_ref() == Some(&link);
        let mut range = selection.clone();
        for span in self.content.spans.iter().rev().filter(of_link) {
            if span.range.start < range.start && range.start <= span.range.end {
                range.start = span.range.start;
            }
        }
        for span in self.content.spans.iter().filter(of_link) {
            if span.range.start <= range.end && range.end < span.range.end {
                range.end = span.range.end;
            }
        }
        range
    }

    pub fn toggle(&mut self, selection: &Range<usize>, toggle: Toggle) {
        let on = !self.format(selection).has(toggle);
        self.change_format(selection, |format| format.set(toggle, on));
    }

    pub fn set_color(&mut self, selection: &Range<usize>, color: Option<Rgb>) {
        let coloring = Some(Group::Coloring { start: selection.start, end: selection.end });
        if !selection.is_empty() && self.group == coloring {
            self.content.change(selection.clone(), |attributes| attributes.format.color = color);
        } else {
            self.change_format(selection, |format| format.color = color);
        }
        self.group = coloring;
    }

    /// Makes the text plain. Links stay: they are content, not look.
    pub fn clear_format(&mut self, selection: &Range<usize>) {
        self.change_format(selection, |format| *format = Format { link: format.link.take(), ..Default::default() });
    }

    fn change_format(&mut self, selection: &Range<usize>, change: impl Fn(&mut Format)) {
        if selection.is_empty() {
            let mut format = self.format(selection);
            change(&mut format);
            self.pending = Some((selection.start, format));
        } else {
            self.pending = None;
            self.record(selection.clone());
            self.content.change(selection.clone(), |attributes| change(&mut attributes.format));
        }
    }

    /// Makes `range` a link to `href`, or no link. An empty range gets the address itself as its text. Returns what to
    /// select.
    pub fn set_link(&mut self, range: &Range<usize>, href: Option<&str>) -> Range<usize> {
        let link: Option<Arc<str>> = href.map(Arc::from);
        let format = Format { link: link.clone(), ..self.format(range) };
        self.pending = None;
        match href {
            Some(address) if range.is_empty() => {
                self.record(range.clone());
                self.content.replace(range.clone(), address, Attributes { format, image: None });
                let end = range.start + address.len();
                end..end
            }
            _ => {
                self.record(range.clone());
                self.content.change(range.clone(), |attributes| attributes.format.link = link.clone());
                range.clone()
            }
        }
    }

    /// Puts `image` in the place of `selection`. Returns where the cursor goes.
    pub fn insert_image(&mut self, selection: &Range<usize>, image: Image) -> Range<usize> {
        self.pending = None;
        self.record(selection.clone());
        let attributes = Attributes { format: Format::default(), image: Some(image) };
        self.content.replace(selection.clone(), IMAGE_CHARACTER.encode_utf8(&mut [0; 4]), attributes);
        let end = selection.start + IMAGE_CHARACTER.len_utf8();
        end..end
    }

    /// Gives back their image to image characters that came through the text field, for example by copying one.
    pub fn restore_images(&mut self, images: impl IntoIterator<Item = (Range<usize>, Image)>) {
        for (range, image) in images {
            let missing = self.content.segments(range.clone()).iter().any(|span| span.attributes.image.is_none());
            if missing {
                self.content.change(range, |attributes| attributes.image = Some(image.clone()));
            }
        }
    }

    /// Follows `edits`, made one after the other, that led to `text`.
    pub fn follow(&mut self, edits: Vec<Edit>, text: &str) {
        if text == self.content.text {
            return;
        }
        let mut replayed = self.content.text.clone();
        let consistent = edits.iter().all(|edit| {
            let valid = replayed.get(edit.range.clone()).is_some();
            if valid {
                replayed.replace_range(edit.range.clone(), &edit.inserted);
            }
            valid
        }) && replayed == text;
        // Whatever happens in the field, its text is what the user sees.
        let edits = if consistent { edits } else { vec![Edit { range: 0..self.content.text.len(), inserted: text.to_string() }] };
        let mut edits = edits;
        if let [edit] = edits.as_mut_slice() {
            *edit = self.without_unchanged_ends(edit);
        }

        let group = self.group_after(&edits);
        if group.is_none() || !self.continues_group(&edits) {
            let end = edits.first().map_or(0, |edit| edit.range.end);
            self.record(end..end);
        }
        self.group = group;
        for edit in edits {
            let format = self.format_for(&edit);
            self.content.replace(edit.range, &edit.inserted, Attributes { format, image: None });
        }
        self.pending = None;
    }

    /// An input method reports the whole text as replaced. Only what really changed may lose its formatting.
    fn without_unchanged_ends(&self, edit: &Edit) -> Edit {
        let old = &self.content.text[edit.range.clone()];
        let new = &edit.inserted;
        let same = |(a, b): &(char, char)| a == b;
        let prefix: usize = old.chars().zip(new.chars()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
        let (old_rest, new_rest) = (&old[prefix..], &new[prefix..]);
        let suffix: usize = old_rest.chars().rev().zip(new_rest.chars().rev()).take_while(same).map(|(c, _)| c.len_utf8()).sum();
        Edit {
            range: edit.range.start + prefix..edit.range.end - suffix,
            inserted: new_rest[..new_rest.len() - suffix].to_string(),
        }
    }

    fn format_for(&self, edit: &Edit) -> Format {
        match &self.pending {
            Some((at, format)) if *at == edit.range.start => format.clone(),
            // What replaces a selection looks like its beginning.
            _ => match self.content.text[edit.range.clone()].chars().next() {
                Some(first) => {
                    let first = edit.range.start..edit.range.start + first.len_utf8();
                    let attributes = self.content.segments(first).into_iter().next().map(|span| span.attributes).unwrap_or_default();
                    attributes.format
                }
                None => self.content.format_beside(edit.range.start),
            },
        }
    }

    fn group_after(&self, edits: &[Edit]) -> Option<Group> {
        let [Edit { range, inserted }] = edits else { return None };
        if range.is_empty() {
            let mut characters = inserted.chars();
            let (typed, None) = (characters.next()?, characters.next()) else { return None };
            (typed != '\n').then_some(Group::Typing { end: range.start + inserted.len(), after_space: typed == ' ' })
        } else {
            inserted.is_empty().then_some(Group::Deleting { at: range.start })
        }
    }

    /// Whether `edits` go on with what was being typed or deleted. Typing is undone word by word.
    fn continues_group(&self, edits: &[Edit]) -> bool {
        let [Edit { range, inserted }] = edits else { return false };
        match self.group {
            _ if self.pending.is_some() => false,
            Some(Group::Typing { end, after_space }) => range.is_empty() && range.start == end && (!after_space || inserted == " "),
            Some(Group::Deleting { at }) => inserted.is_empty() && !range.is_empty() && (range.end == at || range.start == at),
            Some(Group::Coloring { .. }) | None => false,
        }
    }

    /// Notes the present content as a step to go back to.
    fn record(&mut self, selection: Range<usize>) {
        if self.undo.len() == MAX_UNDO_STEPS {
            self.undo.remove(0);
        }
        self.undo.push(Step { content: self.content.clone(), selection });
        self.redo.clear();
        self.group = None;
    }

    /// Goes one step back. Returns what to select, `None` when there is nothing to undo.
    pub fn undo(&mut self, selection: Range<usize>) -> Option<Range<usize>> {
        let step = self.undo.pop()?;
        Some(self.go_to(step, selection, |buffer| &mut buffer.redo))
    }

    /// Takes back the last undo.
    pub fn redo(&mut self, selection: Range<usize>) -> Option<Range<usize>> {
        let step = self.redo.pop()?;
        Some(self.go_to(step, selection, |buffer| &mut buffer.undo))
    }

    fn go_to(&mut self, step: Step, selection: Range<usize>, other: fn(&mut Self) -> &mut Vec<Step>) -> Range<usize> {
        let content = std::mem::replace(&mut self.content, step.content);
        other(self).push(Step { content, selection });
        self.group = None;
        self.pending = None;
        step.selection
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Rgb = Rgb { r: 200, g: 16, b: 0 };

    fn read(html: &str) -> RichText {
        RichText::from_html(html).0
    }

    fn buffer(html: &str) -> RichTextBuffer {
        RichTextBuffer::new(read(html))
    }

    fn html(buffer: &RichTextBuffer) -> String {
        buffer.content.to_html()
    }

    /// Writes `typed` at `at`, one character at a time, as a user does.
    fn type_at(buffer: &mut RichTextBuffer, at: usize, typed: &str) {
        let mut at = at;
        for c in typed.chars() {
            edit(buffer, at..at, &c.to_string());
            at += c.len_utf8();
        }
    }

    fn edit(buffer: &mut RichTextBuffer, range: Range<usize>, inserted: &str) {
        let mut text = buffer.content.text.clone();
        text.replace_range(range.clone(), inserted);
        buffer.follow(vec![Edit { range, inserted: inserted.to_string() }], &text);
    }

    fn picture() -> Image {
        let bytes = crate::state::avatar_test_support::png(3, 2);
        Image { mime: ImageMime::Png, bytes: bytes.into(), width: 3, height: 2, link: None }
    }

    #[test]
    fn what_is_written_is_read_back() {
        let image = image_html(&picture());
        for html in [
            "",
            "plain",
            "a<br/>b<br/><br/>c",
            "<b>bold</b> and <i>italic</i><u>under</u><s>struck</s>",
            "<span style=\"color:#c81000\"><b>red</b></span>",
            "<a href=\"https://example.org/?a=1&amp;b=2\">link</a>",
            "&lt;b&gt; &amp; &quot;quotes&quot;",
            "a \u{a0} b",
            "\u{a0}a",
            &format!("look: {image}{image}<br/><a href=\"https://example.org\">{image}</a>"),
        ] {
            let (content, fidelity) = RichText::from_html(html);
            assert_eq!(content.to_html(), html);
            assert_eq!(fidelity, Fidelity::Complete, "{html}");
        }
    }

    #[test]
    fn text_survives_whatever_it_holds() {
        for text in ["  two  spaces  ", "\n\nlines\n", "a\tb", "è 👋🏽 \u{202e}x", "a\u{0}b\u{fffc}c", " x"] {
            let mut buffer = RichTextBuffer::default();
            edit(&mut buffer, 0..0, text);
            let expected = text.replace('\t', "    ").replace(['\u{0}', '\u{fffc}'], "");
            assert_eq!(read(&html(&buffer)).text(), expected, "{text:?}");
        }
        for nothing in [" ", "\n", "\u{fffc}"] {
            let mut buffer = RichTextBuffer::default();
            edit(&mut buffer, 0..0, nothing);
            assert!(read(&html(&buffer)).text().trim().is_empty(), "{nothing:?}");
        }
    }

    #[test]
    fn the_official_clients_html_is_read_completely() {
        let html = "<p style=\" margin-top:0px;\"><span style=\" font-weight:600; font-style:italic; color:#c81000;\">a</span></p><p>b</p>";
        let (content, fidelity) = RichText::from_html(html);
        assert_eq!(fidelity, Fidelity::Complete);
        assert_eq!(content.to_html(), "<span style=\"color:#c81000\"><b><i>a</i></b></span><br/>b");
    }

    #[test]
    fn what_cannot_be_edited_is_noticed() {
        for html in [
            "<h1>a</h1>",
            "<ul><li>a</li></ul>",
            "<blockquote>a</blockquote>",
            "<pre>a</pre>",
            "<code>a</code>",
            "<table><tr><td>a</td></tr></table>",
            "<span style=\"font-size:20pt\">a</span>",
            "<p align=\"center\">a</p>",
            "<img src=\"https://example.org/a.png\"/>",
            "<a href=\"javascript:a\">a</a>",
        ] {
            assert_eq!(RichText::from_html(html).1, Fidelity::Partial, "{html}");
        }
        assert_eq!(read("<ul><li>a<ol><li><b>b</b></li></ol></li><li>c</li></ul>").text(), "- a\n  1. b\n- c");
    }

    #[test]
    fn formatting_is_switched_on_and_off_for_a_selection() {
        let mut buffer = buffer("one two three");
        buffer.toggle(&(4..7), Toggle::Bold);
        assert_eq!(html(&buffer), "one <b>two</b> three");
        assert!(buffer.format(&(4..7)).bold && !buffer.format(&(3..7)).bold);
        buffer.toggle(&(0..7), Toggle::Bold);
        assert_eq!(html(&buffer), "<b>one two</b> three", "on for all if any part is not");
        buffer.toggle(&(2..5), Toggle::Bold);
        assert_eq!(html(&buffer), "<b>on</b>e t<b>wo</b> three");
        buffer.set_color(&(0..13), Some(RED));
        assert_eq!(buffer.format(&(0..13)).color, Some(RED));
        buffer.clear_format(&(0..13));
        assert_eq!(html(&buffer), "one two three");
    }

    #[test]
    fn a_line_break_does_not_decide_the_formatting() {
        let mut buffer = buffer("<b>a</b><br/><b>b</b>");
        assert!(buffer.format(&(0..3)).bold);
        buffer.toggle(&(0..3), Toggle::Bold);
        assert_eq!(html(&buffer), "a<br/>b");
    }

    #[test]
    fn writing_goes_on_with_the_formatting_until_it_is_switched_off() {
        let mut buffer = buffer("<b>bold</b>");
        type_at(&mut buffer, 4, "er");
        assert_eq!(html(&buffer), "<b>bolder</b>");
        buffer.toggle(&(6..6), Toggle::Bold);
        assert!(!buffer.format(&(6..6)).bold);
        type_at(&mut buffer, 6, " no");
        assert_eq!(html(&buffer), "<b>bolder</b> no");
        buffer.toggle(&(9..9), Toggle::Italic);
        type_at(&mut buffer, 2, "x");
        assert_eq!(html(&buffer), "<b>boxlder</b> no", "chosen for another place");
        edit(&mut buffer, 0..7, "new");
        assert_eq!(html(&buffer), "<b>new</b> no", "in place of a selection");
    }

    #[test]
    fn writing_beside_a_link_does_not_make_it_longer() {
        let mut buffer = buffer("<a href=\"https://a.b\">link</a>");
        type_at(&mut buffer, 4, "!");
        type_at(&mut buffer, 2, "i");
        type_at(&mut buffer, 0, "?");
        assert_eq!(html(&buffer), "?<a href=\"https://a.b\">liink</a>!");
    }

    #[test]
    fn a_link_is_set_changed_and_removed_as_a_whole() {
        let mut buffer = buffer("see <b>th</b>is");
        assert_eq!(buffer.set_link(&(4..8), Some("https://a.b")), 4..8);
        assert_eq!(buffer.link_range(&(5..5)), 4..8);
        assert_eq!(buffer.link_range(&(4..5)), 4..5);
        let whole = buffer.link_range(&(6..6));
        buffer.set_link(&whole, None);
        assert_eq!(html(&buffer), "see <b>th</b>is");
        assert_eq!(buffer.set_link(&(8..8), Some("https://a.b")), 19..19);
        assert_eq!(html(&buffer), "see <b>th</b>is<a href=\"https://a.b\">https://a.b</a>");
    }

    #[test]
    fn undo_gives_back_the_text_with_its_formatting() {
        let mut buffer = buffer("one <b>two</b>");
        edit(&mut buffer, 0..7, "");
        assert_eq!(html(&buffer), "");
        assert_eq!(buffer.undo(0..0), Some(7..7));
        assert_eq!(html(&buffer), "one <b>two</b>");
        assert_eq!(buffer.redo(7..7), Some(0..0));
        assert_eq!(html(&buffer), "");
        assert_eq!(buffer.redo(0..0), None);
    }

    #[test]
    fn formatting_itself_is_undone() {
        let mut buffer = buffer("one");
        buffer.toggle(&(0..3), Toggle::Bold);
        buffer.set_color(&(0..3), Some(RED));
        assert_eq!(buffer.undo(0..3), Some(0..3));
        assert_eq!(html(&buffer), "<b>one</b>");
        buffer.undo(0..3);
        assert_eq!(html(&buffer), "one");
        assert_eq!(buffer.undo(0..3), None);
        buffer.redo(0..3);
        type_at(&mut buffer, 3, "!");
        assert_eq!(buffer.redo(4..4), None, "a new change leaves nothing to redo");
    }

    #[test]
    fn trying_out_colours_is_one_step() {
        let mut buffer = buffer("one two");
        for color in [None, Some(Rgb { r: 1, g: 2, b: 3 }), Some(RED)] {
            buffer.set_color(&(0..3), color);
        }
        buffer.set_color(&(4..7), Some(RED));
        buffer.undo(0..0);
        assert_eq!(html(&buffer), "<span style=\"color:#c81000\">one</span> two");
        buffer.undo(0..0);
        assert_eq!(html(&buffer), "one two");
    }

    #[test]
    fn typing_is_undone_word_by_word_and_deleting_at_once() {
        let mut buffer = RichTextBuffer::default();
        type_at(&mut buffer, 0, "one two");
        buffer.undo(7..7);
        assert_eq!(buffer.content.text, "one ");
        buffer.undo(4..4);
        assert_eq!(buffer.content.text, "");
        buffer.redo(0..0);
        buffer.redo(4..4);
        for end in (1..=7).rev() {
            edit(&mut buffer, end - 1..end, "");
        }
        assert_eq!(buffer.undo(0..0), Some(7..7));
        assert_eq!(buffer.content.text, "one two");
    }

    #[test]
    fn undo_reaches_back_a_limited_number_of_steps() {
        let mut buffer = buffer("x");
        for _ in 0..MAX_UNDO_STEPS + 10 {
            buffer.toggle(&(0..1), Toggle::Bold);
        }
        assert_eq!((0..).take_while(|_| buffer.undo(0..1).is_some()).count(), MAX_UNDO_STEPS);
    }

    #[test]
    fn an_input_method_that_replaces_everything_keeps_the_formatting() {
        let mut buffer = buffer("<b>bold</b> plain");
        edit(&mut buffer, 0..10, "bold 日本 plain");
        assert_eq!(html(&buffer), "<b>bold</b> 日本 plain");
    }

    #[test]
    fn edits_that_do_not_add_up_still_end_with_the_text_of_the_field() {
        let mut buffer = buffer("<b>bold</b> è");
        buffer.follow(vec![Edit { range: 90..99, inserted: "?".into() }], "bold é");
        assert_eq!(html(&buffer), "<b>bold</b> é");
        buffer.follow(vec![Edit { range: 6..7, inserted: "?".into() }], "new");
        assert_eq!(buffer.content.text, "new");
    }

    #[test]
    fn several_edits_at_once_are_one_step() {
        let mut buffer = buffer("<b>a</b> a");
        let edits = vec![Edit { range: 2..3, inserted: "xx".into() }, Edit { range: 0..1, inserted: "yy".into() }];
        buffer.follow(edits, "yy xx");
        assert_eq!(html(&buffer), "<b>yy</b> xx");
        buffer.undo(0..0);
        assert_eq!(html(&buffer), "<b>a</b> a");
        assert_eq!(buffer.undo(0..0), None);
    }

    #[test]
    fn images_come_and_go_with_undo() {
        let mut buffer = buffer("ab");
        assert_eq!(buffer.insert_image(&(1..1), picture()), 4..4);
        let with_image = html(&buffer);
        assert!(with_image.starts_with("a<img src=\"data:image/png;base64,") && with_image.ends_with("/>b"));
        type_at(&mut buffer, 4, "x");
        assert_eq!(buffer.content.spans.len(), 1, "what follows an image is text");
        edit(&mut buffer, 1..4, "");
        assert_eq!(html(&buffer), "axb");
        buffer.undo(1..1);
        buffer.undo(1..1);
        assert_eq!(html(&buffer), with_image);
    }

    #[test]
    fn a_copied_image_gets_its_picture_back() {
        let mut buffer = buffer("a");
        buffer.insert_image(&(1..1), picture());
        edit(&mut buffer, 4..4, "\u{fffc}");
        assert_eq!(html(&buffer).matches("<img").count(), 1);
        buffer.restore_images([(1..4, picture()), (4..7, picture())]);
        assert_eq!(html(&buffer).matches("<img").count(), 2);
    }

    #[test]
    fn the_length_is_counted_as_the_server_does() {
        let of = |html: &str| {
            let HtmlLength { whole, without_images } = HtmlLength::of(html);
            (whole, without_images)
        };
        assert_eq!(of("abc"), (3, 3));
        assert_eq!(of("👋"), (2, 2), "UTF-16");
        assert_eq!(of("a<img src=\"data:x\"/>b"), (21, 8));
        assert_eq!(of("<img alt='a' src='data:x'><img src=\"y\"/>"), (40, 19));
        assert_eq!(of("<img src=\"unfinished"), (20, 20));
        assert_eq!(of("<img src="), (9, 9));
    }

    #[test]
    fn an_image_of_the_computed_size_fits_its_room() {
        for room in [0, 100, 5000, 128 * 1024] {
            let bytes = image_bytes_for(room);
            // Uneven bytes give an ordinary share of the characters that take more room.
            let mut state = 1u32;
            let bytes: Vec<u8> = (0..bytes)
                .map(|_| {
                    state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    (state >> 24) as u8
                })
                .collect();
            let written = image_html(&Image { bytes: bytes.clone().into(), ..picture() });
            assert!(bytes.is_empty() || written.len() <= room, "{} of {room}", written.len());
        }
    }
}
