//! Who a command like `/kick sam being rude` is about.
//!
//! Names may contain spaces and aren't unique, so the longest known name at
//! the start wins, and a name that several members share is refused instead of
//! guessed: kicking or writing to the wrong person can't be undone.

use iridium_protocol::EndpointId;

use super::mention::matches_at;
use crate::model::short_id;

/// Split `args` into the member it starts with and the rest.
///
/// `picked` are members chosen from the autocomplete list, which settles who
/// is meant. A short id, as shown in that list, works too.
pub fn split<'a>(
    args: &'a str,
    picked: &[(EndpointId, String)],
    members: &[(EndpointId, String)],
) -> Result<(EndpointId, &'a str), String> {
    let args = args.trim();
    let args = args.strip_prefix('@').unwrap_or(args);

    let picked = picked
        .iter()
        .filter(|(_, name)| matches_at(args, name))
        .max_by_key(|(_, name)| name.len());
    let longest = members
        .iter()
        .filter(|(_, name)| matches_at(args, name))
        .map(|(_, name)| name.len())
        .max();
    if let Some((id, name)) = picked
        && longest.is_none_or(|longest| name.len() >= longest)
    {
        return Ok((*id, rest(args, name.len())));
    }

    if let Some(longest) = longest {
        let mut ids: Vec<EndpointId> = members
            .iter()
            .filter(|(_, name)| name.len() == longest && matches_at(args, name))
            .map(|(id, _)| *id)
            .collect();
        ids.sort_unstable();
        ids.dedup();
        return if let [id] = ids.as_slice() {
            Ok((*id, rest(args, longest)))
        } else {
            let ids: Vec<String> = ids.iter().map(short_id).collect();
            let name = args.get(..longest).unwrap_or(args);
            Err(format!(
                "Several people go by {name}. Use an id instead: {}",
                ids.join(", ")
            ))
        };
    }

    let word = args.split_whitespace().next().unwrap_or_default();
    members
        .iter()
        .find(|(id, _)| short_id(id).eq_ignore_ascii_case(word))
        .map(|(id, _)| (*id, rest(args, word.len())))
        .ok_or_else(|| format!("Nobody here is called {word}. Type @ to pick from the list."))
}

fn rest(args: &str, from: usize) -> &str {
    args.get(from..).unwrap_or_default().trim()
}

#[cfg(test)]
mod tests {
    use iroh::SecretKey;

    use super::*;

    fn id() -> EndpointId {
        SecretKey::generate().public()
    }

    #[test]
    fn splits_the_name_from_what_follows() {
        let (sam, sam_lee) = (id(), id());
        let members = [(sam, "Sam".to_owned()), (sam_lee, "Sam Lee".to_owned())];
        let split = |args| split(args, &[], &members);
        assert_eq!(split("sam hi there"), Ok((sam, "hi there")));
        assert_eq!(split("@sam lee  hi"), Ok((sam_lee, "hi")));
        assert_eq!(split("Sam"), Ok((sam, "")));
        assert!(split("samantha hi").is_err());
    }

    #[test]
    fn shared_names_need_a_pick_or_an_id() {
        let (a, b) = (id(), id());
        let members = [(a, "sam".to_owned()), (b, "sam".to_owned())];
        let error = split("sam hi", &[], &members).unwrap_err();
        assert!(error.contains(&short_id(&a)) && error.contains(&short_id(&b)));
        let picked = [(b, "sam".to_owned())];
        assert_eq!(split("@sam hi", &picked, &members), Ok((b, "hi")));
        let by_id = format!("{} hi", short_id(&a));
        assert_eq!(split(&by_id, &[], &members), Ok((a, "hi")));
    }

    #[test]
    fn an_abandoned_pick_does_not_shadow_a_longer_name() {
        let (sam, sam_lee) = (id(), id());
        let members = [(sam, "sam".to_owned()), (sam_lee, "sam lee".to_owned())];
        let picked = [(sam, "sam".to_owned())];
        assert_eq!(split("sam lee hi", &picked, &members), Ok((sam_lee, "hi")));
    }
}
