//! Discord-flavoured inline formatting, rendered client-side.
//!
//! | Syntax            | Style              |
//! |-------------------|--------------------|
//! | `*text*`          | italic             |
//! | `**text**`        | bold               |
//! | `***text***`      | bold italic        |
//! | `_text_`, `__text__` | underline       |
//! | `~~text~~`        | strikethrough      |
//! | `` `text` ``      | inline code        |
//! | `\|\|text\|\|`    | spoiler            |
//! | `\*`              | a literal `*` (any marker can be escaped) |
//!
//! Styles nest (`**bold _and underlined_**`). Text is never changed, only
//! styled: `parse` returns byte ranges of the original text with the markers
//! left out, so other spans (like @-mentions) can be laid over the result.

use std::ops::Range;

/// Independent on/off flags, one per syntax, so plain bools read best here.
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub code: bool,
    /// Which spoiler (counting from 0 in this message) the text is part of.
    pub spoiler: Option<usize>,
}

/// A run of visible text and its style.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Segment {
    pub range: Range<usize>,
    pub style: Style,
}

#[derive(Debug, Clone, Copy)]
enum Mark {
    BoldItalic,
    Bold,
    Italic,
    Underline,
    Strike,
    Spoiler,
}

/// Longest first, so `**` is tried before `*`.
const DELIMITERS: [(&str, Mark); 7] = [
    ("***", Mark::BoldItalic),
    ("**", Mark::Bold),
    ("__", Mark::Underline),
    ("~~", Mark::Strike),
    ("||", Mark::Spoiler),
    ("*", Mark::Italic),
    ("_", Mark::Underline),
];

const ESCAPABLE: &str = "\\*_~`|";

pub fn parse(text: &str) -> Vec<Segment> {
    let mut parser = Parser {
        text,
        out: Vec::new(),
        spoilers: 0,
    };
    parser.run(0..text.len(), Style::default());
    parser.out
}

struct Parser<'a> {
    text: &'a str,
    out: Vec<Segment>,
    spoilers: usize,
}

impl Parser<'_> {
    fn run(&mut self, range: Range<usize>, style: Style) {
        let mut plain_from = range.start;
        let mut i = range.start;

        while i < range.end {
            let rest = self.text.get(i..range.end).unwrap_or_default();
            let Some(c) = rest.chars().next() else {
                break;
            };

            // \* and friends: drop the backslash, keep the character.
            if c == '\\'
                && let Some(next) = rest.chars().nth(1).filter(|n| ESCAPABLE.contains(*n))
            {
                self.push(plain_from..i, style);
                let start = i.saturating_add(1);
                let end = start.saturating_add(next.len_utf8());
                self.push(start..end, style);
                i = end;
                plain_from = end;
                continue;
            }

            // `code`: no formatting inside.
            if c == '`'
                && !style.code
                && let Some(len) = rest
                    .get(1..)
                    .and_then(|r| r.find('`'))
                    .filter(|len| *len > 0)
            {
                self.push(plain_from..i, style);
                let start = i.saturating_add(1);
                let end = start.saturating_add(len);
                self.push(
                    start..end,
                    Style {
                        code: true,
                        ..style
                    },
                );
                i = end.saturating_add(1);
                plain_from = i;
                continue;
            }

            let opened = DELIMITERS
                .iter()
                .filter(|(d, _)| rest.starts_with(d))
                .find_map(|(d, mark)| self.closing(i, d, range.end).map(|close| (d, mark, close)));
            if let Some((delim, mark, close)) = opened {
                self.push(plain_from..i, style);
                let inner = i.saturating_add(delim.len())..close;
                let inner_style = self.apply(*mark, style);
                self.run(inner, inner_style);
                i = close.saturating_add(delim.len());
                plain_from = i;
                continue;
            }

            i = i.saturating_add(c.len_utf8());
        }
        self.push(plain_from..range.end, style);
    }

    /// Where the delimiter opened at `open` closes, if it does.
    fn closing(&self, open: usize, delim: &str, end: usize) -> Option<usize> {
        let text = self.text;
        let content = open.saturating_add(delim.len());
        let single = delim.chars().count() == 1;
        let marker = delim.chars().next()?;
        let underscore = marker == '_';

        // Content can't start with whitespace, and a single marker can't be
        // the start of a longer run (that's another delimiter's job).
        let first = text.get(content..end)?.chars().next()?;
        if first.is_whitespace() || (single && first == marker) {
            return None;
        }
        // `_` only formats at word boundaries, so snake_case stays as typed.
        if underscore && char_before(text, open).is_some_and(char::is_alphanumeric) {
            return None;
        }

        let mut from = content.saturating_add(first.len_utf8());
        while let Some(rel) = text.get(from..end)?.find(delim) {
            let close = from.saturating_add(rel);
            let after = close.saturating_add(delim.len());
            let before = char_before(text, close);
            let next = text.get(after..end).and_then(|s| s.chars().next());
            let ok = before.is_some_and(|c| !c.is_whitespace())
                && !(single && (before == Some(marker) || next == Some(marker)))
                && !(underscore && next.is_some_and(char::is_alphanumeric));
            if ok {
                return Some(close);
            }
            from = close.saturating_add(delim.len());
        }
        None
    }

    fn apply(&mut self, mark: Mark, style: Style) -> Style {
        match mark {
            Mark::BoldItalic => Style {
                bold: true,
                italic: true,
                ..style
            },
            Mark::Bold => Style {
                bold: true,
                ..style
            },
            Mark::Italic => Style {
                italic: true,
                ..style
            },
            Mark::Underline => Style {
                underline: true,
                ..style
            },
            Mark::Strike => Style {
                strike: true,
                ..style
            },
            Mark::Spoiler => {
                let id = self.spoilers;
                self.spoilers = self.spoilers.saturating_add(1);
                Style {
                    spoiler: style.spoiler.or(Some(id)),
                    ..style
                }
            }
        }
    }

    /// Add a segment, merging with the previous one when they touch.
    fn push(&mut self, range: Range<usize>, style: Style) {
        if range.is_empty() {
            return;
        }
        if let Some(last) = self.out.last_mut()
            && last.style == style
            && last.range.end == range.start
        {
            last.range.end = range.end;
            return;
        }
        self.out.push(Segment { range, style });
    }
}

fn char_before(text: &str, at: usize) -> Option<char> {
    text.get(..at).and_then(|s| s.chars().next_back())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Render as `text[style]` pairs for compact assertions.
    fn show(text: &str) -> Vec<(String, &'static str)> {
        parse(text)
            .into_iter()
            .map(|s| {
                let st = s.style;
                let tag = match (
                    st.bold,
                    st.italic,
                    st.underline,
                    st.strike,
                    st.code,
                    st.spoiler,
                ) {
                    (false, false, false, false, false, None) => "plain",
                    (true, true, false, false, false, None) => "bold+italic",
                    (true, false, false, false, false, None) => "bold",
                    (false, true, false, false, false, None) => "italic",
                    (false, false, true, false, false, None) => "underline",
                    (true, false, true, false, false, None) => "bold+underline",
                    (false, false, false, true, false, None) => "strike",
                    (false, false, false, false, true, None) => "code",
                    (_, _, _, _, _, Some(_)) => "spoiler",
                    _ => "other",
                };
                (text.get(s.range).unwrap_or_default().to_owned(), tag)
            })
            .collect()
    }

    fn p(s: &str, tag: &'static str) -> (String, &'static str) {
        (s.to_owned(), tag)
    }

    #[test]
    fn basic_styles() {
        assert_eq!(show("plain"), [p("plain", "plain")]);
        assert_eq!(show("*it*"), [p("it", "italic")]);
        assert_eq!(show("**bold**"), [p("bold", "bold")]);
        assert_eq!(show("***both***"), [p("both", "bold+italic")]);
        assert_eq!(
            show("_under_ and __too__"),
            [
                p("under", "underline"),
                p(" and ", "plain"),
                p("too", "underline")
            ]
        );
        assert_eq!(show("~~gone~~"), [p("gone", "strike")]);
        assert_eq!(
            show("run `cargo **test**`"),
            [p("run ", "plain"), p("cargo **test**", "code")]
        );
        assert_eq!(show("||secret||"), [p("secret", "spoiler")]);
    }

    #[test]
    fn nesting() {
        assert_eq!(
            show("**bold _and under_**"),
            [p("bold ", "bold"), p("and under", "bold+underline")]
        );
        assert_eq!(
            show("*a **b** c*"),
            [p("a ", "italic"), p("b", "bold+italic"), p(" c", "italic")]
        );
    }

    #[test]
    fn things_that_are_not_formatting() {
        assert_eq!(show("snake_case_name"), [p("snake_case_name", "plain")]);
        assert_eq!(show("2 * 3 * 4"), [p("2 * 3 * 4", "plain")]);
        assert_eq!(show("**unclosed"), [p("**unclosed", "plain")]);
        assert_eq!(show("a ** b"), [p("a ** b", "plain")]);
        assert_eq!(show("``"), [p("``", "plain")]);
    }

    /// The visible text, all plain?
    fn visible(text: &str) -> (String, bool) {
        let segs = parse(text);
        let all_plain = segs.iter().all(|s| s.style == Style::default());
        let shown = segs
            .iter()
            .filter_map(|s| text.get(s.range.clone()))
            .collect();
        (shown, all_plain)
    }

    #[test]
    fn escapes() {
        assert_eq!(visible(r"\*not italic\*"), ("*not italic*".into(), true));
        assert_eq!(visible(r"a\\b"), (r"a\b".into(), true));
        assert_eq!(visible(r"\_\_x\_\_ \~~y~~"), ("__x__ ~~y~~".into(), true));
    }

    #[test]
    fn spoilers_are_numbered() {
        let segs = parse("||a|| and ||b||");
        let ids: Vec<_> = segs.iter().filter_map(|s| s.style.spoiler).collect();
        assert_eq!(ids, [0, 1]);
    }

    #[test]
    fn unicode_is_safe() {
        assert_eq!(
            show("**héllo** wörld 🎉"),
            [p("héllo", "bold"), p(" wörld 🎉", "plain")]
        );
        assert_eq!(show("*"), [p("*", "plain")]);
        assert_eq!(show(""), []);
    }
}
