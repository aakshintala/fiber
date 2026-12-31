//! The model picker's filter (`docs/tui.md`, "Swapped views"): each
//! space-separated word of the query must match, in order but not
//! necessarily next to each other and ignoring case, the model's
//! provider, id or display name. A word with a `/` may also match the
//! model's `provider/id`. The filter keeps the list's order and only
//! drops rows.

use crate::catalogue::ModelEntry;

/// Whether two characters match ignoring case, compared one char at a
/// time, so hit indices always match the id's chars.
fn folds(left: char, right: char) -> bool {
    left.to_lowercase().eq(right.to_lowercase())
}

/// Whether `word` is an in-order subsequence of `field`, ignoring case.
fn subseq(field: &str, word: &str) -> bool {
    let mut chars = field.chars();
    word.chars()
        .all(|wanted| chars.any(|got| folds(got, wanted)))
}

/// Whether one word matches a model: an in-order, case-insensitive
/// subsequence of the provider, the id, or the display name when one is
/// named. Only a word with a `/` spans two fields: it may also match
/// `provider/id`.
fn matches_field(provider: &str, id: &str, name: Option<&str>, word: &str) -> bool {
    subseq(provider, word)
        || subseq(id, word)
        || name.is_some_and(|name| subseq(name, word))
        || (word.contains('/') && subseq(&format!("{provider}/{id}"), word))
}

/// Whether `entry` matches `query`: every space-separated word matches
/// its provider, id, display name or, with a `/`, `provider/id`.
/// An empty or whitespace-only query matches everything.
pub(crate) fn matches(entry: &ModelEntry, query: &str) -> bool {
    query
        .split_whitespace()
        .all(|word| matches_field(&entry.provider, &entry.id, entry.name.as_deref(), word))
}

/// Whether a left-out model matches `query` by the same word rule as
/// [`matches`].
/// An empty or whitespace-only query matches.
pub(crate) fn matches_left_out(provider: &str, id: &str, name: Option<&str>, query: &str) -> bool {
    query
        .split_whitespace()
        .all(|word| matches_field(provider, id, name, word))
}

/// Whether `name` matches `query` by the same word rule as [`matches`]:
/// every space-separated word is an in-order, case-insensitive
/// subsequence of the name. An empty or whitespace-only query matches.
pub(crate) fn matches_name(name: &str, query: &str) -> bool {
    query.split_whitespace().all(|word| subseq(name, word))
}

/// One flag per char of `id`: each word that is an in-order subsequence
/// of the id, matched greedily from the left, marks the chars it took.
/// A word with a `/` that is not one marks the id's chars it took of
/// `provider/id`, when a `provider` is given. A word that matches nowhere
/// contributes no partial hits; the flags union across words.
pub(crate) fn id_hits(provider: Option<&str>, id: &str, query: &str) -> Vec<bool> {
    let mut hits = vec![false; id.chars().count()];
    for word in query.split_whitespace() {
        let take = taken(id, word).or_else(|| {
            let provider = provider.filter(|_| word.contains('/'))?;
            let skip = provider.chars().count() + 1;
            let take = taken(&format!("{provider}/{id}"), word)?;
            Some(take.iter().filter_map(|at| at.checked_sub(skip)).collect())
        });
        for index in take.into_iter().flatten() {
            if let Some(hit) = hits.get_mut(index) {
                *hit = true;
            }
        }
    }
    hits
}

/// The indices of the chars of `field` that `word` takes, matched
/// greedily from the left, or none when it is not a subsequence.
fn taken(field: &str, word: &str) -> Option<Vec<usize>> {
    let mut chars = field.chars().enumerate();
    word.chars()
        .map(|wanted| chars.find(|(_, got)| folds(*got, wanted)).map(|(at, _)| at))
        .collect()
}

#[cfg(test)]
#[path = "filter_tests.rs"]
mod tests;
