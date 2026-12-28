use std::sync::Weak;

use serde_json::{Map, Value};

use super::{
    Answered, Ask, Asking, Cancel, Effects, EffectsError, Output, Tool, built_in_names,
    is_built_in, replace_ending,
};
use crate::clock::Wake;
use crate::emit::Emit;
use crate::events::Event;
use crate::provider::ToolDefinition;
use crate::shapes::{ContentPart, DeclaredEffects, Failure};
use crate::{ActionId, ErrorCode};

struct NeverCancelled;

impl Cancel for NeverCancelled {
    fn is_cancelled(&self) -> bool {
        false
    }

    fn subscribe(&self, _waker: Weak<dyn Wake>) {}
}

struct NoEmit;

impl Emit for NoEmit {
    fn emit(&self, _event: &Event) {}
}

struct NoAsk;

impl Ask for NoAsk {
    fn action(&self) -> ActionId {
        ActionId("a_1".into())
    }

    fn answerable(&self) -> bool {
        false
    }

    fn ask(&self, _asking: Asking) -> Answered {
        Answered::NoAnswer
    }
}

struct EchoTool;

impl Tool for EchoTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: "echo".into(),
            description: "echo".into(),
            input_schema: Value::Null,
            deferred: false,
            hosted: None,
        }
    }

    fn effects(&self, _arguments: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            deny_paths: Vec::new(),
            declared: DeclaredEffects {
                effects: vec![],
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: Some(String::new()),
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(
        &self,
        _arguments: &Map<String, Value>,
        _cancel: &dyn Cancel,
        _emit: &dyn Emit,
    ) -> Output {
        Output {
            content: vec![ContentPart::Text { text: "ran".into() }],
            ..Default::default()
        }
    }
}

/// The default `run_asking` runs `run`: a stub whose `run` returns a
/// non-default output sees exactly that output back.
#[test]
fn default_run_asking_forwards_to_run() {
    let tool = EchoTool;
    let arguments = Map::new();
    let cancel = NeverCancelled;
    let emit = NoEmit;
    let ask = NoAsk;
    let expected = tool.run(&arguments, &cancel, &emit);
    assert!(
        !expected.content.is_empty(),
        "the stub's run must return a non-default output"
    );
    assert_eq!(tool.run_asking(&arguments, &cancel, &emit, &ask), expected);
}

#[test]
fn person_approval_can_only_make_a_call_stricter() {
    let docs = include_str!("tool.rs");
    assert!(docs.contains("The declaration can only make this call stricter: it cannot grant permission, bypass a check, or change another call."));
}

#[test]
fn default_requires_no_person_approval() {
    assert!(!EchoTool.requires_person_approval(&Map::new()));
}

/// The default `guidelines` is `None`: a tool that declares none offers
/// no system-prompt lines.
#[test]
fn default_guidelines_is_none() {
    assert_eq!(EchoTool.guidelines(), None);
}

/// The default `review_note` is `None`: a tool with no per-call note adds
/// no line to the reviewer item.
#[test]
fn default_review_note_is_none() {
    assert_eq!(EchoTool.review_note(&Map::new()), None);
}

#[test]
fn default_compaction_note_is_none() {
    assert_eq!(EchoTool.compaction_note(&Map::new()), None);
}

/// `Display` writes the held message for both variants.
#[test]
fn effects_error_display_writes_the_held_message() {
    assert_eq!(
        format!("{}", EffectsError::Arguments("bad path".into())),
        "bad path"
    );
    assert_eq!(format!("{}", EffectsError::Tool("boom".into())), "boom");
}

#[test]
fn built_in_names_hold_the_built_ins_and_mcp_resources() {
    for name in ["read", "mcp_resources"] {
        assert!(is_built_in(name), "{name}");
        assert!(built_in_names().any(|built_in| built_in == name), "{name}");
    }
    assert!(!is_built_in("acme_deploy"));
    assert!(!built_in_names().any(|built_in| built_in == "acme_deploy"));
}

fn refusal(message: &str) -> Output {
    Output {
        content: vec![ContentPart::Text {
            text: format!("{message}\n"),
        }],
        error: Some(Failure {
            code: ErrorCode::InvalidArguments,
            message: message.to_owned(),
            provider: None,
            retry_after_ms: None,
        }),
        ..Output::default()
    }
}

#[test]
fn replacing_a_matching_ending_changes_the_error_and_the_first_text_part() {
    let mut output = refusal("\"Read it first.\" is stale. Read it first.");
    replace_ending(&mut output, " Read it first.", "");
    assert_eq!(output, refusal("\"Read it first.\" is stale."));
}

#[test]
fn replacing_an_ending_preserves_a_refusal_without_a_trailing_newline() {
    // `docs/tools.md`, "Which tools the model sees": remove Fiber's advice,
    // leaving the rest of the refusal unchanged.
    let mut output = refusal("Refused. Read it first.");
    output.content = vec![ContentPart::Text {
        text: "Refused. Read it first.".into(),
    }];
    replace_ending(&mut output, " Read it first.", "");
    assert_eq!(output.error.as_ref().unwrap().message, "Refused.");
    assert_eq!(
        output.content,
        vec![ContentPart::Text {
            text: "Refused.".into(),
        }]
    );
}

#[test]
fn replacing_an_ending_that_does_not_match_changes_nothing() {
    let mut output = refusal("Read it first. The file changed.");
    replace_ending(&mut output, "Read it first.", "Look again.");
    assert_eq!(output, refusal("Read it first. The file changed."));
}

#[test]
fn replacing_an_ending_leaves_an_output_with_no_error_unchanged() {
    let text = Output {
        content: vec![ContentPart::Text {
            text: "Read it first.".into(),
        }],
        ..Output::default()
    };
    let mut output = text.clone();
    replace_ending(&mut output, "Read it first.", "");
    assert_eq!(output, text);
}
