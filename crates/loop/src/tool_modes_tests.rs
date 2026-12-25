//! Switched-off tools leave the preamble and are never run
//! (`docs/tools.md`, "Which tools the model sees").

use std::sync::{Arc, Mutex};

use contract::emit::Emit;
use contract::events::{EventKind, TextDelta, ToolCallArgumentsDelta, ToolCallRequested};
use contract::inbox::{Ack, Delivery, Message};
use contract::provider::{
    CostLookup, Delta, ModelCall, ModelRequest, Provider, ReplyAction, ToolDefinition,
};
use contract::shapes::{ContentPart, DeclaredEffects, Effect, Origin, Sender};
use contract::tool::{Ask, BUILT_IN_TOOLS, Cancel, Effects, EffectsError, Output, Tool};
use contract::{CommandId, Envelope};
use fakes::{Scripted, ScriptedProvider, reply};
use serde_json::{Map, Value, json};

use crate::test_world::Builder;
use crate::{ToolModes, ToolSearchFactory};

/// A tool under `name` that records its runs. `inner` makes a run call
/// that tool through the script's runner.
struct Fake {
    name: &'static str,
    deferred: bool,
    hosted: bool,
    inner: Option<&'static str>,
    ran: Arc<Mutex<Vec<&'static str>>>,
    returned: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn new(name: &'static str, ran: &Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            name,
            deferred: false,
            hosted: false,
            inner: None,
            ran: Arc::clone(ran),
            returned: Arc::default(),
        }
    }
}

impl Tool for Fake {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition {
            name: self.name.into(),
            description: format!("The {} tool.", self.name),
            input_schema: json!({"type": "object", "properties": {}}),
            deferred: self.deferred,
            hosted: self.hosted.then(|| "web_search_20250305".to_owned()),
        }
    }

    fn guidelines(&self) -> Option<String> {
        Some(format!("Guideline for {}.", self.name))
    }

    fn effects(&self, _: &Map<String, Value>) -> Result<Effects, EffectsError> {
        Ok(Effects {
            declared: DeclaredEffects {
                effects: vec![Effect::Reads],
                reversible: true,
                paths: None,
                confined: false,
            },
            subject: None,
            prefix: None,
            always_reviewed: false,
            review_when_confined: false,
            hosts: None,
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        self.ran.lock().unwrap().push(self.name);
        Output::default()
    }

    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let output = self.run(arguments, cancel, emit);
        if let Some(inner) = self.inner
            && let Some(runner) = ask.inner_calls()
        {
            let seen = match runner.run("ext", inner, json!({})) {
                Ok(done) => serde_json::to_string(&done).unwrap(),
                Err(error) => error,
            };
            self.returned.lock().unwrap().push(seen);
        }
        output
    }
}

/// A provider that defers, so the loop declares a search tool.
struct Deferring(Arc<ScriptedProvider>);

impl Provider for Deferring {
    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        self.0.call(request)
    }

    fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        self.0.wire_tools(tools)
    }

    fn cost_lookup(&self) -> Option<Arc<dyn CostLookup>> {
        self.0.cost_lookup()
    }

    fn defers(&self) -> bool {
        true
    }
}

fn modes(default_off: bool, named: &[(&str, bool)]) -> ToolModes {
    ToolModes {
        tools: named.iter().map(|(n, on)| ((*n).to_owned(), *on)).collect(),
        default_off,
    }
}

fn prompt() -> Delivery {
    Delivery::Prompt(
        Message {
            content: vec![ContentPart::Text { text: "go".into() }],
            sender: Sender {
                origin: Origin::Driver,
                command_id: Some(CommandId("c_1".into())),
            },
        },
        Ack(Box::new(|_| {})),
    )
}

/// A reply calling `name` with no arguments.
fn calls(name: &str) -> Scripted {
    let mut end = reply("");
    end.actions.push(ReplyAction::ToolCall(ToolCallRequested {
        name: name.into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    }));
    Scripted {
        deltas: vec![
            Delta::Text(TextDelta { text: "".into() }),
            Delta::ToolCallArguments(ToolCallArgumentsDelta {
                index: 0,
                name: Some(name.into()),
                text: "{}".into(),
            }),
        ],
        end: Ok(end),
    }
}

struct Ran {
    requests: Vec<ModelRequest>,
    lines: Vec<Envelope>,
}

/// One turn over `tools` with `modes`, answered by `script`.
fn turn(script: Vec<Scripted>, tools: Vec<Arc<dyn Tool>>, modes: ToolModes) -> Ran {
    let started = Builder::new(script)
        .tools(tools)
        .watch()
        .wire(move |mut looped| {
            looped.prompt.modes = modes;
            looped
        })
        .build();
    let mut looped = started.looped;
    started.inbox.send(prompt()).unwrap();
    looped.turn().unwrap();
    // Every line up to the turn's end, notices included: the log holds only
    // the durable ones.
    let mut watcher = started.watcher.unwrap();
    let mut lines = Vec::new();
    while let Ok(Some(line)) = watcher.recv() {
        let ended = line.kind() == EventKind::TurnCompleted;
        lines.push(line);
        if ended {
            break;
        }
    }
    Ran {
        requests: started.scripted_provider.requests(),
        lines,
    }
}

fn every_built_in(ran: &Arc<Mutex<Vec<&'static str>>>, leave_out: &str) -> Vec<Arc<dyn Tool>> {
    BUILT_IN_TOOLS
        .iter()
        .filter(|name| **name != leave_out)
        .map(|name| {
            let mut tool = Fake::new(name, ran);
            tool.hosted = *name == "web_search";
            Arc::new(tool) as Arc<dyn Tool>
        })
        .collect()
}

#[test]
fn each_built_in_off_alone_leaves_the_others_byte_for_byte() {
    let ran = Arc::default();
    for name in BUILT_IN_TOOLS {
        let off = turn(
            vec![Scripted::text("done")],
            every_built_in(&ran, ""),
            modes(false, &[(name, false)]),
        );
        let absent = turn(
            vec![Scripted::text("done")],
            every_built_in(&ran, name),
            ToolModes::default(),
        );
        assert_eq!(off.requests[0].tools, absent.requests[0].tools, "{name}");
        assert_eq!(
            off.requests[0].system_prompt, absent.requests[0].system_prompt,
            "{name}"
        );
        assert!(
            !off.requests[0]
                .system_prompt
                .contains(&format!("Guideline for {name}.")),
            "{name}"
        );
        assert!(
            off.requests[0].tools.iter().all(|tool| tool.name != *name),
            "{name}"
        );
    }
}

#[test]
fn every_built_in_off_leaves_no_definition_and_no_guideline_but_other_tools_stay() {
    let ran = Arc::default();
    let mut tools = every_built_in(&ran, "");
    tools.push(Arc::new(Fake::new("codemode", &ran)));
    let seen = turn(vec![Scripted::text("done")], tools, modes(true, &[]));
    let names: Vec<&str> = seen.requests[0].tools.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["codemode"]);
    for name in BUILT_IN_TOOLS {
        assert!(
            !seen.requests[0]
                .system_prompt
                .contains(&format!("Guideline for {name}.")),
            "{name}"
        );
    }
    let kept = turn(
        vec![Scripted::text("done")],
        every_built_in(&ran, ""),
        modes(true, &[("shell", true)]),
    );
    let names: Vec<&str> = kept.requests[0].tools.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["shell"]);
}

#[test]
fn every_tool_named_on_sends_the_same_request_as_no_modes() {
    let ran = Arc::default();
    let named: Vec<(&str, bool)> = BUILT_IN_TOOLS.iter().map(|name| (*name, true)).collect();
    let on = turn(
        vec![Scripted::text("done")],
        every_built_in(&ran, ""),
        modes(false, &named),
    );
    let none = turn(
        vec![Scripted::text("done")],
        every_built_in(&ran, ""),
        ToolModes::default(),
    );
    assert_eq!(on.requests[0].tools, none.requests[0].tools);
    assert_eq!(on.requests[0].system_prompt, none.requests[0].system_prompt);
}

/// The completions logged, each with its error code if any.
fn completions(lines: &[Envelope]) -> Vec<Value> {
    lines
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallCompleted)
        .map(|line| Value::Object(line.payload.clone()))
        .collect()
}

#[test]
fn a_call_to_an_off_tool_fails_unknown_tool_and_never_starts() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let seen = turn(
        vec![calls("read"), Scripted::text("done")],
        vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("write", &ran)),
        ],
        modes(false, &[("read", false)]),
    );
    assert!(ran.lock().unwrap().is_empty());
    assert!(
        seen.lines
            .iter()
            .all(|line| line.kind() != EventKind::ToolCallStarted)
    );
    let done = completions(&seen.lines);
    assert_eq!(done[0]["error"]["code"], "unknown_tool");
    let message = done[0]["error"]["message"].as_str().unwrap();
    assert_eq!(message, "No tool is named `read`. The tools are `write`.");
}

#[test]
fn a_script_cannot_call_an_off_tool() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let mut outer = Fake::new("codemode", &ran);
    outer.inner = Some("read");
    let returned = Arc::clone(&outer.returned);
    let seen = turn(
        vec![calls("codemode"), Scripted::text("done")],
        vec![Arc::new(outer), Arc::new(Fake::new("read", &ran))],
        modes(true, &[]),
    );
    assert_eq!(*ran.lock().unwrap(), ["codemode"]);
    let returned = returned.lock().unwrap();
    assert!(returned[0].contains("unknown_tool"), "{returned:?}");
    let started = seen
        .lines
        .iter()
        .filter(|line| line.kind() == EventKind::ToolCallStarted)
        .count();
    assert_eq!(started, 1, "only the outer call starts");
}

#[test]
fn a_call_that_had_started_does_not_start_again_once_its_tool_is_off() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let started = Builder::new(Vec::new())
        .tools(vec![Arc::new(Fake::new("read", &ran))])
        .wire(|mut looped| {
            looped.prompt.modes = modes(true, &[]);
            looped
        })
        .build();
    let call = ToolCallRequested {
        name: "read".into(),
        arguments: json!({}),
        provider_id: None,
        repair: None,
        ran_by: None,
        provider_item: None,
    };
    for logged in [None, Some((Map::new(), Vec::new()))] {
        let failed = started
            .looped
            .started_again(&call, logged)
            .err()
            .expect("an off tool is not prepared");
        assert_eq!(
            failed.error.as_ref().map(|error| error.code.clone()),
            Some(contract::ErrorCode::UnknownTool)
        );
    }
}

#[test]
fn a_mode_for_an_unknown_name_is_a_notice_and_the_session_runs() {
    let ran = Arc::default();
    let seen = turn(
        vec![Scripted::text("done")],
        vec![Arc::new(Fake::new("read", &ran))],
        modes(false, &[("nope", false), ("jobs", false), ("read", true)]),
    );
    let notices: Vec<&str> = seen
        .lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .filter_map(|line| line.payload["message"].as_str())
        .collect();
    assert_eq!(
        notices,
        ["`tools.\"nope\".mode` has no effect: no tool is named `nope`."]
    );
    assert_eq!(seen.requests.len(), 1);
}

#[test]
fn with_tool_search_off_every_tool_is_declared_in_full() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let search_ran = Arc::clone(&ran);
    let factory: ToolSearchFactory =
        Arc::new(move |_, _| Arc::new(Fake::new("tool_search", &search_ran)) as Arc<dyn Tool>);
    for (off, expected) in [
        (false, ["later", "tool_search"].as_slice()),
        (true, &["later"]),
    ] {
        let mut later = Fake::new("later", &ran);
        later.deferred = true;
        let factory = Arc::clone(&factory);
        let named: &[(&str, bool)] = if off { &[("tool_search", false)] } else { &[] };
        let started = Builder::new(vec![Scripted::text("done")])
            .tools(vec![Arc::new(later)])
            .wrap_provider(|inner, _| Arc::new(Deferring(inner)) as Arc<dyn Provider>)
            .wire(move |mut looped| {
                looped.prompt.modes = modes(false, named);
                looped.tool_search(factory)
            })
            .build();
        let mut looped = started.looped;
        started.inbox.send(prompt()).unwrap();
        looped.turn().unwrap();
        let request = started.scripted_provider.requests().remove(0);
        let names: Vec<&str> = request.tools.iter().map(|t| &*t.name).collect();
        assert_eq!(names, expected, "off {off}");
        let later = request.tools.iter().find(|t| t.name == "later").unwrap();
        assert_eq!(later.deferred, !off, "off {off}");
    }
}
