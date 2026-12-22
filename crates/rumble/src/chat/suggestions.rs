//! What the message box offers while a name is typed: emoji after `:`, users after `@` (`planning/WP-R10-writing-messages.md`,
//! section 3).

use std::cmp::Reverse;
use std::ops::Range;

use super::markdown;

/// How many rows the list has at most.
const MAX_ROWS: usize = 8;
/// An emoji's name needs so many characters before the list opens: with fewer, `:D` and `:p` would open it.
const MIN_EMOJI_NAME: usize = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Emoji,
    User,
}

/// The beginning of a name in the text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Query {
    pub(crate) kind: Kind,
    /// From the `:` or `@` up to the cursor.
    pub(crate) range: Range<usize>,
    /// What follows the sign, in lower case.
    typed: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Suggestion {
    /// What takes the place of the typed text.
    pub(crate) text: String,
    /// The emoji's name; `None` for a user, whose name is the text.
    pub(crate) name: Option<&'static str>,
}

/// The name that is being typed at `cursor`.
pub(crate) fn query_at(source: &str, cursor: usize) -> Option<Query> {
    let line = &source[source[..cursor].rfind('\n').map_or(0, |end| end + 1)..cursor];
    let (at, sign) = line.char_indices().rev().find(|&(at, c)| matches!(c, ':' | '@') && starts_word(&line[..at]))?;
    let kind = if sign == '@' { Kind::User } else { Kind::Emoji };
    let typed = line[at + 1..].to_lowercase();
    let is_name = match kind {
        Kind::Emoji => typed.len() >= MIN_EMOJI_NAME && is_emoji_name(&typed),
        // Users may have spaces in their names, but none in front.
        Kind::User => typed.starts_with(|c: char| !c.is_whitespace()),
    };
    let start = cursor - line.len() + at;
    (is_name && !in_code(source, start)).then_some(Query { kind, range: start..cursor, typed })
}

/// The emoji of a complete name such as `:heart:` that ends at `cursor`, with the place of the name.
pub(crate) fn complete_emoji_at(source: &str, cursor: usize) -> Option<(Range<usize>, &'static str)> {
    let name_end = source[..cursor].strip_suffix(':')?.len();
    let start = source[..name_end].rfind(':')?;
    let emoji = emojis::get_by_shortcode(&source[start + 1..name_end])?;
    (starts_word(&source[..start]) && !in_code(source, start)).then_some((start..cursor, emoji.as_str()))
}

/// The rows for `query`, the best first. `users` are the names of who is on the server.
pub(crate) fn suggestions<'a>(query: &Query, users: impl Iterator<Item = &'a str>) -> Vec<Suggestion> {
    match query.kind {
        Kind::Emoji => best(
            emojis::iter().filter_map(|emoji| {
                let name = emoji.shortcodes().filter(|name| name.contains(&query.typed)).min_by_key(|name| rank(name, &query.typed))?;
                Some((name.to_string(), Suggestion { text: emoji.as_str().to_string(), name: Some(name) }))
            }),
            &query.typed,
        ),
        Kind::User => best(
            users.map(|name| (name.to_lowercase(), Suggestion { text: name.to_string(), name: None })).filter(|(name, _)| name.contains(&query.typed)),
            &query.typed,
        ),
    }
}

fn best(found: impl Iterator<Item = (String, Suggestion)>, typed: &str) -> Vec<Suggestion> {
    let mut found: Vec<(String, Suggestion)> = found.collect();
    found.sort_by(|(a, _), (b, _)| rank(a, typed).cmp(&rank(b, typed)));
    // Two users can have names that differ only by the case, but the same name is offered once.
    found.dedup_by(|(_, a), (_, b)| a == b);
    found.into_iter().map(|(_, suggestion)| suggestion).take(MAX_ROWS).collect()
}

/// Names that begin with the typed text first, then the shorter ones.
fn rank<'a>(name: &'a str, typed: &str) -> (Reverse<bool>, usize, &'a str) {
    (Reverse(name.starts_with(typed)), name.chars().count(), name)
}

/// Not `10:30`, `https://` or an email address.
fn starts_word(before: &str) -> bool {
    before.chars().next_back().is_none_or(|c| c.is_whitespace() || matches!(c, '(' | '[' | '"' | '\'' | '*' | '~'))
}

/// A number after `:` is more likely a time, unless it is an emoji's whole name (`:100`). A name that begins with a sign
/// is more likely a face made of characters, such as `:-p`.
fn is_emoji_name(typed: &str) -> bool {
    let of_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-');
    let begins_like_a_word = typed.starts_with(|c: char| c.is_ascii_alphanumeric());
    typed.chars().all(of_name) && (begins_like_a_word && typed.contains(|c: char| c.is_ascii_alphabetic()) || emojis::get_by_shortcode(typed).is_some())
}

fn in_code(source: &str, at: usize) -> bool {
    let line_start = source[..at].rfind('\n').map_or(0, |end| end + 1);
    // Code that is still being written has no end yet.
    let open = source[line_start..at].matches('`').count() % 2 == 1 || source[..at].matches("```").count() % 2 == 1;
    open || markdown::read(source).styles.iter().any(|(range, style)| style.code && range.contains(&at))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(source: &str) -> Option<(Kind, String)> {
        query_at(source, source.len()).map(|query| (query.kind, query.typed))
    }

    #[test]
    fn only_a_name_at_the_beginning_of_a_word_is_a_query() {
        assert_eq!(typed(":He"), Some((Kind::Emoji, "he".into())));
        assert_eq!(typed("a\nb **:he"), Some((Kind::Emoji, "he".into())));
        assert_eq!(typed(":100"), Some((Kind::Emoji, "100".into())));
        assert_eq!(typed("hi @Anna Ma"), Some((Kind::User, "anna ma".into())));
        assert_eq!(query_at("x :hea y", 6).map(|query| query.range), Some(2..6));
        for source in [
            "", ":", ":h", "10:30", "at :30", "https://he", "a:he", ":he ", ":he llo", ":-p", ":-D", "@", "@ a", "a@b", "@a\nb", "`:he", "`x :he` `y :he",
            "```\n:he", "h\u{e9}:he",
        ] {
            assert_eq!(typed(source), None, "{source:?}");
        }
    }

    #[test]
    fn a_complete_name_is_an_emoji() {
        assert_eq!(complete_emoji_at("a :rocket:", 10), Some((2..10, "🚀")));
        assert_eq!(complete_emoji_at(":+1:", 4), Some((0..4, "👍")));
        for source in ["", ":", "::", ":no such name:", "a:rocket:", "`:rocket:", "10:30:"] {
            assert_eq!(complete_emoji_at(source, source.len()), None, "{source:?}");
        }
    }

    #[test]
    fn names_that_begin_with_the_letters_come_first() {
        let emoji = suggestions(&query_at(":hea", 4).expect("a query"), std::iter::empty());
        assert_eq!(emoji.len(), MAX_ROWS);
        assert_eq!(emoji[0].name, Some("heart"));
        let users = |source: &str| -> Vec<String> {
            let query = query_at(source, source.len()).expect("a query");
            let names = ["Joanna", "anna", "Anna Maria", "bob", "bob", "\u{c0}ngel"];
            suggestions(&query, names.into_iter()).into_iter().map(|row| row.text).collect()
        };
        assert_eq!(users("@an"), ["anna", "Anna Maria", "Joanna"]);
        assert_eq!(users("@Anna M"), ["Anna Maria"]);
        assert_eq!(users("@bo"), ["bob"], "one row for a name");
        assert_eq!(users("@\u{e0}"), ["\u{c0}ngel"]);
        assert!(users("@anna, hello").is_empty());
    }
}
