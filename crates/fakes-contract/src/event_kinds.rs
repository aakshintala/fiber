//! Shared event-kind assertions for test streams (`docs/testing.md`, "Event streams").

use serde_json::Value;

/// Reads an event kind or a wire name from an event-kind value.
pub trait KindName {
    /// Returns the event kind's wire name.
    fn kind_str(&self) -> &str;
}

impl KindName for Value {
    fn kind_str(&self) -> &str {
        let kind = self.get("kind").and_then(Value::as_str);
        assert!(
            kind.is_some(),
            "an event value has a string `kind` ({COUNT_DOC})"
        );
        kind.unwrap_or("<missing kind>")
    }
}

impl KindName for String {
    fn kind_str(&self) -> &str {
        self
    }
}

impl KindName for &str {
    fn kind_str(&self) -> &str {
        self
    }
}

/// Independently triggered lines have no position in an ordered projection
/// (`docs/testing.md`, "Event streams"). Fixed counts use the raw lines.
pub const UNORDERED_KINDS: &[&str] = &["clients", "session_status", "attention", "date_changed"];

/// The verbatim count rule the multiset calls cite
/// (`docs/testing.md`, "Event streams").
pub const COUNT_DOC: &str = r#"`docs/testing.md`, "Event streams": the event kinds as a set with counts, so a duplicated or missing event fails"#;

/// The relation a cited doc line promises between an exact kind pair.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Relation {
    /// The first kind appears before the second, with any lines between.
    After,
    /// The first kind sits immediately before the second after set-aside kinds are removed.
    JustBefore,
}

struct ResolvedPolicy<'a> {
    counted_set_aside: &'a [&'a str],
    ignore_job_delta: Option<&'a str>,
}

fn resolve_policy<'a, E: AsRef<str>>(
    expected: &[E],
    counted_set_aside: &'a [&'a str],
    ignore_job_delta: Option<&'a str>,
) -> Result<ResolvedPolicy<'a>, &'static str> {
    for kind in expected {
        let kind = kind.as_ref();
        if kind == "job_delta" && ignore_job_delta.is_some() {
            return Err("`job_delta` is expected and excluded");
        }
        if UNORDERED_KINDS.contains(&kind) && !counted_set_aside.contains(&kind) {
            return Err("a set-aside kind is expected but not counted");
        }
    }
    Ok(ResolvedPolicy {
        counted_set_aside,
        ignore_job_delta,
    })
}

/// Asserts a whole stream as a multiset: every ordered kind in `expected`,
/// plus each set-aside kind named in `counted_set_aside`. Other set-aside
/// kinds are ignored, as is `job_delta` when `ignore_job_delta` carries its
/// documented exception. `count_doc` is the verbatim count rule shown in a
/// failure. Contradictory policies panic and name `count_doc`.
#[track_caller]
pub fn assert_kinds_multiset(
    lines: &[impl KindName],
    expected: &[impl AsRef<str>],
    counted_set_aside: &[&str],
    ignore_job_delta: Option<&str>,
    count_doc: &str,
) {
    let policy = resolve_policy(expected, counted_set_aside, ignore_job_delta);
    assert!(
        policy.is_ok(),
        "contradictory policy: {} ({count_doc})",
        policy
            .as_ref()
            .err()
            .copied()
            .unwrap_or("unknown policy conflict")
    );
    let policy = policy.unwrap_or(ResolvedPolicy {
        counted_set_aside,
        ignore_job_delta,
    });

    let mut actual: Vec<&str> = Vec::with_capacity(lines.len());
    for line in lines {
        let kind = line.kind_str();
        if kind == "job_delta" && policy.ignore_job_delta.is_some() {
            continue;
        }
        if UNORDERED_KINDS.contains(&kind) && !policy.counted_set_aside.contains(&kind) {
            continue;
        }
        actual.push(kind);
    }
    let mut actual_sorted = actual;
    actual_sorted.sort_unstable();
    let mut expected_sorted: Vec<&str> = expected.iter().map(AsRef::as_ref).collect();
    expected_sorted.sort_unstable();
    assert_eq!(
        actual_sorted, expected_sorted,
        "event kinds as a set with counts ({count_doc})"
    );
}

/// Asserts an exact kind pair in one stream. `After` checks an ordered
/// subsequence. `JustBefore` checks adjacency after removing only the kinds
/// set aside by the testing contract. `doc` is the verbatim source line
/// promising the order.
#[track_caller]
pub fn assert_order(actual: &[impl KindName], pair: (&str, &str), relation: Relation, doc: &str) {
    let (first, second) = pair;
    let actual: Vec<&str> = actual.iter().map(KindName::kind_str).collect();
    let holds = match relation {
        Relation::After => {
            let mut seen_first = false;
            let mut holds = false;
            for kind in &actual {
                if *kind == first {
                    seen_first = true;
                } else if seen_first && *kind == second {
                    holds = true;
                    break;
                }
            }
            holds
        }
        Relation::JustBefore => {
            let ordered: Vec<&str> = actual
                .iter()
                .copied()
                .filter(|kind| !UNORDERED_KINDS.contains(kind))
                .collect();
            ordered
                .windows(2)
                .any(|window| window.first() == Some(&first) && window.get(1) == Some(&second))
        }
    };
    assert!(
        holds,
        "event kind `{first}` is not {relation:?} `{second}` in {actual:?} ({doc})"
    );
}

#[cfg(test)]
#[path = "event_kinds_tests.rs"]
mod tests;
