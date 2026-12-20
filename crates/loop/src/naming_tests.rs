use contract::ErrorCode;
use contract::events::{CallStatus, Control, Event, NamedBy, Notice, SessionNamed};
use contract::shapes::Failure;

use super::{Named, Naming, PINNED, by_person};

fn named(name: Option<&str>, by: NamedBy) -> Event {
    Event::SessionNamed(SessionNamed {
        name: name.map(str::to_owned),
        by,
    })
}

fn other() -> Event {
    Event::Notice(Notice {
        code: ErrorCode::BudgetExceeded,
        message: "over".into(),
        extension: None,
    })
}

#[test]
fn fold_tracks_the_latest_session_named() {
    type Case<'a> = (Vec<(Option<&'a str>, NamedBy)>, bool);
    let rows: Vec<Case<'_>> = vec![
        (vec![], false),
        (vec![(Some("Mine"), NamedBy::Person)], true),
        (vec![(None, NamedBy::Person)], false),
        (vec![(Some("Old"), NamedBy::Model)], false),
        (vec![(Some("fork of Mine"), NamedBy::Fork)], false),
        (
            vec![(Some("Mine"), NamedBy::Person), (None, NamedBy::Person)],
            false,
        ),
        (
            vec![
                (Some("Mine"), NamedBy::Person),
                (Some("New"), NamedBy::Model),
            ],
            false,
        ),
        (
            vec![
                (Some("Old"), NamedBy::Model),
                (Some("Mine"), NamedBy::Person),
            ],
            true,
        ),
    ];
    for (events, pinned) in rows {
        let mut naming = Naming::default();
        for (name, by) in events {
            naming.fold(&named(name, by));
        }
        assert_eq!(naming.pinned, pinned);
    }
}

#[test]
fn fold_ignores_other_events() {
    for pinned in [false, true] {
        let mut naming = Naming::default();
        if pinned {
            naming.fold(&named(Some("Mine"), NamedBy::Person));
        }
        naming.fold(&other());
        assert_eq!(naming.pinned, pinned);
    }
}

fn control_with(name: Option<&str>) -> Control {
    Control {
        compact: None,
        questions: None,
        skill: None,
        name: name.map(str::to_owned),
    }
}

#[test]
fn judge_writes_only_a_completed_call_with_a_name() {
    let with_name = control_with(Some("Fix the parser"));
    let compaction_only = Control {
        compact: Some("note".into()),
        questions: None,
        skill: None,
        name: None,
    };
    let statuses = [
        CallStatus::Completed,
        CallStatus::Failed,
        CallStatus::Cancelled,
        CallStatus::Denied,
    ];
    for status in statuses {
        for (pinned, control) in [
            (false, None),
            (false, Some(&compaction_only)),
            (true, None),
            (true, Some(&compaction_only)),
        ] {
            let naming = if pinned {
                let mut naming = Naming::default();
                naming.fold(&named(Some("Mine"), NamedBy::Person));
                naming
            } else {
                Naming::default()
            };
            assert!(matches!(naming.judge(status, control), Named::Nothing));
        }
        if status != CallStatus::Completed {
            assert!(matches!(
                Naming::default().judge(status, Some(&with_name)),
                Named::Nothing
            ));
        }
    }

    let Named::Write(wrote) = Naming::default().judge(CallStatus::Completed, Some(&with_name))
    else {
        panic!("expected a write");
    };
    assert_eq!(
        wrote,
        SessionNamed {
            name: Some("Fix the parser".into()),
            by: NamedBy::Model,
        }
    );

    let mut pinned = Naming::default();
    pinned.fold(&named(Some("Mine"), NamedBy::Person));
    let Named::Pinned(failure) = pinned.judge(CallStatus::Completed, Some(&with_name)) else {
        panic!("expected a pin");
    };
    assert_eq!(
        failure,
        Failure {
            code: ErrorCode::NamePinned,
            message: PINNED.to_owned(),
            retry_after_ms: None,
            provider: None,
        }
    );
}

#[test]
fn person_and_model_names_clean_controls_bidi_marks_and_zero_width_formatting() {
    let raw = "one\n\ttwo\u{001b}[31m\u{202e}\u{200b}\u{0007}end";
    let clean = "one  twoend";
    assert_eq!(by_person(raw.to_owned()).name.as_deref(), Some(clean));

    let Named::Write(model) =
        Naming::default().judge(CallStatus::Completed, Some(&control_with(Some(raw))))
    else {
        panic!("an unpinned model name is written");
    };
    assert_eq!(model.name.as_deref(), Some(clean));
}

#[test]
fn person_names_at_79_and_80_scalars_stay_whole_and_81_keeps_a_word_boundary() {
    let first_word = "é".repeat(74);
    let name_79 = format!("{first_word} {}", "a".repeat(4));
    let name_80 = format!("{first_word} {}", "a".repeat(5));
    let name_81 = format!("{first_word} {}", "a".repeat(6));

    assert_eq!(name_79.chars().count(), 79);
    assert_eq!(name_80.chars().count(), 80);
    assert_eq!(name_81.chars().count(), 81);
    assert_eq!(
        by_person(name_79.clone()).name.as_deref(),
        Some(name_79.as_str())
    );
    assert_eq!(
        by_person(name_80.clone()).name.as_deref(),
        Some(name_80.as_str())
    );
    assert_eq!(
        by_person(name_81).name.as_deref(),
        Some(format!("{first_word}…").as_str())
    );
}

#[test]
fn name_cleaning_removes_formatting_at_range_edges_and_keeps_adjacent_text() {
    let raw = "\u{200a}a\u{200b}b\u{200f}\u{2010}c\u{2029}d\u{202a}e\u{202e}\u{202f}f\u{205f}g\u{2060}h\u{206f}\u{2070}";
    let expected = "ab\u{2010}c\u{2029}de\u{202f}f\u{205f}gh\u{2070}";
    assert_eq!(by_person(raw.to_owned()).name.as_deref(), Some(expected));
}

#[test]
fn a_long_single_word_is_still_bounded_when_no_word_boundary_exists() {
    let raw = "x".repeat(81);
    let expected = format!("{}…", "x".repeat(79));
    let Some(actual) = by_person(raw).name else {
        panic!("a non-empty person name remains present after cleaning");
    };
    assert!(
        actual == expected,
        "the single-word fallback is capped at {} scalars, got {}",
        expected.chars().count(),
        actual.chars().count()
    );
}

#[test]
fn by_person_clears_only_on_the_exact_empty_string() {
    let cleared = by_person(String::new());
    assert_eq!(cleared.name, None);
    assert_eq!(cleared.by, NamedBy::Person);
    for (text, expected) in [("Mine", "Mine"), ("  Mine  ", "Mine  "), (" ", "")] {
        let kept = by_person(text.to_owned());
        assert_eq!(kept.name.as_deref(), Some(expected));
        assert_eq!(kept.by, NamedBy::Person);
    }
    let long = "x".repeat(61);
    let kept = by_person(long.clone());
    assert_eq!(kept.name.as_deref(), Some(long.as_str()));
    assert_eq!(kept.by, NamedBy::Person);
}

#[test]
fn leading_whitespace_is_removed_from_person_and_model_names() {
    let raw = " \t\n Reply [ci] only";
    let expected = "Reply [ci] only";
    assert_eq!(by_person(raw.to_owned()).name.as_deref(), Some(expected));

    let Named::Write(model) =
        Naming::default().judge(CallStatus::Completed, Some(&control_with(Some(raw))))
    else {
        panic!("an unpinned model name is written");
    };
    assert_eq!(model.name.as_deref(), Some(expected));
}

#[test]
fn csi_sequences_use_the_full_final_byte_range_and_keep_adjacent_text() {
    for final_byte in ['@', '~'] {
        let raw = format!("before\u{001b}[{final_byte}after[ci]");
        assert_eq!(by_person(raw).name.as_deref(), Some("beforeafter[ci]"));
    }
    for final_byte in ['?', '\u{007f}'] {
        let raw = format!("before\u{001b}[{final_byte}mafter[ci]");
        assert_eq!(by_person(raw).name.as_deref(), Some("beforeafter[ci]"));
    }
}

#[test]
fn literal_brackets_and_following_text_survive_without_escape_prefix() {
    assert_eq!(
        by_person("fix [ci] flake".to_owned()).name.as_deref(),
        Some("fix [ci] flake")
    );
}

#[test]
fn escape_without_csi_introducer_is_dropped_without_consuming_the_next_character() {
    assert_eq!(
        by_person("before\u{001b}Xafter".to_owned()).name.as_deref(),
        Some("beforeXafter")
    );
}
