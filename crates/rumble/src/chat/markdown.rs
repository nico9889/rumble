//! Markdown → HTML compose engine, a Rust port of the original Qt client's `Markdown::markdownToHtml`
//! (`mumble/src/mumble/Markdown.cpp`), used for the "Enter" send path (PLAN.md STEP 5). Output is the
//! HTML string that goes over the wire as `TextMessage.message` — the same format every other
//! Mumble-ecosystem client expects and produces.
//!
//! Algorithm: a single left-to-right scan over the source with a position cursor. At each position, the
//! constructs below are tried **in priority order**, anchored exactly at that position (must match
//! starting there, not merely somewhere ahead) — the first to match wins, its captured inner text is
//! HTML-escaped verbatim and never re-scanned for nested Markdown, and the cursor advances past the
//! *source* span consumed.
//! If nothing matches, the one character at the cursor is HTML-escaped and the cursor advances by one.
//! This produces the same observable output as the original's in-place-buffer/regex-replace algorithm
//! without needing to replicate its "don't re-scan already-emitted HTML" bookkeeping — that bookkeeping
//! is an artifact of mutating one buffer in place; scanning the *source* with a separate output buffer
//! sidesteps the need for it entirely.
//!
//! **Deviation from the original (intentional, recorded in PLAN.md)**: after the scan, the original
//! requires *two* consecutive line breaks (a blank line) to produce a `<br/>`, silently dropping a lone
//! `\n` — a blank-line-only-for-linebreak convention widely considered unintuitive. This port converts
//! *every* line break to `<br/>`. Fenced code blocks are shielded from this pass (their newlines are
//! swapped for a placeholder during the scan and restored after) so code formatting isn't affected
//! either way.
//!
//! **Second deviation, a genuinely new feature beyond the original, not a parity fix (explicit user
//! request)**: `* item` at the start of a line composes a list (nested by indentation — two spaces per
//! level, matching common Markdown convention), emitting real `<ul>`/`<li>` HTML that `chat::sanitize`'s
//! own `Block::List` support (added first, for *receiving* a list — neither this composer nor the
//! original's own `Markdown.cpp`/`RichTextEditor` could produce one before) now renders correctly,
//! nested sublists included. **Verified this is a genuine gap, not something to avoid recreating**:
//! `Markdown.cpp`'s own italic regex is `\*([^*]+)\*`, byte-for-byte identical to this port's
//! `ITALIC_RE` — the original has the exact same ambiguity (`* line one\n  * line two` misparses as
//! italic spanning both lines) and no list syntax at all to disambiguate it with. The marker requires a
//! space right after the `*` (`"* "`, not just `"*"`) specifically so it never collides with italic
//! (`*word*` has no space after the opening `*`) — the one heuristic that lets both coexist. List item
//! content was at first not read for other Markdown.
//!
//! **Third deviation (STEP 9.23, `planning/WP-R10-writing-messages.md`):** bold, italic and strikethrough work inside each
//! other, `***word***` is bold and italic, and headings, list items and quotations are read for formatting too. The
//! formatting bar needs all of it. A link keeps any scheme it has; the original writes `http://` before `mumble://`.
//!
//! [`read`] also gives the styles of the source, from the same scan as the HTML: the text field shows as bold exactly
//! what is sent as bold.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::escape::html_escape;

static HEADER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#+) (.*)").unwrap());
static LINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[([^\]\[]+)\]\(([^)]+)\)").unwrap());
static BOLD_ITALIC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*{3}([^*]+)\*{3}").unwrap());
static BOLD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*\*((?:[^*]|\*[^*]+\*)+)\*\*").unwrap());
static ITALIC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*((?:[^*]|\*\*[^*]+\*\*)+)\*").unwrap());
static STRIKETHROUGH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^~~([^~]+)~~").unwrap());
static BLOCKQUOTE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(?:> [^\n]*)(?:\n> [^\n]*)*").unwrap());
static CODE_BLOCK_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)^```[^\n]*\n(.*?)```(?:\r\n|\n|\r)?").unwrap());
static INLINE_CODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^`([^`\n]+)`").unwrap());
static AUTOLINK_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:[a-zA-Z]+://|[wW][wW][wW]\.)(?:[A-Za-z0-9\-._~:/?#\[\]@!$&'()*+,;=]|%[a-fA-F0-9]{2})+").unwrap()
});
static ESCAPE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\\(.)").unwrap());
/// A single list-item line: optional leading whitespace (its length is the nesting depth), a literal
/// `*`, then a mandatory space before the content — the space is what keeps this from colliding with
/// `ITALIC_RE` (`*word*` has no space right after the opening `*`), not anchored beyond one line since
/// `.` doesn't match `\n`.
static LIST_ITEM_LINE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^([ \t]*)\* (.*)").unwrap());

/// Unlikely to occur in real chat text — swapped in for a fenced code block's internal newlines during
/// the scan, and back out for literal `\n` right before returning, so the final newline pass (which
/// turns every other `\n` into `<br/>`) can't touch code formatting.
const CODE_NEWLINE_PLACEHOLDER: &str = "\u{0}RUMBLE_CODE_NL\u{0}";

/// How a part of the source looks once it is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MarkdownStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub link: bool,
    /// Bold because of where it stands, not because of characters around it.
    pub heading: bool,
    /// Italic for the same reason.
    pub quote: bool,
    /// The characters that make the formatting and are not sent.
    pub syntax: bool,
}

/// Markdown read once, for the message that is sent and for the text field that shows how it will look.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Markdown {
    pub html: String,
    /// The parts of the source that do not look plain, in order and without overlaps.
    pub styles: Vec<(Range<usize>, MarkdownStyle)>,
}

pub fn markdown_to_html(source: &str) -> String {
    read(source).html
}

pub fn read(source: &str) -> Markdown {
    let mut reader = Reader { source, out: String::new(), styles: Vec::new() };
    let mut pos = 0;
    while pos < source.len() {
        let at_line_start = pos == 0 || source.as_bytes()[pos - 1] == b'\n';
        let block = if at_line_start { reader.line_block(pos) } else { None };
        pos = match block.or_else(|| reader.code_block(pos)) {
            Some(end) => end,
            None => reader.inline(pos, source.len()),
        };
    }
    let with_breaks = reader.out.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "<br/>");
    Markdown { html: with_breaks.replace(CODE_NEWLINE_PLACEHOLDER, "\n"), styles: reader.styles }
}

/// Every method that reads takes where to start and gives where it ended.
struct Reader<'src> {
    source: &'src str,
    out: String,
    styles: Vec<(Range<usize>, MarkdownStyle)>,
}

impl Reader<'_> {
    fn style(&mut self, range: Range<usize>, style: MarkdownStyle) {
        if style == MarkdownStyle::default() || range.is_empty() {
            return;
        }
        match self.styles.last_mut() {
            Some((last, last_style)) if last.end == range.start && *last_style == style => last.end = range.end,
            _ => self.styles.push((range, style)),
        }
    }

    fn syntax(&mut self, range: Range<usize>) {
        self.style(range, MarkdownStyle { syntax: true, ..Default::default() });
    }

    /// Writes a part of the source as it is.
    fn text(&mut self, range: Range<usize>, style: MarkdownStyle) {
        self.out.push_str(&html_escape(&self.source[range.clone()]));
        self.style(range, style);
    }

    /// A heading, a list or a quotation.
    fn line_block(&mut self, pos: usize) -> Option<usize> {
        let rest = &self.source[pos..];
        if let Some(caps) = HEADER_RE.captures(rest) {
            let level = caps[1].len().clamp(1, 6);
            let end = pos + caps[0].len();
            let content = end - caps[2].len();
            self.syntax(pos..content);
            self.out.push_str(&format!("<h{level}>"));
            self.inline_all(content..end, MarkdownStyle { heading: true, ..Default::default() });
            self.out.push_str(&format!("</h{level}>"));
            return Some(end);
        }
        self.list(pos).or_else(|| self.quote(pos))
    }

    /// One or more consecutive [`LIST_ITEM_LINE_RE`] lines. Ends before the line break after the last item, so that what
    /// follows is read like any other text.
    ///
    /// Nested by indentation, with a stack of the levels that are open.
    fn list(&mut self, start: usize) -> Option<usize> {
        let mut levels: Vec<usize> = Vec::new();
        let mut pos = start;
        let end = loop {
            let caps = LIST_ITEM_LINE_RE.captures(&self.source[pos..])?;
            let indent = caps[1].len();
            let end = pos + caps[0].len();
            let content = end - caps[2].len();
            if levels.last().is_none_or(|level| indent > *level) {
                // The item before stays open around the list that starts here.
                levels.push(indent);
                self.out.push_str("<ul>");
            } else {
                self.out.push_str("</li>");
                while levels.len() > 1 && levels.last().is_some_and(|level| indent < *level) {
                    levels.pop();
                    self.out.push_str("</ul></li>");
                }
            }
            self.out.push_str("<li>");
            self.syntax(pos + indent..content);
            self.inline_all(content..end, MarkdownStyle::default());
            match self.source[end..].strip_prefix('\n') {
                Some(next) if LIST_ITEM_LINE_RE.is_match(next) => pos = end + 1,
                _ => break end,
            }
        };
        self.out.push_str("</li>");
        self.out.push_str(&"</ul></li>".repeat(levels.len() - 1));
        self.out.push_str("</ul>");
        Some(end)
    }

    fn quote(&mut self, start: usize) -> Option<usize> {
        let end = start + BLOCKQUOTE_RE.find(&self.source[start..])?.end();
        self.out.push_str("<div><i>");
        let mut pos = start;
        for line in self.source[start..end].split_inclusive('\n') {
            if pos > start {
                self.out.push_str("<br/>");
            }
            let content = pos + "> ".len();
            self.syntax(pos..content);
            let content_end = pos + line.trim_end_matches(['\r', '\n']).len();
            self.inline_all(content..content_end, MarkdownStyle { quote: true, ..Default::default() });
            pos += line.len();
        }
        self.out.push_str("</i></div>");
        Some(end)
    }

    fn code_block(&mut self, pos: usize) -> Option<usize> {
        let caps = CODE_BLOCK_RE.captures(&self.source[pos..])?;
        let inner = caps.get(1).expect("the group is not optional");
        // The line breaks beside the fences are not part of the code.
        let from_start = inner.as_str().trim_start_matches(['\n', '\r']);
        let code = from_start.trim_end();
        // An empty one is left as it was written, as in the original.
        if code.is_empty() {
            return None;
        }
        let code_start = pos + inner.end() - from_start.len();
        let (code_end, end) = (code_start + code.len(), pos + caps[0].len());
        self.syntax(pos..code_start);
        self.out.push_str(&format!("<pre>{}</pre>", html_escape(code).replace('\n', CODE_NEWLINE_PLACEHOLDER)));
        self.style(code_start..code_end, MarkdownStyle { code: true, ..Default::default() });
        self.syntax(code_end..end);
        Some(end)
    }

    fn inline_all(&mut self, range: Range<usize>, style: MarkdownStyle) {
        let mut pos = range.start;
        while pos < range.end {
            pos = self.inline_styled(pos, range.end, style);
        }
    }

    fn inline(&mut self, pos: usize, end: usize) -> usize {
        self.inline_styled(pos, end, MarkdownStyle::default())
    }

    /// One piece of a line, the first of these that fits: link, emphasis, code, address, escaped character, character.
    fn inline_styled(&mut self, pos: usize, end: usize, style: MarkdownStyle) -> usize {
        let rest = &self.source[pos..end];
        if let Some(caps) = LINK_RE.captures(rest) {
            let end = pos + caps[0].len();
            let label = pos + 1..pos + 1 + caps[1].len();
            self.out.push_str(&format!(r#"<a href="{}">"#, html_escape(&with_scheme(&caps[2]))));
            self.syntax(pos..label.start);
            self.text(label.clone(), MarkdownStyle { link: true, ..style });
            self.out.push_str("</a>");
            self.syntax(label.end..end);
            return end;
        }
        if let Some(end) = self.emphasis(pos, end, style) {
            return end;
        }
        if let Some(caps) = INLINE_CODE_RE.captures(rest) {
            let end = pos + caps[0].len();
            self.syntax(pos..pos + 1);
            self.out.push_str("<code>");
            self.text(pos + 1..end - 1, MarkdownStyle { code: true, ..style });
            self.out.push_str("</code>");
            self.syntax(end - 1..end);
            return end;
        }
        if let Some(found) = AUTOLINK_RE.find(rest) {
            let address = found.as_str();
            let href = if address.to_ascii_lowercase().starts_with("www.") { format!("https://{address}") } else { address.to_string() };
            self.out.push_str(&format!(r#"<a href="{}">"#, html_escape(&href)));
            self.text(pos..pos + address.len(), MarkdownStyle { link: true, ..style });
            self.out.push_str("</a>");
            return pos + address.len();
        }
        if let Some(caps) = ESCAPE_RE.captures(rest) {
            let end = pos + caps[0].len();
            self.syntax(pos..pos + 1);
            self.text(pos + 1..end, style);
            return end;
        }
        let end = pos + rest.chars().next().map_or(1, char::len_utf8);
        self.text(pos..end, style);
        end
    }

    /// Bold, italic and strikethrough, which may stand inside each other. Everything else inside stays as written.
    fn emphasis(&mut self, pos: usize, end: usize, style: MarkdownStyle) -> Option<usize> {
        let rest = &self.source[pos..end];
        let kinds = [
            (&BOLD_ITALIC_RE, "<b><i>", "</i></b>", MarkdownStyle { bold: true, italic: true, ..style }),
            (&BOLD_RE, "<b>", "</b>", MarkdownStyle { bold: true, ..style }),
            (&ITALIC_RE, "<i>", "</i>", MarkdownStyle { italic: true, ..style }),
            (&STRIKETHROUGH_RE, "<s>", "</s>", MarkdownStyle { strikethrough: true, ..style }),
        ];
        let (end, inner, open, close, style) = kinds.into_iter().find_map(|(re, open, close, style)| {
            let inner = re.captures(rest)?.get(1)?;
            // The same characters stand on both sides.
            Some((pos + inner.end() + inner.start(), pos + inner.start()..pos + inner.end(), open, close, style))
        })?;
        self.syntax(pos..inner.start);
        self.out.push_str(open);
        let mut at = inner.start;
        while at < inner.end {
            at = self.emphasis(at, inner.end, style).unwrap_or_else(|| {
                let end = at + self.source[at..].chars().next().map_or(1, char::len_utf8);
                self.text(at..end, style);
                end
            });
        }
        self.out.push_str(close);
        self.syntax(inner.end..end);
        Some(end)
    }
}

/// The address of a written link. Without a scheme it is a web page, as in the original.
fn with_scheme(address: &str) -> String {
    if address.contains("://") || address.to_ascii_lowercase().starts_with("mailto:") {
        address.to_string()
    } else {
        format!("http://{address}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bold_italic_strikethrough() {
        assert_eq!(markdown_to_html("**bold**"), "<b>bold</b>");
        assert_eq!(markdown_to_html("*italic*"), "<i>italic</i>");
        assert_eq!(markdown_to_html("~~gone~~"), "<s>gone</s>");
    }

    #[test]
    fn italic_stands_inside_bold_deviation_from_original() {
        // The original gives `*<i>bold </i>italic<i> text</i>*`.
        assert_eq!(markdown_to_html("**bold *italic* text**"), "<b>bold <i>italic</i> text</b>");
    }

    #[test]
    fn headers_one_through_six() {
        assert_eq!(markdown_to_html("# Title"), "<h1>Title</h1>");
        assert_eq!(markdown_to_html("###### Deep"), "<h6>Deep</h6>");
    }

    #[test]
    fn header_only_recognized_at_line_start() {
        assert_eq!(markdown_to_html("not a # header"), "not a # header");
    }

    #[test]
    fn link_gets_http_prefix_when_missing() {
        assert_eq!(markdown_to_html("[site](example.com)"), r#"<a href="http://example.com">site</a>"#);
        assert_eq!(markdown_to_html("[site](https://example.com)"), r#"<a href="https://example.com">site</a>"#);
    }

    #[test]
    fn inline_code_and_fenced_code_block() {
        assert_eq!(markdown_to_html("`x = 1`"), "<code>x = 1</code>");
        // Newlines inside a fenced block stay literal `\n` (shielded from the `<br/>` pass) — `ui::chat`
        // renders `Block::CodeBlock` as preformatted text, not HTML, so no `<br/>` markup belongs here.
        assert_eq!(markdown_to_html("```\nfn f() {\n    1\n}\n```"), "<pre>fn f() {\n    1\n}</pre>");
    }

    #[test]
    fn fenced_code_block_is_not_markdown_processed() {
        assert_eq!(markdown_to_html("```\n**not bold**\n```"), "<pre>**not bold**</pre>");
    }

    #[test]
    fn blockquote_single_and_multi_line() {
        assert_eq!(markdown_to_html("> quoted"), "<div><i>quoted</i></div>");
        assert_eq!(markdown_to_html("> line one\n> line two"), "<div><i>line one<br/>line two</i></div>");
    }

    #[test]
    fn autolink_scheme_and_www() {
        assert_eq!(
            markdown_to_html("see https://example.com/path"),
            r#"see <a href="https://example.com/path">https://example.com/path</a>"#
        );
        assert_eq!(
            markdown_to_html("see www.example.com"),
            r#"see <a href="https://www.example.com">www.example.com</a>"#
        );
    }

    #[test]
    fn escaped_char_defeats_markdown() {
        assert_eq!(markdown_to_html(r"\*\*not bold\*\*"), "**not bold**");
    }

    #[test]
    fn html_special_chars_are_escaped_in_plain_text() {
        assert_eq!(markdown_to_html("<script>&"), "&lt;script&gt;&amp;");
    }

    #[test]
    fn single_newline_becomes_a_line_break_deviation_from_original() {
        assert_eq!(markdown_to_html("line one\nline two"), "line one<br/>line two");
    }

    #[test]
    fn full_message_combines_constructs() {
        assert_eq!(
            markdown_to_html("**hello** *world*, see [docs](example.com)"),
            r#"<b>hello</b> <i>world</i>, see <a href="http://example.com">docs</a>"#
        );
    }

    // -- Markdown lists (new feature beyond the original, explicit user request) --------------------

    #[test]
    fn a_single_asterisk_item_becomes_a_one_item_list() {
        assert_eq!(markdown_to_html("* only item"), "<ul><li>only item</li></ul>");
    }

    #[test]
    fn sibling_items_at_the_same_depth_stay_flat() {
        assert_eq!(markdown_to_html("* a\n* b\n* c"), "<ul><li>a</li><li>b</li><li>c</li></ul>");
    }

    /// The user's own reported example: a two-space-indented second line nests under the first.
    #[test]
    fn a_more_indented_line_nests_under_the_previous_item() {
        assert_eq!(
            markdown_to_html("* primo livello\n  * secondo livello"),
            "<ul><li>primo livello<ul><li>secondo livello</li></ul></li></ul>"
        );
    }

    /// After a nested item, returning to the outer depth closes the sublist and continues as a sibling
    /// of the *first* item, not a sibling of the nested one.
    #[test]
    fn returning_to_a_shallower_depth_closes_the_sublist_and_continues_as_an_outer_sibling() {
        assert_eq!(
            markdown_to_html("* a\n  * a1\n* b"),
            "<ul><li>a<ul><li>a1</li></ul></li><li>b</li></ul>"
        );
    }

    /// A plain `*word*` (no space after the opening `*`) must keep working as italic, unaffected by the
    /// new list-marker detection — the mandatory space in `LIST_ITEM_LINE_RE` is exactly what keeps
    /// these from colliding.
    #[test]
    fn italic_with_no_space_after_the_asterisk_is_unaffected_by_list_detection() {
        assert_eq!(markdown_to_html("*world*"), "<i>world</i>");
    }

    /// A list followed by more content on the next (non-list) line: the list's own closing tags must
    /// leave the separating newline for the normal scan to turn into a `<br/>`, not swallow it.
    #[test]
    fn content_after_a_list_still_gets_its_own_line_break() {
        assert_eq!(markdown_to_html("* item\nafter"), "<ul><li>item</li></ul><br/>after");
    }

    /// End-to-end: the exact HTML this module composes for a nested list must round-trip through
    /// `chat::sanitize` (the *receiving* side, which learned to parse a nested `<ul>` first) back into
    /// the matching `Document` structure — proving the two halves of this feature actually connect,
    /// not just that each one's own unit tests pass in isolation.
    /// The source with each styled part as `[letters:text]`; `.` stands for the characters that are not sent.
    fn shown(source: &str) -> String {
        let mut out = String::new();
        let mut pos = 0;
        for (range, style) in read(source).styles {
            assert!(range.start >= pos, "parts are in order: {source:?}");
            let flags = [
                (style.bold, 'b'),
                (style.italic, 'i'),
                (style.strikethrough, 's'),
                (style.code, 'c'),
                (style.link, 'l'),
                (style.syntax, '.'),
            ];
            let letters: String = flags.iter().filter(|(on, _)| *on).map(|(_, letter)| letter).collect();
            out.push_str(&format!("{}[{letters}:{}]", &source[pos..range.start], &source[range.clone()]));
            pos = range.end;
        }
        out + &source[pos..]
    }

    #[test]
    fn emphasis_stands_inside_emphasis() {
        for (source, html, styles) in [
            ("***a***", "<b><i>a</i></b>", "[.:***][bi:a][.:***]"),
            ("~~x **b** *i*~~", "<s>x <b>b</b> <i>i</i></s>", "[.:~~][s:x ][.:**][bs:b][.:**][s: ][.:*][is:i][.:*~~]"),
            ("**~~a~~**", "<b><s>a</s></b>", "[.:**~~][bs:a][.:~~**]"),
            ("**a *b***", "<b>a <i>b</i></b>", "[.:**][b:a ][.:*][bi:b][.:***]"),
            ("*a **b** c*", "<i>a <b>b</b> c</i>", "[.:*][i:a ][.:**][bi:b][.:**][i: c][.:*]"),
            ("***a* b**", "<b><i>a</i> b</b>", "[.:***][bi:a][.:*][b: b][.:**]"),
            ("***a** b*", "<i><b>a</b> b</i>", "[.:***][bi:a][.:**][i: b][.:*]"),
        ] {
            assert_eq!((markdown_to_html(source).as_str(), shown(source).as_str()), (html, styles));
        }
    }

    #[test]
    fn headings_lists_and_quotations_may_hold_formatting() {
        assert_eq!(markdown_to_html("# a **b**"), "<h1>a <b>b</b></h1>");
        assert_eq!(markdown_to_html("* *a*\n* `b`"), "<ul><li><i>a</i></li><li><code>b</code></li></ul>");
        assert_eq!(markdown_to_html("> a\n> **b**"), "<div><i>a<br/><b>b</b></i></div>");
        assert_eq!(shown("* *a*"), "[.:* *][i:a][.:*]");
    }

    #[test]
    fn a_link_keeps_the_scheme_it_has() {
        assert_eq!(markdown_to_html("[a](mumble://b)"), r#"<a href="mumble://b">a</a>"#);
        assert_eq!(markdown_to_html("[a](mailto:b@c)"), r#"<a href="mailto:b@c">a</a>"#);
    }

    #[test]
    fn the_styles_fall_on_what_is_sent_with_them() {
        for (source, styles) in [
            ("plain * text", "plain * text"),
            ("è **ù** z", "è [.:**][b:ù][.:**] z"),
            ("[a](b) www.c.d", "[.:[][l:a][.:](b)] [l:www.c.d]"),
            ("```rs\n**x**\n```\nz", "[.:```rs\n][c:**x**][.:\n```\n]z"),
            (r"\*a*", r"[.:\]*a*"),
            ("**a\nb**", "[.:**][b:a\nb][.:**]"),
        ] {
            assert_eq!(shown(source), styles);
        }
    }

    #[test]
    fn a_composed_nested_list_sanitizes_back_into_the_matching_document() {
        use crate::chat::model::{Block, Document, Inline, List, ListItem, TextRun};
        use crate::chat::sanitize::sanitize;

        let html = markdown_to_html("* primo livello\n  * secondo livello");
        let doc = sanitize(&html);

        assert_eq!(
            doc,
            Document(vec![Block::List(List {
                ordered: false,
                items: vec![ListItem {
                    inlines: vec![Inline::Text(TextRun::plain("primo livello"))],
                    sublist: Some(Box::new(List {
                        ordered: false,
                        items: vec![ListItem { inlines: vec![Inline::Text(TextRun::plain("secondo livello"))], sublist: None }],
                    })),
                }],
            })])
        );
    }
}
