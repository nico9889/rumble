//! HTML-escaping shared by `markdown` and `compose` — matches Qt's `QString::toHtmlEscaped()`: `&`,
//! `<`, `>`, and `"` are escaped; `'` is left alone (Qt doesn't escape it either).

pub fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            other => out.push(other),
        }
    }
    out
}
