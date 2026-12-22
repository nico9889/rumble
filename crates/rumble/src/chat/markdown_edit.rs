//! Writing Markdown with the formatting bar: what a command changes in the text, without the text field.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

use super::markdown::{self, MarkdownStyle};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    Bold,
    Italic,
    Strikethrough,
    Code,
    List,
    Quote,
}

/// `text` takes the place of `range`, and `selection` is what is selected in the new text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Replacement {
    pub range: Range<usize>,
    pub text: String,
    pub selection: Range<usize>,
}

/// The characters around a piece of text that format it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Wrapping {
    bold: bool,
    italic: bool,
    strikethrough: bool,
    code: bool,
}

impl Wrapping {
    /// The wrapping of `source[content]`, and the range with it.
    fn around(source: &str, content: &Range<usize>) -> (Self, Range<usize>) {
        let mut found = Self::default();
        let mut whole = content.clone();
        loop {
            let (before, after) = (&source[..whole.start], &source[whole.end..]);
            let both = |marker: &str| before.ends_with(marker) && after.starts_with(marker);
            if !found.strikethrough && both("~~") {
                found.strikethrough = true;
                whole = whole.start - 2..whole.end + 2;
            } else if !found.bold && !found.italic && both("*") {
                let stars = [3, 2, 1].into_iter().find(|count| both(&"*".repeat(*count))).unwrap_or(1);
                (found.bold, found.italic) = (stars >= 2, stars != 2);
                whole = whole.start - stars..whole.end + stars;
            } else if found == Self::default() && both("`") {
                // Inside code nothing else counts.
                return (Self { code: true, ..found }, whole.start - 1..whole.end + 1);
            } else {
                return (found, whole);
            }
        }
    }

    fn has(self, command: Command) -> bool {
        match command {
            Command::Bold => self.bold,
            Command::Italic => self.italic,
            Command::Strikethrough => self.strikethrough,
            Command::Code => self.code,
            Command::List | Command::Quote => false,
        }
    }

    fn with(self, command: Command, on: bool) -> Self {
        match command {
            Command::Code => Self { code: on, ..Self::default() },
            Command::Bold => Self { bold: on, code: false, ..self },
            Command::Italic => Self { italic: on, code: false, ..self },
            Command::Strikethrough => Self { strikethrough: on, code: false, ..self },
            Command::List | Command::Quote => self,
        }
    }

    fn opening(self) -> String {
        let parts = [(self.strikethrough, "~~"), (self.bold, "**"), (self.italic, "*"), (self.code, "`")];
        parts.iter().filter(|(on, _)| *on).map(|(_, marker)| *marker).collect()
    }

    fn closing(self) -> String {
        self.opening().chars().rev().collect()
    }
}

/// Whether the selection already has the formatting of `command`.
pub(crate) fn is_active(source: &str, selection: &Range<usize>, command: Command) -> bool {
    match command {
        Command::List | Command::Quote => {
            let mut lines = lines(source, selection).filter(|line| !source[line.clone()].trim().is_empty()).peekable();
            lines.peek().is_some() && lines.all(|line| Prefix::of(&source[line]).command == Some(command))
        }
        _ => {
            if selection.is_empty() {
                let styles = markdown::read(source).styles;
                let here = |range: &Range<usize>| range.start <= selection.start && selection.start <= range.end;
                if styles.iter().any(|(range, style)| here(range) && styled_by(*style, command)) {
                    return true;
                }
            }
            let pieces = pieces(source, selection);
            pieces.iter().all(|piece| Wrapping::around(source, piece).0.has(command))
        }
    }
}

/// Formats the selection, or takes the formatting away when all of it has it already.
pub(crate) fn apply(source: &str, selection: &Range<usize>, command: Command) -> Replacement {
    let on = !is_active(source, selection, command);
    match command {
        Command::List | Command::Quote => apply_to_lines(source, selection, command, on),
        _ => apply_to_pieces(source, selection, command, on),
    }
}

fn apply_to_pieces(source: &str, selection: &Range<usize>, command: Command, on: bool) -> Replacement {
    if selection.is_empty() {
        if let Some(change) = apply_at_cursor(source, selection.start, command) {
            return change;
        }
    }
    let mut text = String::new();
    let mut range = selection.clone();
    let mut selected = 0..0;
    let mut end_of_last = None;
    let pieces = pieces(source, selection);
    let several = pieces.len() > 1;
    for piece in pieces {
        let (wrapping, whole) = Wrapping::around(source, &piece);
        match end_of_last {
            None => range.start = whole.start,
            Some(end) => text.push_str(&source[end..whole.start]),
        }
        let wrapping = wrapping.with(command, on);
        text.push_str(&wrapping.opening());
        if end_of_last.is_none() {
            selected.start = text.len();
        }
        text.push_str(&source[piece]);
        selected.end = text.len();
        text.push_str(&wrapping.closing());
        end_of_last = Some(whole.end);
        range.end = whole.end;
    }
    // Over several lines the outer characters are selected as well, like those in between.
    if several {
        selected = 0..text.len();
    }
    let selection = range.start + selected.start..range.start + selected.end;
    Replacement { range, text, selection }
}

/// What a command does inside text that is formatted already. `None` elsewhere: there it starts new formatting.
fn apply_at_cursor(source: &str, cursor: usize, command: Command) -> Option<Replacement> {
    let styles = markdown::read(source).styles;
    let has = |style: &MarkdownStyle| !style.syntax && styled_by(*style, command);
    // At the end of the formatted text, writing goes on after it: `**word|**` becomes `**word**|`.
    let closing = Wrapping::default().with(command, true).closing();
    let ends_here = styles.windows(2).any(|pair| {
        let [(text, style), (syntax, syntax_style)] = pair else { return false };
        has(style) && syntax_style.syntax && text.end == syntax.start && (syntax.start..syntax.end).contains(&cursor)
    });
    if ends_here && source[cursor..].starts_with(&closing) {
        let after = cursor + closing.len();
        return Some(Replacement { range: cursor..cursor, text: String::new(), selection: after..after });
    }
    // In the middle of it, the formatting goes away.
    let (content, _) = styles.iter().find(|(range, style)| has(style) && range.start <= cursor && cursor <= range.end)?;
    let (wrapping, whole) = Wrapping::around(source, content);
    if !wrapping.has(command) {
        return None;
    }
    let wrapping = wrapping.with(command, false);
    let cursor = whole.start + wrapping.opening().len() + (cursor - content.start);
    let text = format!("{}{}{}", wrapping.opening(), &source[content.clone()], wrapping.closing());
    Some(Replacement { range: whole, text, selection: cursor..cursor })
}

fn styled_by(style: MarkdownStyle, command: Command) -> bool {
    match command {
        Command::Bold => style.bold,
        Command::Italic => style.italic,
        Command::Strikethrough => style.strikethrough,
        Command::Code => style.code,
        Command::List | Command::Quote => false,
    }
}

/// The parts of the selection to format, one for each line with text in it: formatting that goes over the items of a list
/// would not be read. Never empty.
fn pieces(source: &str, selection: &Range<usize>) -> Vec<Range<usize>> {
    let mut pieces: Vec<Range<usize>> = lines(source, selection)
        .filter_map(|line| {
            let content = line.start + Prefix::of(&source[line.clone()]).length;
            let (start, end) = (selection.start.max(content), selection.end.min(line.end));
            let text = source.get(start..end)?;
            let start = start + (text.len() - text.trim_start().len());
            let piece = start..start + text.trim().len();
            (!piece.is_empty()).then(|| without_markers(source, piece))
        })
        .collect();
    if pieces.is_empty() {
        pieces.push(selection.clone());
    }
    pieces
}

/// A selection may include the characters that format it.
fn without_markers(source: &str, mut piece: Range<usize>) -> Range<usize> {
    for marker in ["~~", "**", "*", "~~", "`"] {
        let text = &source[piece.clone()];
        if text.len() > marker.len() * 2 && text.starts_with(marker) && text.ends_with(marker) {
            piece = piece.start + marker.len()..piece.end - marker.len();
        }
    }
    piece
}

/// What makes a line an item of a list or a part of a quotation.
struct Prefix {
    command: Option<Command>,
    indent: usize,
    /// With the indentation.
    length: usize,
}

impl Prefix {
    fn of(line: &str) -> Self {
        let indent = line.len() - line.trim_start_matches([' ', '\t']).len();
        if line[indent..].starts_with("* ") {
            Self { command: Some(Command::List), indent, length: indent + 2 }
        } else if line.starts_with("> ") {
            Self { command: Some(Command::Quote), indent: 0, length: 2 }
        } else {
            Self { command: None, indent, length: 0 }
        }
    }
}

/// The lines the selection touches, without their line breaks.
fn lines<'src>(source: &'src str, selection: &Range<usize>) -> impl Iterator<Item = Range<usize>> + 'src {
    let mut start = source[..selection.start].rfind('\n').map_or(0, |at| at + 1);
    let end = source[selection.end..].find('\n').map_or(source.len(), |at| selection.end + at);
    source[start..end].split('\n').map(move |line| {
        let range = start..start + line.len();
        start = range.end + 1;
        range
    })
}

fn apply_to_lines(source: &str, selection: &Range<usize>, command: Command, on: bool) -> Replacement {
    let lines: Vec<_> = lines(source, selection).collect();
    let range = lines.first().map_or(selection.start, |line| line.start)..lines.last().map_or(selection.end, |line| line.end);
    let mut new_lines = Vec::with_capacity(lines.len());
    for line in &lines {
        let line_text = &source[line.clone()];
        let prefix = Prefix::of(line_text);
        // An empty line in between would become an empty item.
        if line_text.trim().is_empty() && lines.len() > 1 {
            new_lines.push(line_text.to_string());
            continue;
        }
        let content = &line_text[prefix.length.max(prefix.indent)..];
        let indent = &line_text[..prefix.indent];
        new_lines.push(match (on, command) {
            (true, Command::Quote) => format!("> {content}"),
            (true, _) => format!("{indent}* {content}"),
            (false, _) => format!("{indent}{content}"),
        });
    }
    let text = new_lines.join("\n");
    let end = range.start + text.len();
    let selection = if selection.is_empty() { end..end } else { range.start..end };
    Replacement { range, text, selection }
}

static LINK_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[([^\]\[]+)\]\(([^)]+)\)").expect("the expression is valid"));

/// The link to write or change: its place in the text, what it shows and where it leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Link {
    pub range: Range<usize>,
    pub label: String,
    pub address: String,
}

impl Link {
    /// The link the selection stands in, or a new one from the selected text.
    pub(crate) fn at(source: &str, selection: &Range<usize>) -> Self {
        let around = LINK_RE.captures_iter(source).find(|caps| {
            let whole = caps.get(0).expect("the whole match");
            whole.start() <= selection.start && selection.end <= whole.end()
        });
        match around {
            Some(caps) => Self { range: caps.get(0).expect("the whole match").range(), label: caps[1].to_string(), address: caps[2].to_string() },
            None => Self { range: selection.clone(), label: source[selection.clone()].to_string(), address: String::new() },
        }
    }

    /// Leads to `address`, or nowhere.
    pub(crate) fn lead_to(self, address: Option<&str>) -> Replacement {
        // These would end the label or the address.
        let label = self.label.replace(['[', ']', '\n'], " ");
        let text = match address {
            None => self.label,
            Some(address) if label.trim().is_empty() => address.to_string(),
            Some(address) => format!("[{label}]({})", address.replace(')', "%29")),
        };
        let end = self.range.start + text.len();
        Replacement { range: self.range, text, selection: end..end }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `|` marks the ends of the selection, or the cursor.
    fn parse(marked: &str) -> (String, Range<usize>) {
        let start = marked.find('|').expect("a cursor");
        let rest = marked.replacen('|', "", 1);
        match rest.find('|') {
            Some(end) => (rest.replacen('|', "", 1), start..end),
            None => (rest, start..start),
        }
    }

    fn done(marked: &str, change: impl FnOnce(&str, &Range<usize>) -> Replacement) -> String {
        let (mut source, selection) = parse(marked);
        let Replacement { range, text, selection } = change(&source, &selection);
        source.replace_range(range, &text);
        source.insert(selection.end, '|');
        if !selection.is_empty() {
            source.insert(selection.start, '|');
        }
        source
    }

    fn run(marked: &str, command: Command) -> String {
        done(marked, |source, selection| apply(source, selection, command))
    }

    #[test]
    fn a_command_applied_twice_gives_back_the_text() {
        use Command::*;
        for text in ["|a|", "x |a b| y", "|a\nb|", "* |a\n* b|", "~~|è|~~", "***|a|***"] {
            for command in [Bold, Italic, Strikethrough, List, Quote] {
                let once = run(text, command);
                assert_ne!(once, text);
                if matches!(command, List | Quote) {
                    continue;
                }
                assert_eq!(run(&once, command), text, "{command:?}");
            }
        }
        assert_eq!(run(&run("x |a| y", Code), Code), "x |a| y");
    }

    #[test]
    fn formatting_combines() {
        assert_eq!(run("**|a|**", Command::Italic), "***|a|***");
        assert_eq!(run("***|a|***", Command::Bold), "*|a|*");
        assert_eq!(run("**|a|**", Command::Strikethrough), "~~**|a|**~~");
        assert_eq!(run("**|a|**", Command::Code), "`|a|`", "nothing is read inside code");
        assert_eq!(run("`|a|`", Command::Bold), "**|a|**");
        assert_eq!(run("|**a**|", Command::Bold), "|a|", "with the asterisks selected too");
        assert_eq!(run("| a |", Command::Bold), " **|a|** ", "spaces stay outside");
    }

    #[test]
    fn a_part_with_and_one_without_formatting_both_get_it() {
        assert_eq!(run("|**a**\nb|", Command::Bold), "|**a**\n**b**|");
        assert_eq!(run("|* a\n\n> b|", Command::Italic), "* |*a*\n\n> *b*|");
    }

    #[test]
    fn without_a_selection_writing_starts_and_ends_formatted() {
        assert_eq!(run("a |", Command::Bold), "a **|**");
        assert_eq!(run("a **|**", Command::Bold), "a |");
        assert_eq!(run("a **b|**", Command::Bold), "a **b**|");
        assert_eq!(run("a|", Command::Italic), "a*|*");
        assert_eq!(run("**a *b|***", Command::Italic), "**a *b*|**");
        assert_eq!(run("**a *b*|**", Command::Bold), "**a *b***|");
        assert_eq!(run("**wo|rd** x", Command::Bold), "wo|rd x");
    }

    #[test]
    fn lists_and_quotations_take_whole_lines() {
        assert_eq!(run("a|b\nc", Command::List), "* ab|\nc");
        assert_eq!(run("|a\n\n  b|", Command::List), "|* a\n\n  * b|");
        assert_eq!(run("|* a\n  * b|", Command::List), "|a\n  b|");
        assert_eq!(run("|* a\nb|", Command::Quote), "|> a\n> b|");
        assert_eq!(run("|", Command::List), "* |");
    }

    #[test]
    fn what_a_command_writes_is_read_with_its_formatting() {
        use Command::*;
        for command in [Bold, Italic, Strikethrough, Code] {
            for text in ["|a b|", "x|y|z", "* |a|", "# |a|", "> |a|"] {
                let (source, selection) = parse(&run(text, command));
                let styles = crate::chat::markdown::read(&source).styles;
                let style = styles.iter().find(|(range, _)| *range == selection).map(|(_, style)| *style).unwrap_or_default();
                let has = match command {
                    Bold => style.bold,
                    Italic => style.italic,
                    Strikethrough => style.strikethrough,
                    _ => style.code,
                };
                assert!(has, "{command:?} on {source:?}");
                assert!(is_active(&source, &selection, command));
            }
        }
    }

    #[test]
    fn a_link_is_written_changed_and_removed() {
        let lead = |marked: &str, address: Option<&str>| done(marked, |source, selection| Link::at(source, selection).lead_to(address));
        assert_eq!(lead("see |this|", Some("https://a.b/(c)")), "see [this](https://a.b/(c%29)|");
        assert_eq!(lead("see |", Some("https://a.b")), "see https://a.b|");
        assert_eq!(lead("[th|is](https://a.b) x", Some("https://c.d")), "[this](https://c.d)| x");
        assert_eq!(lead("[th|is](https://a.b)", None), "this|");
        assert_eq!(Link::at("[a](b)", &(1..1)).address, "b");
    }
}
