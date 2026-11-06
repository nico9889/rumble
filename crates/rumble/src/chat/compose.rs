//! Plain-text send path ("Ctrl+Enter" in the original, no Markdown processing at all) — a Rust port of
//! `ChatbarTextEdit`'s `plainText=true` branch (`mumble/src/mumble/MainWindow.cpp`): HTML-escape the
//! literal text, turn every line break into `<br/>`, and turn every space into `&nbsp;` so the receiving
//! client's HTML renderer doesn't collapse runs of whitespace.
//!
//! Unlike `markdown::markdown_to_html`, the original already converts a *single* line break here (no
//! blank-line requirement) — so there's no newline-handling deviation to record for this path.

use super::escape::html_escape;

pub fn plain_to_html(source: &str) -> String {
    let escaped = html_escape(source);
    let normalized = escaped.replace("\r\n", "\n").replace('\r', "\n");
    let with_breaks = normalized.replace('\n', "<br/>");
    with_breaks.replace(' ', "&nbsp;")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_html_special_characters() {
        assert_eq!(plain_to_html("<b>&\""), "&lt;b&gt;&amp;&quot;");
    }

    #[test]
    fn markdown_syntax_is_left_literal() {
        assert_eq!(plain_to_html("**not bold**"), "**not&nbsp;bold**");
    }

    #[test]
    fn every_newline_becomes_a_break_no_blank_line_needed() {
        assert_eq!(plain_to_html("line one\nline two"), "line&nbsp;one<br/>line&nbsp;two");
    }

    #[test]
    fn crlf_and_cr_are_normalized_before_break_conversion() {
        assert_eq!(plain_to_html("a\r\nb\rc"), "a<br/>b<br/>c");
    }

    #[test]
    fn spaces_become_non_breaking_so_receivers_dont_collapse_them() {
        assert_eq!(plain_to_html("a  b"), "a&nbsp;&nbsp;b");
    }
}
