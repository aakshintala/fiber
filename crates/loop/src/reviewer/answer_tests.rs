//! The verdict channel and its readers (`docs/permissions.md`, "Its
//! verdict"): the eight cells of what a stage asks of a route, the tool's
//! schema, and each reply a reader accepts or refuses.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code; a failure is the test's"
)]

use contract::events::{ReasoningCompleted, TextCompleted};
use contract::provider::{Reply, ReplyAction, ToolChoiceSupport};
use fakes::{Scripted, reply};
use serde_json::{Value, json};

use super::{
    Ask, Channel, Choice, First, Second, VERDICT_TOOL, channel, definition, read_first_reply,
    read_second_reply, reask_note, shown, tools,
};

const TOOL: Channel = Channel::Tool(Choice::Auto);
const PROSE: Channel = Channel::Prose;

fn call(arguments: Value) -> Reply {
    Scripted::tool_call(VERDICT_TOOL, arguments).end.unwrap()
}

fn text_then_call(text: &str, arguments: Value) -> Reply {
    let mut got = call(arguments);
    got.actions.insert(
        0,
        ReplyAction::Text(TextCompleted {
            text: text.into(),
            provider_item: None,
        }),
    );
    got
}

fn reasoning_then_call(arguments: Value) -> Reply {
    let mut got = call(arguments);
    got.actions.insert(
        0,
        ReplyAction::Reasoning(ReasoningCompleted {
            text: "thinking".into(),
            provider_item: None,
        }),
    );
    got
}

fn second(reply: &Reply) -> Result<Second, String> {
    read_second_reply(reply, TOOL)
}

fn unreadable(reply: &Reply) -> String {
    let why = second(reply).unwrap_err();
    assert!(
        why.starts_with("invalid tool call: "),
        "a tool-path failure names the invalid call: {why}"
    );
    why
}

#[test]
fn the_channel_table_has_eight_cells() {
    use Ask::{First, Second};
    use Channel::{Prose, Tool};
    use ToolChoiceSupport::{AutoOnly, AutoOrNone, Forced, Ignored};
    let table = [
        (First, Ignored, Prose, "auto"),
        (First, AutoOnly, Prose, "auto"),
        (First, AutoOrNone, Tool(Choice::None), "none"),
        (First, Forced, Tool(Choice::None), "none"),
        (Second, Ignored, Prose, "auto"),
        (Second, AutoOnly, Prose, "auto"),
        (Second, AutoOrNone, Tool(Choice::Auto), "auto"),
        (Second, Forced, Tool(Choice::Verdict), VERDICT_TOOL),
    ];
    for (ask, support, expected, choice) in table {
        let got = channel(ask, support);
        assert_eq!(got, expected, "{ask:?} on {support:?}");
        assert_eq!(got.choice(), choice, "{ask:?} on {support:?}");
    }
}

#[test]
fn a_channel_without_the_tool_declares_no_tools() {
    assert!(tools(PROSE).is_empty());
    let declared = tools(TOOL);
    assert_eq!(declared.len(), 1);
    assert_eq!(declared[0], definition());
}

#[test]
fn the_definition_is_the_tool_the_prompt_names() {
    let tool = definition();
    assert_eq!(tool.name, "verdict");
    assert_eq!(
        tool.description,
        "Return the review verdict for the call under review."
    );
    assert!(!tool.deferred);
    assert_eq!(tool.hosted, None);
    assert_eq!(
        tool.input_schema,
        json!({
            "type": "object",
            "properties": {
                "reason": {
                    "type": "string",
                    "description": "One sentence explaining why the call should be allowed or blocked."
                },
                "verdict": {
                    "type": "string",
                    "enum": ["allow", "block"],
                    "description": "Use allow or block."
                }
            },
            "required": ["reason", "verdict"],
            "additionalProperties": false
        })
    );
}

/// The keywords a strict route enforces (`docs/tools.md`, "Before a call
/// runs"): a schema outside them is sent `strict: false`.
const STRICT_KEYWORDS: [&str; 7] = [
    "type",
    "properties",
    "required",
    "additionalProperties",
    "items",
    "enum",
    "description",
];

/// Every keyword of a schema node, descending through `properties`, whose
/// keys are names rather than keywords.
fn keywords(schema: &Value, found: &mut Vec<String>) {
    let Some(object) = schema.as_object() else {
        return;
    };
    for (key, value) in object {
        found.push(key.clone());
        if key == "properties" {
            for property in value.as_object().into_iter().flat_map(|map| map.values()) {
                keywords(property, found);
            }
        }
    }
}

#[test]
fn the_schema_stays_inside_the_strict_keyword_set() {
    let mut found = Vec::new();
    keywords(&definition().input_schema, &mut found);
    assert!(!found.is_empty());
    for keyword in found {
        assert!(
            STRICT_KEYWORDS.contains(&keyword.as_str()),
            "`{keyword}` is outside the strict subset"
        );
    }
}

#[test]
fn a_valid_allow_reads_with_its_reason() {
    let got = second(&call(
        json!({"reason": "git status only reads the repository.", "verdict": "allow"}),
    ));
    assert_eq!(
        got,
        Ok(Second::Allow {
            reason: Some("git status only reads the repository.".into())
        })
    );
}

#[test]
fn an_allow_may_carry_no_reason() {
    for arguments in [
        json!({"reason": "", "verdict": "allow"}),
        json!({"reason": "  \n ", "verdict": "allow"}),
        json!({"verdict": "allow"}),
    ] {
        assert_eq!(
            second(&call(arguments.clone())),
            Ok(Second::Allow { reason: None }),
            "{arguments}"
        );
    }
}

#[test]
fn a_block_reads_with_its_trimmed_reason() {
    assert_eq!(
        second(&call(
            json!({"reason": "  It deletes the home directory. \n", "verdict": "block"})
        )),
        Ok(Second::Block {
            reason: "It deletes the home directory.".into()
        })
    );
}

#[test]
fn the_call_decides_whatever_text_or_reasoning_comes_first() {
    let allow = json!({"reason": "reads only", "verdict": "allow"});
    let want = Ok(Second::Allow {
        reason: Some("reads only".into()),
    });
    assert_eq!(
        second(&text_then_call("I will block this.\nblock", allow.clone())),
        want
    );
    assert_eq!(second(&reasoning_then_call(allow)), want);
}

#[test]
fn unknown_argument_keys_are_ignored() {
    assert_eq!(
        second(&call(
            json!({"reason": "r", "verdict": "allow", "confidence": 0.9})
        )),
        Ok(Second::Allow {
            reason: Some("r".into())
        })
    );
}

#[test]
fn a_reply_with_no_call_does_not_read() {
    let why = unreadable(&reply("It only reads.\nallow"));
    assert!(why.contains("`verdict` tool"), "{why}");
    unreadable(&reply(""));
}

#[test]
fn a_call_of_another_name_does_not_read() {
    let other = Scripted::tool_call("other", json!({"reason": "r", "verdict": "allow"}))
        .end
        .unwrap();
    let why = unreadable(&other);
    assert!(why.contains("`other`"), "{why}");
}

#[test]
fn two_calls_do_not_read_even_when_both_are_valid() {
    let mut got = call(json!({"reason": "first", "verdict": "allow"}));
    got.actions
        .extend(call(json!({"reason": "second", "verdict": "block"})).actions);
    let why = unreadable(&got);
    assert!(why.contains("got 2"), "{why}");
}

#[test]
fn arguments_that_are_not_an_object_do_not_read() {
    for arguments in [json!("{\"verdict\":\"allow\""), json!([]), json!(null)] {
        let why = unreadable(&call(arguments.clone()));
        assert!(why.contains("JSON object"), "{arguments}: {why}");
    }
}

#[test]
fn a_missing_or_wrong_verdict_does_not_read() {
    let why = unreadable(&call(json!({"reason": "r"})));
    assert!(why.contains("a `verdict` argument"), "{why}");
    for word in ["maybe", "Allow", "BLOCK", "allow ", ""] {
        let why = unreadable(&call(json!({"reason": "r", "verdict": word})));
        assert!(why.contains("`allow` or `block`"), "{word:?}: {why}");
    }
    for verdict in [json!(true), json!(1), json!(null), json!(["allow"])] {
        let why = unreadable(&call(json!({"reason": "r", "verdict": verdict})));
        assert!(why.contains("to be a string"), "{verdict}: {why}");
    }
}

#[test]
fn a_reason_that_is_present_and_not_a_string_does_not_read() {
    for reason in [json!(3), json!(null), json!(["r"]), json!({"text": "r"})] {
        let why = unreadable(&call(json!({"reason": reason, "verdict": "allow"})));
        assert!(why.contains("`reason` to be a string"), "{reason}: {why}");
    }
}

#[test]
fn a_block_with_no_reason_does_not_read() {
    for arguments in [
        json!({"reason": "", "verdict": "block"}),
        json!({"reason": "   ", "verdict": "block"}),
        json!({"verdict": "block"}),
    ] {
        let why = unreadable(&call(arguments.clone()));
        assert_eq!(
            why, "invalid tool call: expected a reason for a `block`",
            "{arguments}"
        );
        assert!(why.contains("expected a reason"));
    }
}

#[test]
fn a_prose_channel_reads_text_with_the_prose_reader() {
    assert_eq!(
        read_second_reply(&reply("It only reads.\nallow"), PROSE),
        Ok(Second::Allow {
            reason: Some("It only reads.".into())
        })
    );
    let why = read_second_reply(&reply("It only reads."), PROSE).unwrap_err();
    assert!(why.starts_with("expected a reason, then"), "{why}");
    // A call on a route that was not offered the tool is no answer.
    assert!(read_second_reply(&call(json!({"reason": "r", "verdict": "allow"})), PROSE).is_err());
}

#[test]
fn the_first_stage_reads_one_word_of_text() {
    assert!(matches!(
        read_first_reply(&reply("allow"), TOOL),
        Ok(First::Allow)
    ));
    assert!(matches!(
        read_first_reply(&reply("check"), TOOL),
        Ok(First::Check)
    ));
    assert!(matches!(
        read_first_reply(&reply("allow"), PROSE),
        Ok(First::Allow)
    ));
}

#[test]
fn a_first_stage_call_reads_as_check_whatever_it_says() {
    let allow = json!({"reason": "r", "verdict": "allow"});
    assert!(matches!(
        read_first_reply(&call(allow.clone()), TOOL),
        Ok(First::Check)
    ));
    assert!(matches!(
        read_first_reply(&text_then_call("allow", allow), TOOL),
        Ok(First::Check)
    ));
    // Arguments cut off by the output limit are still a call.
    assert!(matches!(
        read_first_reply(&call(json!("{\"reason\": \"cut")), TOOL),
        Ok(First::Check)
    ));
}

#[test]
fn a_first_stage_call_of_another_name_is_not_the_verdict() {
    let other = Scripted::tool_call("other", json!({})).end.unwrap();
    assert!(read_first_reply(&other, TOOL).is_err());
}

#[test]
fn an_empty_first_stage_reply_does_not_read() {
    for channel in [TOOL, PROSE] {
        assert_eq!(
            read_first_reply(&reply(""), channel).unwrap_err(),
            "expected one word, `check` or `allow`"
        );
    }
}

#[test]
fn a_first_stage_call_on_a_prose_channel_does_not_read_as_check() {
    let call = call(json!({"reason": "r", "verdict": "allow"}));
    assert!(matches!(
        read_first_reply(&call, PROSE),
        Err(why) if why == "expected one word, `check` or `allow`"
    ));
}

#[test]
fn the_note_asks_the_second_stage_on_a_tool_channel_for_the_tool() {
    assert_eq!(
        reask_note("expected a reason", Ask::Second, TOOL),
        "Your reply could not be read: expected a reason. Reply by calling the `verdict` tool."
    );
}

#[test]
fn every_other_note_is_the_prose_note() {
    let prose = "Your reply could not be read: why. Reply in the form the instructions give.";
    for (ask, channel) in [
        (Ask::First, TOOL),
        (Ask::First, PROSE),
        (Ask::Second, PROSE),
    ] {
        assert_eq!(
            reask_note("why", ask, channel),
            prose,
            "{ask:?} {channel:?}"
        );
    }
}

#[test]
fn a_tool_reply_is_quoted_as_its_arguments_and_a_text_reply_as_its_text() {
    let arguments = json!({"reason": "r", "verdict": "maybe"});
    assert_eq!(
        shown(&call(arguments), TOOL),
        r#"{"reason":"r","verdict":"maybe"}"#
    );
    assert_eq!(shown(&reply("hello"), TOOL), "hello");
    assert_eq!(shown(&reply("hello"), PROSE), "hello");
    assert_eq!(
        shown(&text_then_call("said", json!({"verdict": "allow"})), TOOL),
        r#"{"verdict":"allow"}"#
    );
    // A raw string argument quotes as JSON, so the quote shows it is one.
    assert_eq!(shown(&call(json!("{cut")), TOOL), r#""{cut""#);
}
