//! `:shortcode:` emoji, using GitHub/gemoji shortcodes (`:smile:`, `:+1:`, `:tada:`…).

/// Characters typed after the `:` before suggestions appear (like Discord).
pub const MIN_QUERY: usize = 2;
pub const MAX_SUGGESTIONS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    /// Byte index of the `:`.
    pub at: usize,
    pub text: &'a str,
}

/// The `:shortcode` being typed at the end of the draft.
pub fn active_query(draft: &str) -> Option<Query<'_>> {
    let at = draft.rfind(':')?;
    let text = draft.get(at.saturating_add(1)..)?;
    let starts_word = draft
        .get(..at)
        .and_then(|before| before.chars().next_back())
        .is_none_or(|c| !c.is_alphanumeric());
    (starts_word && text.chars().count() >= MIN_QUERY && text.chars().all(is_shortcode_char))
        .then_some(Query { at, text })
}

/// Emoji whose shortcodes match: prefix matches first (shortest first),
/// then substring matches. Returns `(shortcode, emoji)`.
pub fn suggestions(query: &str) -> Vec<(&'static str, &'static str)> {
    let query = query.to_lowercase();
    let mut prefix = Vec::new();
    let mut substring = Vec::new();
    for emoji in emojis::iter() {
        // Prefer the shortcode that matches best; one entry per emoji.
        if let Some(code) = emoji.shortcodes().find(|c| c.starts_with(&query)) {
            prefix.push((code, emoji.as_str()));
        } else if let Some(code) = emoji.shortcodes().find(|c| c.contains(&query)) {
            substring.push((code, emoji.as_str()));
        }
    }
    prefix.sort_by(|a, b| (a.0.len(), a.0).cmp(&(b.0.len(), b.0)));
    substring.sort_by(|a, b| (a.0.len(), a.0).cmp(&(b.0.len(), b.0)));
    prefix
        .into_iter()
        .chain(substring)
        .take(MAX_SUGGESTIONS)
        .collect()
}

/// Replace the `:query` at the end of the draft with the emoji.
pub fn complete(draft: &str, query: Query<'_>, emoji: &str) -> String {
    let before = draft.get(..query.at).unwrap_or(draft);
    format!("{before}{emoji} ")
}

/// Turn every known `:shortcode:` into its emoji, leaving `code spans` alone.
pub fn replace_shortcodes(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_code = false;
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        if c == '`' {
            in_code = !in_code;
        } else if c == ':' && !in_code {
            let after = rest.get(1..).unwrap_or_default();
            let emoji = after.find(':').and_then(|end| {
                let code = after.get(..end)?;
                let valid = !code.is_empty() && code.chars().all(is_shortcode_char);
                valid
                    .then(|| emojis::get_by_shortcode(code))
                    .flatten()
                    .map(|e| (e.as_str(), end))
            });
            if let Some((emoji, end)) = emoji {
                out.push_str(emoji);
                // Skip ":" + code + ":".
                rest = after.get(end.saturating_add(1)..).unwrap_or_default();
                continue;
            }
        }
        out.push(c);
        rest = rest.get(c.len_utf8()..).unwrap_or_default();
    }
    out
}

const fn is_shortcode_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '+' | '-')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_query_after_two_characters() {
        assert_eq!(active_query("nice :ta"), Some(Query { at: 5, text: "ta" }));
        assert_eq!(active_query("nice :t"), None, "too short");
        assert_eq!(active_query("at 10:30"), None, "not a word start");
        assert_eq!(active_query(":+1"), Some(Query { at: 0, text: "+1" }));
        assert_eq!(active_query(":tada: done"), None);
    }

    #[test]
    fn suggests_prefix_matches_first() {
        let s = suggestions("tad");
        assert_eq!(s.first(), Some(&("tada", "🎉")));
        let s = suggestions("smile");
        assert!(s.iter().any(|(code, _)| *code == "smile"));
        assert!(s.len() <= MAX_SUGGESTIONS);
    }

    #[test]
    fn completes_with_the_emoji() {
        let draft = "we shipped :ta";
        let q = active_query(draft).unwrap();
        assert_eq!(complete(draft, q, "🎉"), "we shipped 🎉 ");
    }

    #[test]
    fn replaces_shortcodes_outside_code() {
        assert_eq!(replace_shortcodes("hi :wave: :+1:"), "hi 👋 👍");
        assert_eq!(replace_shortcodes("`:wave:` :wave:"), "`:wave:` 👋");
        assert_eq!(
            replace_shortcodes("at 10:30 :notanemoji: :"),
            "at 10:30 :notanemoji: :"
        );
        assert_eq!(replace_shortcodes("::wave::"), ":👋:");
    }
}
