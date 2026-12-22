//! HTML sanitizer for incoming `TextMessage.message` — a Rust port of the original Qt client's
//! `Log::validHtml` (`mumble/src/mumble/Log.cpp`), targeting [`Document`] instead of a re-serialized
//! HTML string (there's no WebView/`QTextDocument` on this side to hand a string to — `ui::chat` renders
//! the AST directly with `gpui` primitives, see that module's doc for why).
//!
//! Differences from the original, all deliberate:
//! - The original relies on `QTextDocument::setHtml` for tag support (whatever Qt's rich-text HTML4
//!   subset renders) and only additionally restricts link schemes, `<img>` source, and overall document
//!   pixel area. This port has no such renderer to defer to, so the *tag* allowlist here is explicit:
//!   `b`/`strong`, `i`/`em`, `u`/`ins`, `s`/`del`, `code`, `span` (colour, bold, italic, underline and strikethrough
//!   from its `style`), `a[href]`, `img[src]`, `br`,
//!   `h1`-`h6`, `blockquote`, `pre`, `ul`/`ol`/`li` — exactly the set `compose`'s Markdown engine can
//!   itself produce, plus `span`/`img`/`ul`/`ol`/`li` which only ever arrive from other clients or bots
//!   (see `chat::model`'s doc — neither `Markdown.cpp` nor the original compose box can produce a list
//!   either, so `rumble`'s own composer never emits one, same as `span`/`img`). Any other tag is dropped
//!   (not escaped) while its children are still walked, matching Qt's silent-drop behavior for tags
//!   outside its own subset. `ul`/`ol`/`li` are only recognized at the top level, same scoping
//!   `h1`-`h6`/`blockquote`/`pre` already have — a list nested inside some other wrapper tag falls
//!   through to the generic "drop the tag, keep walking its children for inline content" behavior,
//!   same as every other block-level construct here.
//! - Link scheme allowlist ([`ALLOWED_LINK_SCHEMES`]) matches the original's `Log::allowedSchemes()`
//!   exactly, `rtmp`/`magnet` included. A disallowed or unparsable scheme strips the *whole* fragment's
//!   formatting down to plain text, not just the `href` — mirrors the original resetting the entire
//!   `QTextCharFormat`, not just the anchor.
//! - `<img>`: only `data:` URIs, same as the original. Unlike the original (which accepts anything Qt's
//!   image loader decodes and only caps *aggregate rendered document area* at 2048×2048px), this port
//!   sniffs the actual image format from the decoded bytes (ignoring any claimed MIME type) and caps
//!   each image individually at [`MAX_IMAGE_BYTES`] encoded / [`MAX_IMAGE_DIMENSION`] per side /
//!   [`MAX_DECODED_BYTES`] for all its frames together — an aggregate-layout check doesn't translate cleanly to a widget tree we haven't laid out yet, and a
//!   per-image cap is the more useful failure boundary for "one huge pasted image" than "many small
//!   ones". A rejected image is dropped silently, same as the original's fallback.

use std::sync::Arc;

use ego_tree::NodeRef;
use scraper::{ElementRef, Html, Node};

use crate::chat::animation;
use crate::chat::model::{Block, Document, Image, ImageMime, Inline, List, ListItem, Rgb, TextRun};

/// Same set as the original's `Log::allowedSchemes()` (`mumble/src/mumble/Log.cpp`).
pub const ALLOWED_LINK_SCHEMES: &[&str] = &[
    "mumble", "http", "https", "gemini", "ftp", "clientid", "channelid", "spotify", "steam", "irc", "gg", "mailto",
    "xmpp", "skype", "rtmp", "magnet",
];

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_IMAGE_DIMENSION: u32 = 4096;
/// What an image may take once decoded, all its frames together: gpui keeps each one as a full picture of four bytes a
/// pixel. This is ten seconds of 640x360 at 14 frames a second, and twice the largest still image.
const MAX_DECODED_BYTES: usize = 128 * 1024 * 1024;

/// How deep tags may nest before what is inside is taken as plain text. The walk is recursive, and a message of a few
/// thousand nested tags would otherwise overflow the stack. Real messages stay well below it.
const MAX_NESTING: usize = 64;

/// What the tags around a piece of text amount to.
#[derive(Clone, Copy, Default)]
struct Style {
    /// How many tags are around it.
    depth: usize,
    bold: bool,
    italic: bool,
    underline: bool,
    strikethrough: bool,
    code: bool,
    color: Option<Rgb>,
}

impl Style {
    fn to_run(self, text: String) -> TextRun {
        TextRun {
            text,
            bold: self.bold,
            italic: self.italic,
            underline: self.underline,
            strikethrough: self.strikethrough,
            code: self.code,
            color: self.color,
        }
    }
}

/// Parses and sanitizes an untrusted HTML fragment (a `TextMessage.message` payload, from the network
/// or from our own `compose::markdown_to_html`/`plain_to_html` output) into a renderable [`Document`].
pub fn sanitize(raw_html: &str) -> Document {
    let fragment = Html::parse_fragment(raw_html);
    let mut blocks = Vec::new();
    let mut paragraph: Vec<Inline> = Vec::new();

    // `Html::parse_fragment` always wraps the parsed content in an implicit `<html>` element (verified via
    // `fragment.tree.root().descendants()`: `Fragment -> html -> <our nodes>`, no `<body>`) — the actual
    // top-level nodes of our input are that `<html>`'s children, not the tree root's. A `<body>` selector
    // is tried first in case a future html5ever/scraper version's fragment context changes shape; falling
    // back to the root's own children if neither is found keeps this from silently producing nothing.
    static BODY_SELECTOR: std::sync::LazyLock<scraper::Selector> =
        std::sync::LazyLock::new(|| scraper::Selector::parse("body").expect("\"body\" is a valid CSS selector"));
    let root = fragment.tree.root();
    let top_level_nodes: Vec<_> = if let Some(body) = fragment.select(&BODY_SELECTOR).next() {
        body.children().collect()
    } else if let Some(html_el) =
        root.children().next().and_then(ElementRef::wrap).filter(|el| el.value().name() == "html")
    {
        html_el.children().collect()
    } else {
        root.children().collect()
    };

    for node in top_level_nodes {
        visit_top_level(node, &mut blocks, &mut paragraph);
    }
    flush_paragraph(&mut blocks, &mut paragraph);
    Document(blocks)
}

fn flush_paragraph(blocks: &mut Vec<Block>, paragraph: &mut Vec<Inline>) {
    let paragraph = std::mem::take(paragraph);
    // White space between two tags is layout of the source, not a line of its own.
    let blank = paragraph.iter().all(|inline| matches!(inline, Inline::Text(run) if run.text.trim().is_empty()));
    if !blank {
        blocks.push(Block::Paragraph(paragraph));
    }
}

fn visit_top_level(node: NodeRef<'_, Node>, blocks: &mut Vec<Block>, paragraph: &mut Vec<Inline>) {
    if let Some(el) = ElementRef::wrap(node) {
        match el.value().name() {
            name @ ("h1" | "h2" | "h3" | "h4" | "h5" | "h6") => {
                flush_paragraph(blocks, paragraph);
                let level: u8 = name[1..].parse().unwrap_or(1);
                let mut runs = Vec::new();
                for child in el.children() {
                    visit_inline(child, Style::default(), &mut runs);
                }
                blocks.push(Block::Header(level.clamp(1, 6), runs));
                return;
            }
            "blockquote" => {
                flush_paragraph(blocks, paragraph);
                let mut runs = Vec::new();
                for child in el.children() {
                    visit_inline(child, Style::default(), &mut runs);
                }
                blocks.push(Block::Blockquote(runs));
                return;
            }
            "pre" => {
                flush_paragraph(blocks, paragraph);
                blocks.push(Block::CodeBlock(el.text().collect::<String>()));
                return;
            }
            "ul" | "ol" => {
                flush_paragraph(blocks, paragraph);
                blocks.push(Block::List(parse_list(el, 0)));
                return;
            }
            // The official client writes a comment or a description as one `<p>` per line.
            "p" | "div" => {
                flush_paragraph(blocks, paragraph);
                visit_inline(node, Style::default(), paragraph);
                flush_paragraph(blocks, paragraph);
                return;
            }
            _ => {}
        }
    }
    visit_inline(node, Style::default(), paragraph);
}

/// Recursive: an `<li>` may itself contain a nested `<ul>`/`<ol>` (real bug, found against an actual
/// Qt-client-relayed bot message — a channel listed as a top-level item, its users nested one level
/// under it as their own `<ul>`), which must become that item's own [`ListItem::sublist`], not get
/// flattened into the parent item's `inlines` with no separator at all.
fn parse_list(el: ElementRef<'_>, depth: usize) -> List {
    let ordered = el.value().name() == "ol";
    let items = el.children().filter_map(ElementRef::wrap).filter(|child| child.value().name() == "li").map(|li| parse_list_item(li, depth)).collect();
    List { ordered, items }
}

fn parse_list_item(li: ElementRef<'_>, depth: usize) -> ListItem {
    let mut inlines = Vec::new();
    let mut sublist = None;
    for child in li.children() {
        if let Some(child_el) = ElementRef::wrap(child).filter(|el| depth < MAX_NESTING && matches!(el.value().name(), "ul" | "ol")) {
            // Last nested list wins if there's somehow more than one directly inside the same `<li>` —
            // not a shape any real producer emits, just avoids silently picking one arbitrarily.
            sublist = Some(Box::new(parse_list(child_el, depth + 1)));
            continue;
        }
        visit_inline(child, Style::default(), &mut inlines);
    }
    ListItem { inlines, sublist }
}

/// HTML whitespace collapsing: any run of whitespace (including a literal newline that's purely HTML
/// *source* formatting — e.g. Qt's rich-text serializer indents/newlines its own markup between sibling
/// tags, confirmed against a real relayed message: `"...channels: \n<ul>..."`) collapses to a single
/// space, standard HTML semantics rather than something this port invented. Never applied to `<pre>`
/// content (handled separately, verbatim, in `visit_top_level` before this function would ever see it).
/// Without this, a stray literal `\n` sitting *inside* a text node (as opposed to an actual `<br/>` tag)
/// survived into the rendered `SelectableTextRow` unconverted — visible as a doubled gap on top of
/// whatever inter-block spacing already existed.
fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut last_was_space = false;
    for ch in text.chars() {
        if ch == '\u{a0}' {
            // A fixed space is there to be seen. Drawn as an ordinary one, so that a line can still break at it.
            out.push(' ');
            last_was_space = false;
        } else if ch.is_whitespace() {
            if !last_was_space {
                out.push(' ');
            }
            last_was_space = true;
        } else {
            out.push(ch);
            last_was_space = false;
        }
    }
    out
}

fn visit_inline(node: NodeRef<'_, Node>, style: Style, out: &mut Vec<Inline>) {
    match node.value() {
        Node::Text(text)
            if !text.is_empty() => {
                let collapsed = collapse_whitespace(text);
                if !collapsed.is_empty() {
                    out.push(Inline::Text(style.to_run(collapsed)));
                }
            }
        Node::Element(_) => {
            let el = ElementRef::wrap(node).expect("Node::Element always wraps as ElementRef");
            if style.depth >= MAX_NESTING {
                let text = collapse_whitespace(&el.text().collect::<String>());
                if !text.is_empty() {
                    out.push(Inline::Text(style.to_run(text)));
                }
                return;
            }
            let name = el.value().name();
            if let Some(next) = style_for_tag(name, el.value().attr("style"), style) {
                return visit_children(el, next, out);
            }
            match name {
                "br" => out.push(Inline::Break),
                "a" => {
                    let href = el.value().attr("href").unwrap_or("");
                    if extract_scheme(href).is_some_and(|scheme| ALLOWED_LINK_SCHEMES.contains(&scheme.as_str())) {
                        // STEP 5.5: a link wrapping a single image (a bot's clickable thumbnail — real
                        // bug report: `collect_text_runs` below silently drops any `img` nested in an
                        // `<a>`, which used to make such a message look completely text-only) gets
                        // rendered as the image itself, carrying the href to open on click, instead of
                        // being flattened to a linked image caption with no image at all.
                        if let Some(image) = single_image_child(el).and_then(decode_data_image) {
                            out.push(Inline::Image(Image { link: Some(href.to_string()), ..image }));
                        } else {
                            let mut runs = Vec::new();
                            collect_text_runs(node, style, &mut runs);
                            out.push(Inline::Link { href: href.to_string(), runs });
                        }
                    } else {
                        // Disallowed/unparsable scheme: strip the whole fragment's formatting, not just
                        // the href. In Qt's flat per-character `QTextCharFormat` model, an `<a>`'s link
                        // and any nested `<b>`/`<i>` all collapse onto the same format object, so
                        // resetting it wipes both together — flatten to plain text instead of walking
                        // nested tags, to match that (rather than just dropping the `<a>` wrapper).
                        let plain_text: String = el.text().collect();
                        if !plain_text.is_empty() {
                            out.push(Inline::Text(TextRun::plain(plain_text)));
                        }
                    }
                }
                "img" => {
                    if let Some(image) = el.value().attr("src").and_then(decode_data_image) {
                        out.push(Inline::Image(image));
                    }
                }
                // Any other tag (table/list markup Markdown.cpp never
                // produces, …): drop the tag but keep its content flowing, matching Qt silently dropping
                // tags outside its rich-text subset instead of erroring.
                "p" | "div" => {
                    // Inside another tag there is no block to open: a line break keeps the lines apart.
                    if out.last().is_some_and(|last| *last != Inline::Break) && style.depth > 0 {
                        out.push(Inline::Break);
                    }
                    visit_children(el, style, out);
                }
                _ => visit_children(el, style, out),
            }
        }
        _ => {}
    }
}

fn visit_children(el: ElementRef<'_>, style: Style, out: &mut Vec<Inline>) {
    let style = Style { depth: style.depth + 1, ..style };
    for child in el.children() {
        visit_inline(child, style, out);
    }
}

/// Like [`visit_inline`] but flattens to `TextRun`s only — used for `<a>` content, since neither the
/// composer nor any known Mumble-ecosystem client nests links/images/breaks inside a link.
fn collect_text_runs(node: NodeRef<'_, Node>, style: Style, out: &mut Vec<TextRun>) {
    // The text below the deepest level is left out: a link's text is a few words.
    if style.depth >= MAX_NESTING {
        return;
    }
    let style = Style { depth: style.depth + 1, ..style };
    for child in node.children() {
        match child.value() {
            Node::Text(text)
                if !text.is_empty() => {
                    let collapsed = collapse_whitespace(text);
                    if !collapsed.is_empty() {
                        out.push(style.to_run(collapsed));
                    }
                }
            Node::Element(_) => {
                let el = ElementRef::wrap(child).expect("Node::Element always wraps as ElementRef");
                // br/img/a/anything else inside a link: drop the tag, keep walking for text.
                let next = style_for_tag(el.value().name(), el.value().attr("style"), style).unwrap_or(style);
                collect_text_runs(child, next, out);
            }
            _ => {}
        }
    }
}

/// Style transition for a formatting tag (`b`/`strong`/`i`/`em`/`s`/`del`/`code`/`span`) — shared
/// between [`visit_inline`] (which also handles non-style tags like `br`/`a`/`img`, matched separately)
/// and [`collect_text_runs`] (which only cares about style transitions, treating every other tag as
/// transparent). `None` for any tag that isn't a style transition — callers keep `style` unchanged.
fn style_for_tag(name: &str, attr_style: Option<&str>, style: Style) -> Option<Style> {
    match name {
        "b" | "strong" => Some(Style { bold: true, ..style }),
        "i" | "em" => Some(Style { italic: true, ..style }),
        "u" | "ins" => Some(Style { underline: true, ..style }),
        "s" | "del" => Some(Style { strikethrough: true, ..style }),
        "code" => Some(Style { code: true, ..style }),
        "span" => {
            Some(attr_style.map_or(style, |css| style_with_css(css, style)))
        }
        _ => None,
    }
}

/// The address a user typed as a link the other clients follow: without a scheme it is a web page. `None` when it leads
/// nowhere rumble or the official client would go.
pub(crate) fn link_address(typed: &str) -> Option<String> {
    let typed = typed.trim();
    if typed.is_empty() || typed.contains(char::is_whitespace) {
        return None;
    }
    match extract_scheme(typed) {
        Some(scheme) if ALLOWED_LINK_SCHEMES.contains(&scheme.as_str()) => Some(typed.to_string()),
        // `example.org:8080` has a port there, not a scheme.
        Some(scheme) if !scheme.contains('.') && scheme != "localhost" => None,
        _ => Some(format!("https://{typed}")),
    }
}

fn extract_scheme(href: &str) -> Option<String> {
    let colon = href.find(':')?;
    let scheme = &href[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic() {
        return None;
    }
    if !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')) {
        return None;
    }
    Some(scheme.to_ascii_lowercase())
}

fn decode_data_image(src: &str) -> Option<Image> {
    let rest = src.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    // Case-insensitive: RFC 2397 doesn't mandate a case for the `;base64` parameter, and there's no
    // reason to reject a third-party bot's otherwise-valid image over it.
    if !meta.trim_end().to_ascii_lowercase().ends_with(";base64") {
        return None; // only base64-encoded data URIs are supported, matching realistic image payloads
    }
    // The original client's `Log::imageToImg` (`mumble/src/mumble/Log.cpp`) never emits plain base64
    // here: it line-wraps the payload every 72 characters *and* percent-encodes each chunk (via
    // `QUrl::toPercentEncoding`) before joining them with literal `\n`s — so `+`/`/`/`=` show up as
    // `%2B`/`%2F`/`%3D` and the payload is split across lines. A real image from that client (or any
    // bot built the same way — e.g. STEP 5.1's "Now playing" screenshot) never round-trips through a
    // plain base64 decode; this reverses both transformations first. Both are no-ops for a data URI
    // that's already plain, unwrapped base64 (no `%`, no embedded whitespace), so this handles either
    // style without needing to detect which one produced it.
    let unwrapped: String = data.chars().filter(|c| !c.is_whitespace()).collect();

    // Real bug, confirmed empirically against a live "Now playing" bot message: some bots emit
    // `<img src=data:...popular/>` with the `src` attribute *unquoted*. `scraper`/`html5ever` (a
    // spec-compliant HTML5 parser, unlike the original client's much more lenient
    // `QTextDocument::setHtml`) treats `/` as an ordinary character in the "attribute value
    // (unquoted)" tokenizer state — only whitespace or `>` end it — so the self-closing `/` right
    // before `>` gets absorbed into the attribute value itself, appending one spurious character to
    // the base64 payload and breaking its length alignment. Confirmed via a probe test: `el.attr("src")`
    // really does come back as `"data:...,<payload>/"`, one literal `/` longer than the real payload.
    // Retried only as a *fallback* after the normal decode fails, never applied unconditionally — a
    // correctly quoted/terminated payload can legitimately end in `/` as an ordinary base64 character,
    // and that must never be stripped from data that already decodes fine.
    decode_base64_image(&unwrapped).or_else(|| decode_base64_image(unwrapped.trim_end_matches('/')))
}

fn decode_base64_image(unwrapped: &str) -> Option<Image> {
    let decoded_str = percent_encoding::percent_decode_str(unwrapped).decode_utf8().ok()?;
    let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, decoded_str.as_ref()).ok()?;
    let CheckedImage { mime, width, height, .. } = check_image(&bytes)?;
    Some(Image { mime, bytes: Arc::from(bytes), width, height, link: None })
}

/// What [`check_image`] found out about an image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CheckedImage {
    pub mime: ImageMime,
    pub width: u32,
    pub height: u32,
    /// The memory it takes once decoded, all its frames together.
    pub decoded_bytes: usize,
}

/// Checks an image from the network without decoding it. `None` when it is no supported image, is too large, or is an
/// animation gpui cannot safely decode. Every untrusted image goes through this: chat images and avatars.
pub(crate) fn check_image(bytes: &[u8]) -> Option<CheckedImage> {
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    let mime = ImageMime::from_image_format(format)?;
    let (width, height) = image::ImageReader::with_format(std::io::Cursor::new(bytes), format).into_dimensions().ok()?;
    if width > MAX_IMAGE_DIMENSION || height > MAX_IMAGE_DIMENSION {
        return None;
    }
    let decoded_bytes = match mime {
        ImageMime::Gif => animation::gif_decoded_bytes(bytes, MAX_DECODED_BYTES)?,
        ImageMime::Webp => animation::webp_decoded_bytes(bytes, (width, height), MAX_DECODED_BYTES)?,
        // Only the first picture of an animated PNG is decoded.
        ImageMime::Png | ImageMime::Jpeg | ImageMime::Bmp => animation::picture_bytes(width, height),
    };
    Some(CheckedImage { mime, width, height, decoded_bytes })
}

/// Returns the `src` of `el`'s sole child, if `el`'s children are exactly one `<img>` element
/// surrounded by nothing but whitespace-only text (e.g. the newline/indentation some bots emit around
/// the tag). Any other content (real text, more than one element) means this isn't the "image-only
/// link" shape the `<a>` handler special-cases — the caller falls back to the ordinary link handling.
fn single_image_child<'a>(el: ElementRef<'a>) -> Option<&'a str> {
    let mut src = None;
    for child in el.children() {
        match child.value() {
            Node::Text(text) if text.trim().is_empty() => {}
            Node::Element(_) => {
                let child_el = ElementRef::wrap(child).expect("Node::Element always wraps as ElementRef");
                if child_el.value().name() != "img" || src.is_some() {
                    return None;
                }
                src = child_el.value().attr("src");
            }
            _ => return None,
        }
    }
    src
}

/// The declarations of a `style` attribute, in lower case.
fn css_declarations(css: &str) -> impl Iterator<Item = (String, String)> + '_ {
    let lower = |text: &str| text.trim().to_ascii_lowercase();
    css.split(';').filter_map(move |declaration| declaration.split_once(':').map(|(property, value)| (lower(property), lower(value))))
}

/// The official client and many other programs write bold, italic and underline as CSS instead of tags.
fn style_with_css(css: &str, mut style: Style) -> Style {
    for (property, value) in css_declarations(css) {
        match property.as_str() {
            "color" => style.color = parse_color_value(&value).or(style.color),
            "font-weight" => {
                // From 600 on a font shows its bold face.
                style.bold = value.parse::<u32>().map_or(matches!(value.as_str(), "bold" | "bolder"), |weight| weight >= 600);
            }
            "font-style" => style.italic = value.starts_with("italic") || value.starts_with("oblique"),
            "text-decoration" | "text-decoration-line" => {
                style.underline |= value.contains("underline");
                style.strikethrough |= value.contains("line-through");
            }
            _ => {}
        }
    }
    style
}

/// Whether `html` holds only what an editor of [`super::rich_text::RichText`] shows: text with the formatting it knows,
/// links and embedded images. The check errs on the side of saying no.
pub(crate) fn keeps_everything(html: &str) -> bool {
    let fragment = Html::parse_fragment(html);
    fragment.tree.root().descendants().filter_map(ElementRef::wrap).all(|el| {
        let attribute = |name| el.value().attr(name);
        let known = match el.value().name() {
            "html" | "body" | "p" | "div" | "br" | "b" | "strong" | "i" | "em" | "u" | "ins" | "s" | "del" | "span" => true,
            "a" => attribute("href").and_then(extract_scheme).is_some_and(|scheme| ALLOWED_LINK_SCHEMES.contains(&scheme.as_str())),
            "img" => attribute("src").and_then(decode_data_image).is_some() && attribute("width").or(attribute("height")).is_none(),
            _ => false,
        };
        let css_is_known = attribute("style").is_none_or(|css| {
            css_declarations(css).all(|(property, value)| match property.as_str() {
                "color" => parse_color_value(&value).is_some(),
                "font-weight" | "font-style" | "text-decoration" | "text-decoration-line" => el.value().name() == "span",
                // The official client writes these on every paragraph; they change nothing to be seen.
                "text-indent" | "white-space" => true,
                other => other.starts_with("margin") || other.starts_with("-qt-"),
            })
        });
        known && css_is_known && attribute("align").is_none() && el.ancestors().count() < MAX_NESTING
    })
}

fn parse_color_value(value: &str) -> Option<Rgb> {
    if let Some(hex) = value.strip_prefix('#') {
        return parse_hex_color(hex);
    }
    if let Some(inner) = value.strip_prefix("rgb(").and_then(|s| s.strip_suffix(')')) {
        let mut parts = inner.split(',').map(|p| p.trim().parse::<u8>().ok());
        if let (Some(Some(r)), Some(Some(g)), Some(Some(b)), None) = (parts.next(), parts.next(), parts.next(), parts.next())
        {
            return Some(Rgb { r, g, b });
        }
        return None;
    }
    named_color(value)
}

fn parse_hex_color(hex: &str) -> Option<Rgb> {
    // Anything else cannot be cut at every byte.
    if !hex.is_ascii() {
        return None;
    }
    let channel = |s: &str| u8::from_str_radix(s, 16).ok();
    match hex.len() {
        3 => Some(Rgb {
            r: channel(&hex[0..1].repeat(2))?,
            g: channel(&hex[1..2].repeat(2))?,
            b: channel(&hex[2..3].repeat(2))?,
        }),
        6 => Some(Rgb { r: channel(&hex[0..2])?, g: channel(&hex[2..4])?, b: channel(&hex[4..6])? }),
        _ => None,
    }
}

fn named_color(name: &str) -> Option<Rgb> {
    Some(match name.to_ascii_lowercase().as_str() {
        "black" => Rgb { r: 0, g: 0, b: 0 },
        "white" => Rgb { r: 255, g: 255, b: 255 },
        "red" => Rgb { r: 255, g: 0, b: 0 },
        "green" => Rgb { r: 0, g: 128, b: 0 },
        "blue" => Rgb { r: 0, g: 0, b: 255 },
        "yellow" => Rgb { r: 255, g: 255, b: 0 },
        "cyan" => Rgb { r: 0, g: 255, b: 255 },
        "magenta" => Rgb { r: 255, g: 0, b: 255 },
        "gray" | "grey" => Rgb { r: 128, g: 128, b: 128 },
        "orange" => Rgb { r: 255, g: 165, b: 0 },
        "purple" => Rgb { r: 128, g: 0, b: 128 },
        "pink" => Rgb { r: 255, g: 192, b: 203 },
        "brown" => Rgb { r: 165, g: 42, b: 42 },
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::animation::test_support::{gif, webp};
    use crate::state::avatar_test_support::png;

    fn text(s: &str) -> Inline {
        Inline::Text(TextRun::plain(s))
    }

    #[test]
    fn plain_text_passes_through_as_a_single_paragraph() {
        assert_eq!(sanitize("hello world"), Document(vec![Block::Paragraph(vec![text("hello world")])]));
    }

    #[test]
    fn bold_italic_strikethrough_code_are_recognized() {
        let doc = sanitize("<b>bold</b> <i>italic</i> <s>gone</s> <code>fn main()</code>");
        let Document(blocks) = doc;
        assert_eq!(blocks.len(), 1);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        assert_eq!(runs[0], Inline::Text(TextRun { bold: true, ..TextRun::plain("bold") }));
        assert_eq!(runs[2], Inline::Text(TextRun { italic: true, ..TextRun::plain("italic") }));
        assert_eq!(runs[4], Inline::Text(TextRun { strikethrough: true, ..TextRun::plain("gone") }));
        assert_eq!(runs[6], Inline::Text(TextRun { code: true, ..TextRun::plain("fn main()") }));
    }

    #[test]
    fn nested_styles_combine() {
        let doc = sanitize("<b><i>both</i></b>");
        assert_eq!(
            doc,
            Document(vec![Block::Paragraph(vec![Inline::Text(TextRun {
                bold: true,
                italic: true,
                ..TextRun::plain("both")
            })])])
        );
    }

    #[test]
    fn span_color_hex_is_parsed() {
        let doc = sanitize(r#"<span style="color: #ff0000">red</span>"#);
        assert_eq!(
            doc,
            Document(vec![Block::Paragraph(vec![Inline::Text(TextRun {
                color: Some(Rgb { r: 255, g: 0, b: 0 }),
                ..TextRun::plain("red")
            })])])
        );
    }

    #[test]
    fn br_becomes_an_explicit_break() {
        let doc = sanitize("line one<br/>line two");
        assert_eq!(doc, Document(vec![Block::Paragraph(vec![text("line one"), Inline::Break, text("line two")])]));
    }

    fn item(text_content: &str) -> ListItem {
        ListItem { inlines: vec![text(text_content)], sublist: None }
    }

    #[test]
    fn unordered_list_becomes_a_list_block_with_one_item_per_li() {
        let doc = sanitize("<ul><li>first</li><li>second</li></ul>");
        assert_eq!(doc, Document(vec![Block::List(List { ordered: false, items: vec![item("first"), item("second")] })]));
    }

    #[test]
    fn ordered_list_is_marked_ordered() {
        let doc = sanitize("<ol><li>first</li><li>second</li></ol>");
        assert_eq!(doc, Document(vec![Block::List(List { ordered: true, items: vec![item("first"), item("second")] })]));
    }

    #[test]
    fn a_list_item_keeps_its_own_inline_formatting() {
        let doc = sanitize("<ul><li><b>bold item</b></li></ul>");
        assert_eq!(
            doc,
            Document(vec![Block::List(List {
                ordered: false,
                items: vec![ListItem { inlines: vec![Inline::Text(TextRun { bold: true, ..TextRun::plain("bold item") })], sublist: None }]
            })])
        );
    }

    #[test]
    fn each_p_is_a_paragraph_of_its_own() {
        let lines = Document(vec![Block::Paragraph(vec![text("one")]), Block::Paragraph(vec![text("two")])]);
        assert_eq!(sanitize("<p>one</p><p>two</p>"), lines);
        assert_eq!(sanitize("<p>one</p>\n<p>two</p>\n"), lines, "the newline between the tags is no paragraph");
        assert_eq!(
            sanitize("<div><p>one</p><p>two</p></div>"),
            Document(vec![Block::Paragraph(vec![text("one"), Inline::Break, text("two")])])
        );
    }

    #[test]
    fn an_empty_line_of_the_official_client_is_kept() {
        assert_eq!(sanitize("<p>one</p><p><br /></p>").0.len(), 2);
    }

    /// The stack is small, so that a few thousand tags are enough (the parser is slow on nested ones). Without the limit
    /// the main thread's stack overflows on a message of 25,000 tags, which a server passes on.
    #[test]
    fn deep_nesting_does_not_overflow_the_stack() {
        let check = || {
            for open in ["<div>", "<b>", "<ul><li>", "<a href=\"https://a.b\"><i>", "<blockquote>"] {
                let document = sanitize(&format!("{}text", open.repeat(2_000)));
                assert!(!document.0.is_empty(), "{open}");
                document.to_plain_text();
            }
            let document = sanitize(&format!("{}text", "<div>".repeat(1_000)));
            assert!(document.to_plain_text().contains("text"), "the text is kept, without its formatting");
        };
        std::thread::Builder::new().stack_size(512 * 1024).spawn(check).unwrap().join().unwrap();
    }

    #[test]
    fn a_paragraph_before_a_list_is_flushed_as_its_own_block() {
        let doc = sanitize("intro<ul><li>item</li></ul>");
        assert_eq!(doc, Document(vec![Block::Paragraph(vec![text("intro")]), Block::List(List { ordered: false, items: vec![item("item")] })]));
    }

    /// Regression test for a real bug found against an actual relayed bot message: a `<ul>` nested
    /// directly inside an `<li>` (Qt's own rich-text serializer produces exactly this shape for a
    /// "category with sub-items" list, e.g. a channel followed by its users) must become that item's
    /// own `sublist`, not get flattened into the parent item's `inlines` with no separator — which used
    /// to render as e.g. "BibliotecaMellonico9889" all run together.
    #[test]
    fn a_ul_nested_inside_an_li_becomes_that_items_sublist() {
        let doc = sanitize("<ul><li>Biblioteca<ul><li>Mello</li><li>nico9889</li></ul></li></ul>");
        assert_eq!(
            doc,
            Document(vec![Block::List(List {
                ordered: false,
                items: vec![ListItem {
                    inlines: vec![text("Biblioteca")],
                    sublist: Some(Box::new(List { ordered: false, items: vec![item("Mello"), item("nico9889")] })),
                }],
            })])
        );
    }

    /// Regression test for a real bug: a literal newline sitting *inside* a text node (as opposed to an
    /// actual `<br/>` tag) — the exact shape Qt's rich-text serializer emits as pure source formatting
    /// between a paragraph and a following `<ul>` — used to survive into the rendered text unconverted,
    /// showing up as an extra gap on top of the normal spacing between blocks.
    #[test]
    fn a_literal_newline_inside_a_text_node_collapses_to_a_single_space() {
        let doc = sanitize("Current visible channels: \n<ul><li>first</li></ul>");
        assert_eq!(
            doc,
            Document(vec![
                Block::Paragraph(vec![text("Current visible channels: ")]),
                Block::List(List { ordered: false, items: vec![item("first")] })
            ])
        );
    }

    #[test]
    fn allowed_scheme_link_is_kept() {
        let doc = sanitize(r#"<a href="https://example.com">click</a>"#);
        assert_eq!(
            doc,
            Document(vec![Block::Paragraph(vec![Inline::Link {
                href: "https://example.com".into(),
                runs: vec![TextRun::plain("click")]
            }])])
        );
    }

    #[test]
    fn every_documented_scheme_is_allowed() {
        for scheme in ALLOWED_LINK_SCHEMES {
            let html = format!(r#"<a href="{scheme}:target">x</a>"#);
            let Document(blocks) = sanitize(&html);
            let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
            assert!(matches!(&runs[0], Inline::Link { .. }), "scheme {scheme} should be allowed");
        }
    }

    #[test]
    fn disallowed_scheme_link_is_stripped_to_plain_text() {
        let doc = sanitize(r#"<a href="javascript:alert(1)"><b>evil</b></a>"#);
        // Formatting is stripped too (not just the href) — mirrors the original's whole-fragment reset.
        assert_eq!(doc, Document(vec![Block::Paragraph(vec![text("evil")])]));
    }

    #[test]
    fn relative_href_with_no_scheme_is_stripped() {
        let doc = sanitize(r#"<a href="/local/path">x</a>"#);
        assert_eq!(doc, Document(vec![Block::Paragraph(vec![text("x")])]));
    }

    #[test]
    fn headers_and_blockquote_and_code_block_are_parsed_as_blocks() {
        let doc = sanitize("<h2>Title</h2><blockquote>quoted</blockquote><pre>fn f() {\n    1\n}</pre>");
        assert_eq!(
            doc,
            Document(vec![
                Block::Header(2, vec![text("Title")]),
                Block::Blockquote(vec![text("quoted")]),
                Block::CodeBlock("fn f() {\n    1\n}".into()),
            ])
        );
    }

    #[test]
    fn header_level_beyond_six_is_clamped() {
        let doc = sanitize("<h1>ok</h1>");
        assert_eq!(doc, Document(vec![Block::Header(1, vec![text("ok")])]));
    }

    #[test]
    fn underline_and_formatting_written_as_css_are_recognized() {
        let run = |html: &str| match sanitize(html).0.as_slice() {
            [Block::Paragraph(inlines)] => match inlines.as_slice() {
                [Inline::Text(run)] => run.clone(),
                other => panic!("one text expected for {html}, got {other:?}"),
            },
            other => panic!("one paragraph expected for {html}, got {other:?}"),
        };
        let plain = TextRun::plain("a");
        assert_eq!(run("<u>a</u>"), TextRun { underline: true, ..plain.clone() });
        assert_eq!(run("<ins>a</ins>"), TextRun { underline: true, ..plain.clone() });
        let css = "<span style=\" FONT-WEIGHT:600; font-style: italic; text-decoration: underline line-through;\">a</span>";
        assert_eq!(run(css), TextRun { bold: true, italic: true, underline: true, strikethrough: true, ..plain.clone() });
        assert_eq!(run("<b><span style=\"font-weight:400\">a</span></b>"), plain);
        assert_eq!(run("<span style=\"font-weight:heavy; font-size:90pt; background:red\">a</span>"), plain);
    }

    #[test]
    fn a_typed_address_becomes_a_link_that_can_be_followed() {
        let same = |address: &str| assert_eq!(link_address(address).as_deref(), Some(address));
        same("https://example.org/a?b=c");
        same("mumble://example.org");
        same("mailto:a@example.org");
        assert_eq!(link_address(" example.org ").unwrap(), "https://example.org");
        assert_eq!(link_address("example.org:8080/a").unwrap(), "https://example.org:8080/a");
        for refused in ["", " ", "javascript:alert(1)", "file:///etc/passwd", "two words"] {
            assert_eq!(link_address(refused), None, "{refused}");
        }
    }

    #[test]
    fn fixed_spaces_are_kept_and_others_collapse() {
        assert_eq!(sanitize("a&nbsp;&nbsp;b \n c").to_plain_text(), "a  b c");
    }

    #[test]
    fn unsupported_tag_is_dropped_but_its_text_survives() {
        let doc = sanitize("<script>evil()</script><div>kept</div>");
        // <script> content is real text content to the parser (no JS execution anywhere in this
        // pipeline) — dropping the tag still surfaces the text, exactly like every other unknown tag.
        assert_eq!(doc, Document(vec![Block::Paragraph(vec![text("evil()")]), Block::Paragraph(vec![text("kept")])]));
    }

    #[test]
    fn valid_data_uri_image_decodes() {
        // A minimal 1x1 red PNG.
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
        let html = format!(r#"<img src="data:image/png;base64,{encoded}"/>"#);
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        match &runs[0] {
            Inline::Image(image) => {
                assert_eq!(image.mime, ImageMime::Png);
                assert_eq!(&*image.bytes, png_bytes);
            }
            other => panic!("expected an image, got {other:?}"),
        }
    }

    #[test]
    fn mumble_style_percent_encoded_line_wrapped_data_uri_decodes() {
        // Mirrors `Log::imageToImg` (`mumble/src/mumble/Log.cpp`): base64 the bytes, then percent-encode
        // each 72-character chunk (`QUrl::toPercentEncoding`) and join the chunks with a literal `\n` —
        // the original client (and any bot built the same way, e.g. STEP 5.1's "Now playing" bot
        // message screenshot) never emits plain, unwrapped base64. Regression test for a real bug: this
        // failed to decode at all before `decode_data_image` learned to reverse both transformations.
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let raw_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
        let wrapped = raw_b64
            .as_bytes()
            .chunks(72)
            .map(|chunk| percent_encoding::percent_encode(chunk, percent_encoding::NON_ALPHANUMERIC).to_string())
            .collect::<Vec<_>>()
            .join("\n");
        let html = format!(r#"<img src="data:image/png;base64,{wrapped}"/>"#);
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        match &runs[0] {
            Inline::Image(image) => {
                assert_eq!(image.mime, ImageMime::Png);
                assert_eq!(&*image.bytes, png_bytes);
            }
            other => panic!("expected an image, got {other:?}"),
        }
    }

    /// Regression test for a real bug, confirmed live against a "Now playing" bot's actual wire message
    /// (`RUST_LOG` capture): the bot emits an *unquoted* `src` attribute, `<img
    /// src=data:...payload/>`. `scraper`/`html5ever` (spec-compliant, unlike the original client's much
    /// more lenient `QTextDocument::setHtml`) has no special handling for `/` in the "attribute value
    /// (unquoted)" tokenizer state — only whitespace or `>` end it — so the self-closing `/` right
    /// before `>` gets absorbed into the attribute value itself, appending one spurious character to
    /// the payload and silently breaking the whole image (confirmed by inspecting the parsed attribute
    /// directly: `el.attr("src")` really does come back one `/` longer than the real payload).
    #[test]
    fn unquoted_src_attribute_with_an_absorbed_self_closing_slash_still_decodes() {
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
        let html = format!("<img src=data:image/png;base64,{encoded}/>");
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        match &runs[0] {
            Inline::Image(image) => {
                assert_eq!(image.mime, ImageMime::Png);
                assert_eq!(&*image.bytes, png_bytes);
            }
            other => panic!("expected an image, got {other:?}"),
        }
    }

    /// A payload that already decodes correctly and *legitimately* ends in `/` (an ordinary base64
    /// character, unrelated to any HTML attribute quoting) must not have it stripped — the
    /// unquoted-`src` fallback in `decode_data_image` only ever kicks in when the unmodified payload
    /// fails to decode on its own, never unconditionally.
    #[test]
    fn a_payload_legitimately_ending_in_a_slash_is_not_corrupted_by_the_fallback() {
        // The same minimal PNG as the other tests here, plus 3 trailing bytes (after IEND — harmless,
        // `image::guess_format`/`into_dimensions` only look at the header) chosen so the base64
        // encoding's last significant character is genuinely '/' (verified below, not assumed).
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82, 0x00, 0x00, 0x3F,
        ];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
        assert!(encoded.ends_with('/'), "test fixture must end in '/' to exercise this path: {encoded}");
        let html = format!(r#"<img src="data:image/png;base64,{encoded}"/>"#);
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        match &runs[0] {
            Inline::Image(image) => assert_eq!(&*image.bytes, png_bytes),
            other => panic!("expected an image, got {other:?}"),
        }
    }

    /// A minimal 1x1 red PNG, base64-encoded — shared by the image-in-link tests below.
    fn png_data_uri() -> String {
        let png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52, 0x00, 0x00,
            0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00, 0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00,
            0x0C, 0x49, 0x44, 0x41, 0x54, 0x08, 0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18,
            0xDD, 0x8D, 0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png_bytes);
        format!("data:image/png;base64,{encoded}")
    }

    /// Regression test for STEP 5.5: a real-world bot ("Now playing" notifications) wraps its
    /// thumbnail in `<a href="...video-url...">` — before this fix, `collect_text_runs` silently
    /// dropped the nested `<img>` (only text survives a link's content, see that function's doc), so
    /// the message rendered with no image at all despite the original Qt client showing it fine.
    #[test]
    fn image_wrapped_in_an_allowed_link_survives_with_the_link_attached() {
        let uri = png_data_uri();
        let html = format!(r#"<a href="https://example.com/video"><img src="{uri}"/></a>"#);
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        match &runs[0] {
            Inline::Image(image) => assert_eq!(image.link.as_deref(), Some("https://example.com/video")),
            other => panic!("expected an image, got {other:?}"),
        }
    }

    #[test]
    fn image_wrapped_in_a_link_with_surrounding_whitespace_still_survives() {
        // Some bots format their markup with newlines/indentation around the tag.
        let uri = png_data_uri();
        let html = format!("<a href=\"https://example.com/video\">\n  <img src=\"{uri}\"/>\n</a>");
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        assert!(matches!(&runs[0], Inline::Image(_)), "expected an image, got {:?}", runs[0]);
    }

    /// Documents the deliberately scoped behavior: a link with an image *and* real text content falls
    /// back to the pre-existing plain-link handling (image dropped) rather than trying to interleave
    /// an image with a link's text runs — no observed real-world message needs that.
    #[test]
    fn link_with_image_and_other_text_falls_back_to_a_plain_link_without_the_image() {
        let uri = png_data_uri();
        let html = format!(r#"<a href="https://example.com"><img src="{uri}"/>caption</a>"#);
        let Document(blocks) = sanitize(&html);
        let Block::Paragraph(runs) = &blocks[0] else { panic!("expected a paragraph") };
        assert_eq!(runs, &vec![Inline::Link { href: "https://example.com".into(), runs: vec![TextRun::plain("caption")] }]);
    }

    #[test]
    fn non_data_uri_image_is_dropped() {
        let doc = sanitize(r#"<img src="https://evil.example/track.png"/>"#);
        assert_eq!(doc, Document::default());
    }

    #[test]
    fn a_damaged_payload_is_dropped() {
        assert_eq!(sanitize(r#"<img src="data:image/png;base64,not-valid-base64!!!"/>"#), Document::default());
    }

    #[test]
    fn an_image_with_a_side_too_long_is_dropped() {
        for (width, height, accepted) in [(4096, 1, true), (1, 4096, true), (4097, 1, false), (1, 4097, false)] {
            let encoded = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, png(width, height));
            let document = sanitize(&format!(r#"<img src="data:image/png;base64,{encoded}"/>"#));
            assert_eq!(!document.0.is_empty(), accepted, "{width}x{height}");
        }
    }

    #[test]
    fn a_colour_that_is_not_ascii_is_ignored() {
        for color in ["#é1", "#a€bc", "#é", "#ééé", "rgb(é,1,2)", "é"] {
            let html = format!(r#"<span style="color:{color}">a</span>"#);
            assert_eq!(sanitize(&html), Document(vec![Block::Paragraph(vec![text("a")])]), "{color}");
        }
    }

    #[test]
    fn an_animation_is_kept_only_if_its_frames_fit_in_memory() {
        // A few seconds of an ordinary size.
        let decoded = check_image(&gif(480, 270, 100)).expect("an ordinary animation is accepted").decoded_bytes;
        assert_eq!(decoded, 480 * 270 * 4 * 100);
        // A few kilobytes that would take 1.6 GB.
        assert_eq!(check_image(&gif(2048, 2048, 100)), None);
        assert_eq!(check_image(&webp(2048, 2048, 100)), None);
        assert_eq!(check_image(&webp(480, 270, 100)).map(|image| image.decoded_bytes), Some(decoded));
    }
}
