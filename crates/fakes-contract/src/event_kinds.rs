//! Shared event-kind assertions for test streams (`docs/testing.md`, "Event streams").

use std::sync::LazyLock;

use contract::events::EventKind;
use serde::Deserialize;
use serde_json::Value;

/// Reads a typed event kind from a kind-only value or a wire name.
pub trait KindName {
    /// Returns the event kind.
    fn kind(&self) -> EventKind;
}

fn named_kind(name: &str) -> EventKind {
    EventKind::from_name(name)
}

#[derive(Deserialize)]
struct KindOnly {
    #[serde(deserialize_with = "deserialize_kind")]
    kind: EventKind,
}

fn deserialize_kind<'de, D>(deserializer: D) -> Result<EventKind, D::Error>
where
    D: serde::Deserializer<'de>,
{
    String::deserialize(deserializer).map(|name| EventKind::from_name(&name))
}

fn value_kind(value: &Value) -> Result<EventKind, String> {
    let KindOnly { kind } = serde_json::from_value(value.clone())
        .map_err(|error| format!("value has no typed `kind`: {error}"))?;
    if let EventKind::Unknown(name) = &kind {
        Err(format!(
            "unknown event kind `{name}` (RULING-5482-3 requires hub lines to use their typed path)"
        ))
    } else {
        Ok(kind)
    }
}

impl KindName for Value {
    fn kind(&self) -> EventKind {
        let kind = value_kind(self);
        assert!(
            kind.is_ok(),
            "{} ({COUNT_DOC}; value={self})",
            kind.as_ref()
                .err()
                .map_or("invalid event kind", String::as_str)
        );
        kind.unwrap_or(EventKind::Unknown("invalid event kind".to_owned()))
    }
}

impl KindName for EventKind {
    fn kind(&self) -> EventKind {
        self.clone()
    }
}

impl KindName for String {
    fn kind(&self) -> EventKind {
        named_kind(self)
    }
}

impl KindName for &str {
    fn kind(&self) -> EventKind {
        named_kind(self)
    }
}

/// Independently triggered lines have no position in an ordered projection
/// (`docs/testing.md`, "Event streams"). Fixed counts use the raw lines.
pub static UNORDERED_KINDS: LazyLock<[EventKind; 4]> = LazyLock::new(|| {
    [
        EventKind::from_name("clients"),
        EventKind::from_name("session_status"),
        EventKind::from_name("attention"),
        EventKind::from_name("date_changed"),
    ]
});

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
    counted_set_aside: &'a [EventKind],
    ignore_job_delta: Option<&'a str>,
}

fn resolve_policy<'a>(
    expected: &[EventKind],
    counted_set_aside: &'a [EventKind],
    ignore_job_delta: Option<&'a str>,
) -> Result<ResolvedPolicy<'a>, &'static str> {
    let job_delta = EventKind::from_name("job_delta");
    for kind in expected {
        if kind == &job_delta && ignore_job_delta.is_some() {
            return Err("`job_delta` is expected and excluded");
        }
        if UNORDERED_KINDS.contains(kind) && !counted_set_aside.contains(kind) {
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
    expected: &[impl KindName],
    counted_set_aside: &[&str],
    ignore_job_delta: Option<&str>,
    count_doc: &str,
) {
    let expected: Vec<EventKind> = expected.iter().map(KindName::kind).collect();
    let counted_set_aside: Vec<EventKind> = counted_set_aside
        .iter()
        .map(|kind| named_kind(kind))
        .collect();
    let policy = resolve_policy(&expected, &counted_set_aside, ignore_job_delta);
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
        counted_set_aside: &counted_set_aside,
        ignore_job_delta,
    });

    let job_delta = EventKind::from_name("job_delta");
    let mut actual: Vec<EventKind> = Vec::with_capacity(lines.len());
    for line in lines {
        let kind = line.kind();
        if kind == job_delta && policy.ignore_job_delta.is_some() {
            continue;
        }
        if UNORDERED_KINDS.contains(&kind) && !policy.counted_set_aside.contains(&kind) {
            continue;
        }
        actual.push(kind);
    }
    let mut actual_sorted = actual;
    actual_sorted.sort_unstable_by(|left, right| left.name().cmp(right.name()));
    let mut expected_sorted = expected;
    expected_sorted.sort_unstable_by(|left, right| left.name().cmp(right.name()));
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
    let first = named_kind(pair.0);
    let second = named_kind(pair.1);
    let actual: Vec<EventKind> = actual.iter().map(KindName::kind).collect();
    let holds = match relation {
        Relation::After => {
            let mut seen_first = false;
            let mut holds = false;
            for kind in &actual {
                if kind == &first {
                    seen_first = true;
                } else if seen_first && kind == &second {
                    holds = true;
                    break;
                }
            }
            holds
        }
        Relation::JustBefore => {
            let ordered: Vec<&EventKind> = actual
                .iter()
                .filter(|kind| !UNORDERED_KINDS.contains(*kind))
                .collect();
            ordered.windows(2).any(|window| {
                window.first().copied() == Some(&first) && window.get(1).copied() == Some(&second)
            })
        }
    };
    assert!(
        holds,
        "event kind {first:?} is not {relation:?} {second:?} in {actual:?} ({doc})"
    );
}

#[cfg(test)]
#[path = "event_kinds_tests.rs"]
mod tests;
