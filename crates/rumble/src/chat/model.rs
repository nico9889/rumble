//! The sanitized chat message AST. Deliberately HTML-agnostic and, but for the picture in
//! [`Image`], `gpui`-agnostic — `sanitize`/
//! `markdown` build it from untrusted/composed markup, `ui::chat` is the only place that turns it into
//! actual widgets. Mirrors the tag set the original Qt client's own `Markdown.cpp` composer emits
//! (header/link/bold/italic/strikethrough/blockquote/code) plus `<span style="color">`, `<img data:>`,
//! and `<ul>/<ol>/<li>` ([`Block::List`]), which only ever arrive from other clients or bots on receive
//! — `rumble`'s own composer never produces any of those three (see `compose`'s module doc; neither
//! does the original's own `RichTextEditor`/`Markdown.cpp`, so a list is receive/render-only in both
//! clients, not just this port).

use std::sync::Arc;

use super::sanitize::CheckedImage;

/// A parsed chat message: a sequence of block-level elements. `Markdown.cpp`'s only block-level
/// constructs are headers, blockquotes and fenced code — everything else (including a message with no
/// block markup at all, the overwhelmingly common case) is a single implicit [`Block::Paragraph`].
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Document(pub Vec<Block>);

impl Document {
    /// Bugfix (user-reported: the log's "Copy" context-menu item did nothing without an active text
    /// selection): flattens this document back to plain text — used by the per-message "Copy message"
    /// item (`ui::chat`'s per-message context menu), which always copies the whole message regardless
    /// of any selection. Formatting (bold/italic/color/etc.) is discarded, same as any plain-text
    /// clipboard paste would lose it; a link keeps its visible text, not the href; an image becomes the
    /// literal placeholder `[image]`; blocks join with a blank line between them, mirroring how they
    /// render as visually separate blocks.
    pub fn to_plain_text(&self) -> String {
        self.0.iter().map(block_to_plain_text).collect::<Vec<_>>().join("\n\n")
    }

    /// All images, in reading order.
    pub fn images(&self) -> Vec<&Image> {
        let mut images = Vec::new();
        for block in &self.0 {
            match block {
                Block::Paragraph(inlines) | Block::Header(_, inlines) | Block::Blockquote(inlines) => images.extend(images_in(inlines)),
                Block::CodeBlock(_) => {}
                Block::List(list) => images_in_list(list, &mut images),
            }
        }
        images
    }

    /// Lets go of the files of all images, see [`Image::is_forgotten`].
    pub fn forget_images(&mut self) {
        for block in &mut self.0 {
            match block {
                Block::Paragraph(inlines) | Block::Header(_, inlines) | Block::Blockquote(inlines) => forget_images_in(inlines),
                Block::CodeBlock(_) => {}
                Block::List(list) => forget_images_in_list(list),
            }
        }
    }
}

fn images_in(inlines: &[Inline]) -> impl Iterator<Item = &Image> {
    inlines.iter().filter_map(|inline| match inline {
        Inline::Image(image) => Some(image),
        Inline::Text(_) | Inline::Link { .. } | Inline::Break => None,
    })
}

/// The depth of a list is limited by `sanitize`.
fn images_in_list<'a>(list: &'a List, images: &mut Vec<&'a Image>) {
    for item in &list.items {
        images.extend(images_in(&item.inlines));
        if let Some(sublist) = &item.sublist {
            images_in_list(sublist, images);
        }
    }
}

fn forget_images_in(inlines: &mut [Inline]) {
    for inline in inlines {
        if let Inline::Image(image) = inline {
            image.forget();
        }
    }
}

fn forget_images_in_list(list: &mut List) {
    for item in &mut list.items {
        forget_images_in(&mut item.inlines);
        if let Some(sublist) = &mut item.sublist {
            forget_images_in_list(sublist);
        }
    }
}

fn block_to_plain_text(block: &Block) -> String {
    match block {
        Block::Paragraph(inlines) | Block::Header(_, inlines) | Block::Blockquote(inlines) => inlines_to_plain_text(inlines),
        Block::CodeBlock(code) => code.clone(),
        Block::List(list) => list_to_plain_text(list, 0),
    }
}

/// `depth` indents a nested sub-list by two spaces per level, keeping the recursive structure legible
/// in a plain-text copy even without the visual indentation `ui::chat` uses for actual rendering.
fn list_to_plain_text(list: &List, depth: usize) -> String {
    let indent = "  ".repeat(depth);
    list.items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            let prefix = format!("{} ", list.marker(index, "-"));
            let mut line = format!("{indent}{prefix}{}", inlines_to_plain_text(&item.inlines));
            if let Some(sublist) = &item.sublist {
                line.push('\n');
                line.push_str(&list_to_plain_text(sublist, depth + 1));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn inlines_to_plain_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    for inline in inlines {
        match inline {
            Inline::Text(run) => out.push_str(&run.text),
            Inline::Link { runs, .. } => {
                for run in runs {
                    out.push_str(&run.text);
                }
            }
            Inline::Image(_) => out.push_str("[image]"),
            Inline::Break => out.push('\n'),
        }
    }
    out
}

#[derive(Debug, Clone, PartialEq)]
pub enum Block {
    Paragraph(Vec<Inline>),
    /// Heading level, clamped to 1..=6 for rendering even though the source `#` run that produced it
    /// (via `sanitize`, from an `<hN>` tag written by some other client) may nominally be deeper.
    Header(u8, Vec<Inline>),
    /// The original renders a blockquote as a single italicized block with internal line breaks already
    /// resolved to `<br/>` — modeled here as inlines (with [`Inline::Break`]) rather than nested blocks,
    /// since neither the sanitizer nor the composer ever nests block constructs inside a blockquote.
    Blockquote(Vec<Inline>),
    /// Fenced code: raw text, newlines significant, never Markdown/HTML-processed.
    CodeBlock(String),
    /// `<ul>`/`<ol>` — only ever arrives from another client or a bot, same as `<span style="color">`/
    /// `<img data:>`: neither `Markdown.cpp` nor the original compose box can produce a list (see
    /// PLAN.md's STEP 8.1 entry, the "why doesn't this render" gap this fills).
    List(List),
}

/// `ordered` distinguishes `<ol>` from `<ul>`. Genuinely recursive (unlike [`Block::Blockquote`]'s flat
/// inlines) — real Qt-originated messages nest a `<ul>` inside an `<li>` for a "category: sub-items"
/// shape (confirmed against a real bot message, e.g. a channel with its users listed as a nested list
/// under it), and flattening that would run the parent item's own text together with its children's
/// with no separator at all.
#[derive(Debug, Clone, PartialEq)]
pub struct List {
    pub ordered: bool,
    pub items: Vec<ListItem>,
}

impl List {
    /// The marker for item `index` — `"1."`/`"2."`/... for an ordered list, `bullet` verbatim otherwise
    /// (a plain string, not a fixed glyph: `to_plain_text`'s own copy/plain-text rendering and `ui::chat`'s
    /// visual rendering want different bullets — `"-"` vs `"•"` — and different surrounding whitespace,
    /// only the ordered-vs-unordered branching itself is shared here).
    pub(crate) fn marker(&self, index: usize, bullet: &str) -> String {
        if self.ordered { format!("{}.", index + 1) } else { bullet.to_string() }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    pub inlines: Vec<Inline>,
    /// `Some` when this item's own `<li>` contained a nested `<ul>`/`<ol>` — rendered indented under
    /// this item, see `ui::chat`'s own list-rendering doc.
    pub sublist: Option<Box<List>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Inline {
    Text(TextRun),
    /// `href` has already passed the scheme allowlist (see `sanitize::ALLOWED_LINK_SCHEMES`) — anything
    /// that didn't is stripped down to plain [`Inline::Text`] runs by the sanitizer, mirroring the
    /// original's "reset the fragment's format" behavior on an invalid/disallowed link.
    Link { href: String, runs: Vec<TextRun> },
    Image(Image),
    Break,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct TextRun {
    pub text: String,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    /// Inline `<code>`, not a fenced block — monospace, no other styling implied.
    pub code: bool,
    pub color: Option<Rgb>,
}

impl TextRun {
    pub fn plain(text: impl Into<String>) -> Self {
        Self { text: text.into(), ..Default::default() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

/// A `data:` URI image, already base64-decoded and size-checked by `sanitize` — never a network
/// reference (the original client only ever resolves `data:` images too, see `sanitize`'s module doc).
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub mime: ImageMime,
    /// The file, in the form gpui draws. Its id is a hash of the whole file, so it is made once and shared.
    pub source: Arc<gpui::Image>,
    /// The memory the image takes once decoded, all its frames together.
    pub decoded_bytes: usize,
    /// Natural pixel dimensions, already known from `sanitize`'s own decode/size-check pass — spares
    /// `ui::chat`/`ui::image_viewer` a second decode just to lay out or size-to-fit the image.
    pub width: u32,
    pub height: u32,
    /// STEP 5.5: set when this image was the sole content of an `<a href>` (a bot posting a clickable
    /// thumbnail, e.g. linking to the video it's a screenshot of) — `sanitize` already validated the
    /// href's scheme. `ui::chat` opens this link (through the same confirmation flow as a text link)
    /// instead of the zoom viewer when present, matching Qt's own anchor-click behavior for an image
    /// wrapped in a hyperlink.
    pub link: Option<String>,
}

impl Image {
    /// An image that passed [`check_image`](super::sanitize::check_image), which gave `checked`.
    pub(crate) fn new(bytes: Vec<u8>, checked: CheckedImage) -> Self {
        let CheckedImage { mime, width, height, decoded_bytes } = checked;
        Self { mime, source: Arc::new(gpui::Image::from_bytes(mime.into(), bytes)), decoded_bytes, width, height, link: None }
    }

    /// The image file.
    pub fn bytes(&self) -> &[u8] {
        self.source.bytes()
    }

    /// Lets go of the file. The size and the link stay, so the image keeps its place in the message.
    fn forget(&mut self) {
        self.source = Arc::new(gpui::Image::empty());
        self.decoded_bytes = 0;
    }

    /// Whether the file was let go, see [`Document::forget_images`]. No checked image is empty.
    pub fn is_forgotten(&self) -> bool {
        self.bytes().is_empty()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMime {
    Png,
    Jpeg,
    Gif,
    Webp,
    Bmp,
}

impl From<ImageMime> for gpui::ImageFormat {
    fn from(mime: ImageMime) -> Self {
        match mime {
            ImageMime::Png => Self::Png,
            ImageMime::Jpeg => Self::Jpeg,
            ImageMime::Gif => Self::Gif,
            ImageMime::Webp => Self::Webp,
            ImageMime::Bmp => Self::Bmp,
        }
    }
}

impl ImageMime {
    /// Maps an `image`-crate-sniffed format to the small subset this app supports displaying —
    /// `None` for anything else, so callers fall back to "show nothing"/a placeholder rather than a
    /// broken image. The one place this table lives; `chat::sanitize` and avatar decoding (`UserState.
    /// texture`, `ui::roster`) both sniff untrusted bytes with `image::guess_format` and should go
    /// through this instead of re-deriving their own copy of the same match.
    pub fn from_image_format(format: image::ImageFormat) -> Option<Self> {
        match format {
            image::ImageFormat::Png => Some(ImageMime::Png),
            image::ImageFormat::Jpeg => Some(ImageMime::Jpeg),
            image::ImageFormat::Gif => Some(ImageMime::Gif),
            image::ImageFormat::WebP => Some(ImageMime::Webp),
            image::ImageFormat::Bmp => Some(ImageMime::Bmp),
            _ => None,
        }
    }

    /// File extension for a default "Save image" filename — `data:` images arrive with no name of
    /// their own (STEP 5.8).
    pub fn extension(self) -> &'static str {
        match self {
            ImageMime::Png => "png",
            ImageMime::Jpeg => "jpg",
            ImageMime::Gif => "gif",
            ImageMime::Webp => "webp",
            ImageMime::Bmp => "bmp",
        }
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use super::*;
    use crate::chat::sanitize::check_image;

    pub(crate) fn image(width: u32, height: u32) -> Image {
        let png = crate::state::avatar_test_support::png(width, height);
        let checked = check_image(&png).expect("a valid image");
        Image::new(png, checked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_matches_common_convention() {
        assert_eq!(ImageMime::Png.extension(), "png");
        assert_eq!(ImageMime::Jpeg.extension(), "jpg");
        assert_eq!(ImageMime::Gif.extension(), "gif");
        assert_eq!(ImageMime::Webp.extension(), "webp");
        assert_eq!(ImageMime::Bmp.extension(), "bmp");
    }

    // -- Document::to_plain_text (bugfix) ----------------------------------------------------------

    #[test]
    fn plain_paragraph_round_trips_as_is() {
        let doc = Document(vec![Block::Paragraph(vec![Inline::Text(TextRun::plain("hello world"))])]);
        assert_eq!(doc.to_plain_text(), "hello world");
    }

    #[test]
    fn formatting_is_discarded_but_text_survives() {
        let doc = Document(vec![Block::Paragraph(vec![
            Inline::Text(TextRun { bold: true, ..TextRun::plain("bold") }),
            Inline::Text(TextRun::plain(" and ")),
            Inline::Text(TextRun { italic: true, color: Some(Rgb { r: 255, g: 0, b: 0 }), ..TextRun::plain("red italic") }),
        ])]);
        assert_eq!(doc.to_plain_text(), "bold and red italic");
    }

    #[test]
    fn a_link_keeps_its_visible_text_not_the_href() {
        let doc = Document(vec![Block::Paragraph(vec![Inline::Link {
            href: "https://example.com/very/long/tracking/url".to_string(),
            runs: vec![TextRun::plain("click here")],
        }])]);
        assert_eq!(doc.to_plain_text(), "click here");
    }

    #[test]
    fn an_image_becomes_a_placeholder() {
        let doc = Document(vec![Block::Paragraph(vec![
            Inline::Text(TextRun::plain("look: ")),
            Inline::Image(test_support::image(1, 1)),
        ])]);
        assert_eq!(doc.to_plain_text(), "look: [image]");
    }

    #[test]
    fn images_are_found_and_forgotten_wherever_they_are() {
        let picture = |side| Inline::Image(Image { link: Some("https://example.com".into()), ..test_support::image(side, side) });
        let sublist = List { ordered: false, items: vec![ListItem { inlines: vec![picture(4)], sublist: None }] };
        let list = List { ordered: false, items: vec![ListItem { inlines: vec![picture(3)], sublist: Some(Box::new(sublist)) }] };
        let mut doc = Document(vec![
            Block::Paragraph(vec![picture(1), Inline::Text(TextRun::plain("text")), picture(2)]),
            Block::List(list),
            Block::Blockquote(vec![picture(5)]),
        ]);
        let text = doc.to_plain_text();
        assert!(doc.images().iter().all(|image| !image.is_forgotten()));
        doc.forget_images();
        let images = doc.images();
        assert_eq!(images.iter().map(|image| image.width).collect::<Vec<_>>(), [1, 2, 3, 4, 5], "each keeps its size");
        assert!(images.iter().all(|image| image.is_forgotten() && image.decoded_bytes == 0 && image.link.is_some()));
        assert_eq!(doc.to_plain_text(), text);
    }

    #[test]
    fn a_break_becomes_a_newline_within_one_block() {
        let doc = Document(vec![Block::Paragraph(vec![
            Inline::Text(TextRun::plain("line one")),
            Inline::Break,
            Inline::Text(TextRun::plain("line two")),
        ])]);
        assert_eq!(doc.to_plain_text(), "line one\nline two");
    }

    #[test]
    fn separate_blocks_join_with_a_blank_line() {
        let doc = Document(vec![
            Block::Header(2, vec![Inline::Text(TextRun::plain("Title"))]),
            Block::Paragraph(vec![Inline::Text(TextRun::plain("Body"))]),
            Block::CodeBlock("fn main() {}".to_string()),
        ]);
        assert_eq!(doc.to_plain_text(), "Title\n\nBody\n\nfn main() {}");
    }

    #[test]
    fn an_empty_document_is_an_empty_string() {
        assert_eq!(Document::default().to_plain_text(), "");
    }

    fn item(text: &str) -> ListItem {
        ListItem { inlines: vec![Inline::Text(TextRun::plain(text))], sublist: None }
    }

    #[test]
    fn an_unordered_list_uses_dash_prefixes() {
        let doc = Document(vec![Block::List(List { ordered: false, items: vec![item("first"), item("second")] })]);
        assert_eq!(doc.to_plain_text(), "- first\n- second");
    }

    #[test]
    fn an_ordered_list_numbers_its_items_starting_at_one() {
        let doc = Document(vec![Block::List(List { ordered: true, items: vec![item("first"), item("second")] })]);
        assert_eq!(doc.to_plain_text(), "1. first\n2. second");
    }

    #[test]
    fn a_nested_sublist_is_indented_under_its_parent_item() {
        let doc = Document(vec![Block::List(List {
            ordered: false,
            items: vec![ListItem {
                inlines: vec![Inline::Text(TextRun::plain("Biblioteca"))],
                sublist: Some(Box::new(List { ordered: false, items: vec![item("Mello"), item("nico9889")] })),
            }],
        })]);
        assert_eq!(doc.to_plain_text(), "- Biblioteca\n  - Mello\n  - nico9889");
    }
}
