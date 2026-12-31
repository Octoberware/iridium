//! `@name` mentions: spotting what's being typed, suggesting members,
//! completing, and finding mentions in message text.
//!
//! Display names aren't unique and may contain spaces, so a mention is
//! resolved against the names of a known set of members (longest match wins)
//! rather than by splitting on whitespace. The sender attaches the mentioned
//! members' keys to the message; text matching is only for display.

use std::ops::Range;

use iridium_protocol::EndpointId;

/// How many suggestions the autocomplete list shows.
pub const MAX_SUGGESTIONS: usize = 6;

/// The `@query` being typed at the end of `draft`, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query<'a> {
    /// Byte index of the `@`.
    pub at: usize,
    /// What follows the `@` (may be empty).
    pub text: &'a str,
}

/// The mention being typed at the end of the draft: the last `@` that starts
/// a word, with no whitespace after it.
pub fn active_query(draft: &str) -> Option<Query<'_>> {
    let at = draft.rfind('@')?;
    let text = draft.get(at.saturating_add(1)..)?;
    (starts_word(draft, at) && !text.contains(char::is_whitespace)).then_some(Query { at, text })
}

/// Members whose names match `query`: prefix matches first, then other
/// substring matches, each group alphabetical.
pub fn suggestions<'a>(
    query: &str,
    members: impl IntoIterator<Item = (EndpointId, &'a str)>,
) -> Vec<(EndpointId, &'a str)> {
    let query = query.to_lowercase();
    let mut matches: Vec<(bool, String, EndpointId, &'a str)> = members
        .into_iter()
        .filter_map(|(id, name)| {
            let lower = name.to_lowercase();
            if lower.starts_with(&query) {
                Some((false, lower, id, name))
            } else if lower.contains(&query) {
                Some((true, lower, id, name))
            } else {
                None
            }
        })
        .collect();
    matches.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    matches
        .into_iter()
        .take(MAX_SUGGESTIONS)
        .map(|(_, _, id, name)| (id, name))
        .collect()
}

/// Replace the `@query` at the end of `draft` with `@name `.
pub fn complete(draft: &str, query: Query<'_>, name: &str) -> String {
    let before = draft.get(..query.at).unwrap_or(draft);
    format!("{before}@{name} ")
}

/// A mention found in message text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    /// Byte range of `@name` in the text.
    pub range: Range<usize>,
    pub id: EndpointId,
}

/// Find `@name` mentions of the given members in `text`.
///
/// Matching is case-insensitive, the `@` must start a word (so e-mail
/// addresses don't count), the name must end at a word boundary, and the
/// longest matching name wins. When two candidates share a name, the first
/// one listed wins, so put explicit picks first.
pub fn find(text: &str, candidates: &[(EndpointId, &str)]) -> Vec<Found> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(rel) = text.get(from..).and_then(|rest| rest.find('@')) {
        let at = from.saturating_add(rel);
        let name_start = at.saturating_add(1);
        let rest = text.get(name_start..).unwrap_or_default();

        let best = starts_word(text, at)
            .then(|| {
                candidates
                    .iter()
                    .filter(|(_, name)| matches_at(rest, name))
                    // Longest name wins; on ties keep the earliest candidate.
                    .fold(None::<&(EndpointId, &str)>, |best, c| match best {
                        Some(b) if b.1.len() >= c.1.len() => Some(b),
                        _ => Some(c),
                    })
            })
            .flatten();

        match best {
            Some((id, name)) => {
                let end = name_start.saturating_add(name.len());
                found.push(Found {
                    range: at..end,
                    id: *id,
                });
                from = end;
            }
            None => from = name_start,
        }
    }
    found
}

/// Unique ids of everyone mentioned in `text`, in order of appearance.
pub fn resolve(text: &str, candidates: &[(EndpointId, &str)]) -> Vec<EndpointId> {
    let mut ids: Vec<EndpointId> = Vec::new();
    for f in find(text, candidates) {
        if !ids.contains(&f.id) {
            ids.push(f.id);
        }
    }
    ids
}

/// Does `rest` start with `name` (case-insensitively), followed by a boundary?
pub fn matches_at(rest: &str, name: &str) -> bool {
    if name.is_empty() {
        return false;
    }
    let Some(prefix) = rest.get(..name.len()) else {
        return false;
    };
    let after = rest
        .get(name.len()..)
        .and_then(|s| s.chars().next())
        .is_none_or(|c| !is_name_char(c));
    after && prefix.to_lowercase() == name.to_lowercase()
}

/// Is the `@` at byte `at` at the start of a word?
fn starts_word(text: &str, at: usize) -> bool {
    text.get(..at)
        .and_then(|before| before.chars().next_back())
        .is_none_or(|c| !is_name_char(c))
}

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    fn id() -> EndpointId {
        SecretKey::generate().public()
    }

    #[test]
    fn detects_the_query_being_typed() {
        assert_eq!(active_query("hi @an"), Some(Query { at: 3, text: "an" }));
        assert_eq!(active_query("@"), Some(Query { at: 0, text: "" }));
        assert_eq!(active_query("hi @ana there"), None, "already finished");
        assert_eq!(active_query("mail me@example"), None, "not a word start");
        assert_eq!(active_query("no mention"), None);
    }

    #[test]
    fn suggests_prefix_matches_first() {
        let (a, b, c) = (id(), id(), id());
        let members = [(a, "Mariana"), (b, "maria"), (c, "Bob")];
        let s = suggestions("mar", members);
        assert_eq!(s, vec![(b, "maria"), (a, "Mariana")]);
        let s = suggestions("ana", members);
        assert_eq!(s, vec![(a, "Mariana")], "substring matches still count");
        assert_eq!(suggestions("", members).len(), 3);
    }

    #[test]
    fn completes_the_query() {
        let draft = "thanks @ma";
        let q = active_query(draft).unwrap();
        assert_eq!(complete(draft, q, "maria"), "thanks @maria ");
    }

    #[test]
    fn finds_mentions_with_boundaries() {
        let (ana, anabel) = (id(), id());
        let members = [(ana, "ana"), (anabel, "anabel")];
        let text = "@Ana and @anabel, not @anas or a@ana.com";
        let found = find(text, &members);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0],
            Found {
                range: 0..4,
                id: ana
            }
        );
        assert_eq!(
            found[1],
            Found {
                range: 9..16,
                id: anabel
            }
        );
        assert_eq!(text.get(found[1].range.clone()), Some("@anabel"));
    }

    #[test]
    fn longest_name_wins_and_spaces_are_allowed() {
        let (john, john_smith) = (id(), id());
        let members = [(john, "John"), (john_smith, "John Smith")];
        assert_eq!(resolve("hey @john smith!", &members), vec![john_smith]);
        assert_eq!(resolve("hey @john, smith", &members), vec![john]);
    }

    #[test]
    fn first_candidate_wins_on_duplicate_names() {
        let (picked, other) = (id(), id());
        assert_eq!(
            resolve("@sam", &[(picked, "sam"), (other, "sam")]),
            vec![picked]
        );
    }

    #[test]
    fn resolve_dedups_and_handles_unicode() {
        let (zoe, jose) = (id(), id());
        let members = [(zoe, "Zoë"), (jose, "José")];
        assert_eq!(resolve("@zoë @José @zoë", &members), vec![zoe, jose]);
    }
}
