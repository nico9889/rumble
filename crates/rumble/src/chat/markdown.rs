//! Markdown → HTML compose engine, a Rust port of the original Qt client's `Markdown::markdownToHtml`
//! (`mumble/src/mumble/Markdown.cpp`), used for the "Enter" send path (PLAN.md STEP 5). Output is the
//! HTML string that goes over the wire as `TextMessage.message` — the same format every other
//! Mumble-ecosystem client expects and produces.
//!
//! Algorithm: a single left-to-right scan over the source with a position cursor. At each position, the
//! constructs below are tried **in priority order**, anchored exactly at that position (must match
//! starting there, not merely somewhere ahead) — the first to match wins, its captured inner text is
//! HTML-escaped verbatim and never re-scanned for nested Markdown, and the cursor advances past the
//! *source* span consumed. Note bold/italic/strikethrough's captures (`[^*]+`/`[^~]+`) exclude their own
//! delimiter character, so e.g. `**bold *italic* text**` does *not* bold-match at all (no `**` closes
//! immediately after "bold " — only a single `*` does) and instead falls through to per-character
//! escaping interleaved with italic matches on the two `*italic*`-shaped spans — a faithful port of the
//! original's own regexes, including this non-obvious edge case (see `nested_asterisks_inside_bold_dont_nest_but_still_parse_as_italic_spans` below).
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
//! content is *not* recursively re-scanned for other Markdown (matches this module's existing header/
//! blockquote precedent, neither of which support nested inline formatting either) — kept simple and
//! consistent rather than a special case just for lists.

use std::sync::LazyLock;

use regex::Regex;

use super::escape::html_escape;

static HEADER_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(#+) (.*)").unwrap());
static LINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\[([^\]\[]+)\]\(([^)]+)\)").unwrap());
static BOLD_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*\*([^*]+)\*\*").unwrap());
static ITALIC_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^\*([^*]+)\*").unwrap());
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

/// Tries `re` anchored at `rest`'s start; on a match, wraps capture group 1 in `<tag>...</tag>`
/// (HTML-escaped) and advances `pos` past the whole match. Shared by bold/italic/strikethrough/
/// inline-code below, which are otherwise identical "wrap the whole match in one tag" constructs,
/// differing only in which regex/tag name they use.
fn try_wrap(rest: &str, re: &Regex, tag: &str, out: &mut String, pos: &mut usize) -> bool {
    let Some(caps) = re.captures(rest) else { return false };
    out.push_str(&format!("<{tag}>{}</{tag}>", html_escape(&caps[1])));
    *pos += caps.get(0).unwrap().end();
    true
}

/// Tries to consume a run of one or more consecutive [`LIST_ITEM_LINE_RE`] lines starting at `rest`
/// (which must already be at a line start — checked by the caller). Returns the emitted `<ul>` HTML and
/// how many bytes of `rest` were consumed — deliberately *not* including a trailing `\n` after the last
/// item, so the caller's own newline-to-`<br/>` handling stays uniform for whatever follows the list.
fn try_parse_list(rest: &str) -> Option<(String, usize)> {
    let mut lines: Vec<(usize, &str)> = Vec::new();
    let mut pos = 0usize;
    while let Some(caps) = LIST_ITEM_LINE_RE.captures(&rest[pos..]) {
        let matched_len = caps.get(0).unwrap().end();
        let indent = caps[1].len();
        let content = caps.get(2).unwrap().as_str();
        lines.push((indent, content));
        pos += matched_len;

        // Only fold the following line into this same list if it's *also* a list-item line — otherwise
        // leave the separating `\n` for the normal scan to process.
        match rest[pos..].strip_prefix('\n') {
            Some(after_nl) if LIST_ITEM_LINE_RE.is_match(after_nl) => pos += 1,
            _ => break,
        }
    }
    if lines.is_empty() {
        return None;
    }
    Some((build_nested_list_html(&lines), pos))
}

/// Builds nested `<ul><li>...</li></ul>` HTML from a flat `(indent, content)` sequence, using an
/// indent-tracking stack — the same well-known algorithm real indent-based list parsers use. `lines` is
/// never empty (checked by the only caller, [`try_parse_list`]).
fn build_nested_list_html(lines: &[(usize, &str)]) -> String {
    let mut out = format!("<ul><li>{}", html_escape(lines[0].1));
    let mut stack: Vec<usize> = vec![lines[0].0];
    for &(indent, content) in &lines[1..] {
        if indent > *stack.last().expect("stack always has at least the root level") {
            // Deeper than the previous item: that item becomes this one's parent — its own `<li>`
            // stays open (not closed here), wrapping a freshly opened nested `<ul>`.
            stack.push(indent);
            out.push_str("<ul>");
        } else {
            // Same depth or shallower: close the previous item's `<li>`, then for every level we're
            // popping out of, also close that level's `<ul>` *and* the parent `<li>` that owned it
            // (mirrors the closing sequence below, done once per level instead of once at the end).
            out.push_str("</li>");
            while stack.len() > 1 && indent < *stack.last().expect("just checked len() > 1") {
                stack.pop();
                out.push_str("</ul></li>");
            }
        }
        out.push_str("<li>");
        out.push_str(&html_escape(content));
    }
    // Close the innermost still-open `<li>`, then unwind every remaining nested level the same way
    // (`</ul></li>`) except the outermost, which has no parent `<li>` above it to close.
    out.push_str("</li>");
    while stack.len() > 1 {
        stack.pop();
        out.push_str("</ul></li>");
    }
    out.push_str("</ul>");
    out
}

pub fn markdown_to_html(source: &str) -> String {
    let mut out = String::new();
    let bytes = source.as_bytes();
    let mut pos = 0usize;

    while pos < source.len() {
        let at_line_start = pos == 0 || bytes[pos - 1] == b'\n';
        let rest = &source[pos..];

        if at_line_start {
            if let Some(caps) = HEADER_RE.captures(rest) {
                let level = caps[1].len().clamp(1, 6);
                out.push_str(&format!("<h{level}>{}</h{level}>", html_escape(&caps[2])));
                pos += caps.get(0).unwrap().end();
                continue;
            }
            if let Some((html, consumed)) = try_parse_list(rest) {
                out.push_str(&html);
                pos += consumed;
                continue;
            }
        }

        if let Some(caps) = LINK_RE.captures(rest) {
            let label = html_escape(&caps[1]);
            let mut href = caps[2].to_string();
            if !href.to_ascii_lowercase().starts_with("http") {
                href = format!("http://{href}");
            }
            out.push_str(&format!(r#"<a href="{}">{label}</a>"#, html_escape(&href)));
            pos += caps.get(0).unwrap().end();
            continue;
        }

        if try_wrap(rest, &BOLD_RE, "b", &mut out, &mut pos) {
            continue;
        }

        if try_wrap(rest, &ITALIC_RE, "i", &mut out, &mut pos) {
            continue;
        }

        if try_wrap(rest, &STRIKETHROUGH_RE, "s", &mut out, &mut pos) {
            continue;
        }

        if at_line_start {
            if let Some(m) = BLOCKQUOTE_RE.find(rest) {
                let content = m
                    .as_str()
                    .lines()
                    .map(|line| line.strip_prefix("> ").unwrap_or(line))
                    .collect::<Vec<_>>()
                    .join("\n");
                out.push_str(&format!("<div><i>{}</i></div>", html_escape(&content).replace('\n', "<br/>")));
                pos += m.end();
                continue;
            }
        }

        if let Some(caps) = CODE_BLOCK_RE.captures(rest) {
            // Trim a leading linebreak (the one right after the opening fence's language tag, if any)
            // and trailing whitespace (typically the linebreak right before the closing fence) — matches
            // the original trimming the same way, and falls through to try other constructs (same as the
            // original returning `false`) if that leaves nothing, rather than emitting an empty `<pre>`.
            let code = caps[1].trim_start_matches(['\n', '\r']).trim_end();
            if !code.is_empty() {
                let shielded = html_escape(code).replace('\n', CODE_NEWLINE_PLACEHOLDER);
                out.push_str(&format!("<pre>{shielded}</pre>"));
                pos += caps.get(0).unwrap().end();
                continue;
            }
        }

        if try_wrap(rest, &INLINE_CODE_RE, "code", &mut out, &mut pos) {
            continue;
        }

        if let Some(m) = AUTOLINK_RE.find(rest) {
            let matched = m.as_str();
            let href = if matched.to_ascii_lowercase().starts_with("www.") { format!("https://{matched}") } else { matched.to_string() };
            out.push_str(&format!(r#"<a href="{}">{}</a>"#, html_escape(&href), html_escape(matched)));
            pos += m.end();
            continue;
        }

        if let Some(caps) = ESCAPE_RE.captures(rest) {
            out.push_str(&html_escape(&caps[1]));
            pos += caps.get(0).unwrap().end();
            continue;
        }

        let ch = rest.chars().next().expect("pos < source.len() guarantees at least one char remains");
        out.push_str(&html_escape(&ch.to_string()));
        pos += ch.len_utf8();
    }

    let with_breaks = out.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "<br/>");
    with_breaks.replace(CODE_NEWLINE_PLACEHOLDER, "\n")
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
    fn nested_asterisks_inside_bold_dont_nest_but_still_parse_as_italic_spans() {
        // `[^*]+` inside bold's `**...**` excludes `*` itself, so the outer `**` never closes right
        // after "bold " — the `**` prefix falls through to a literal escaped `*` for its first char, then
        // matches italic's `\*([^*]+)\*` for the rest, exactly as the original's own regex would.
        assert_eq!(markdown_to_html("**bold *italic* text**"), "*<i>bold </i>italic<i> text</i>*");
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
