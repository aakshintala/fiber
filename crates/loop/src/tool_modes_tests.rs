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
use contract::tool::{
    Ask, BUILT_IN_TOOLS, Cancel, Effects, EffectsError, Output, Tool, built_in_names,
};
use contract::{CommandId, Envelope, SessionId};
use fakes::{Scripted, ScriptedProvider, reply};
use serde_json::{Map, Value, json};

use crate::test_world::{Builder, Started};
use crate::{ToolMode, ToolModes, ToolSearchFactory};

/// A tool under `name` that records its runs. `inner` makes a run call
/// that tool through the script's runner.
struct Fake {
    name: &'static str,
    deferred: bool,
    hosted: bool,
    inner: Option<&'static str>,
    /// Whether it registers as a tool that runs scripts.
    scripts: bool,
    /// The tool a run looks up.
    looks: Option<&'static str>,
    /// The deferred tools a run reports it loaded.
    loads: Option<&'static str>,
    ran: Arc<Mutex<Vec<&'static str>>>,
    /// Bytes of text its result holds.
    says: usize,
    returned: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn new(name: &'static str, ran: &Arc<Mutex<Vec<&'static str>>>) -> Self {
        Self {
            name,
            deferred: false,
            hosted: false,
            inner: None,
            scripts: false,
            looks: None,
            loads: None,
            ran: Arc::clone(ran),
            says: 0,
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

    fn runs_scripts(&self) -> bool {
        self.scripts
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
            deny_paths: Vec::new(),
        })
    }

    fn run(&self, _: &Map<String, Value>, _: &dyn Cancel, _: &dyn Emit) -> Output {
        self.ran.lock().unwrap().push(self.name);
        let text = "x".repeat(self.says);
        Output {
            content: vec![ContentPart::Text { text }],
            loaded: self.loads.map(|name| vec![name.to_owned()]),
            ..Output::default()
        }
    }

    fn run_asking(
        &self,
        arguments: &Map<String, Value>,
        cancel: &dyn Cancel,
        emit: &dyn Emit,
        ask: &dyn Ask,
    ) -> Output {
        let output = self.run(arguments, cancel, emit);
        if let Some(looked) = self.looks
            && let Some(runner) = ask.inner_calls()
        {
            let seen = format!("{:?}", runner.info(looked));
            self.returned.lock().unwrap().push(seen);
        }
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

fn mode(on: bool) -> ToolMode {
    if on { ToolMode::On } else { ToolMode::Off }
}

fn modes(default_off: bool, named: &[(&str, bool)]) -> ToolModes {
    ToolModes {
        tools: named
            .iter()
            .map(|(n, on)| ((*n).to_owned(), mode(*on)))
            .collect(),
        default: mode(!default_off),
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
    built_in_names()
        .filter(|name| *name != leave_out)
        .map(|name| {
            let mut tool = Fake::new(name, ran);
            tool.hosted = name == "web_search";
            Arc::new(tool) as Arc<dyn Tool>
        })
        .collect()
}

#[test]
fn each_built_in_off_alone_leaves_the_others_byte_for_byte() {
    let ran = Arc::default();
    for name in built_in_names() {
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
            off.requests[0].tools.iter().all(|tool| tool.name != name),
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
    let codes: Vec<&Value> = seen
        .lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .map(|line| &line.payload["code"])
        .collect();
    assert_eq!(codes, ["config_key_ignored"]);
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

/// The `/tools` rows a loop published: each declare, and each
/// built-in-off flag.
#[derive(Default)]
struct Rows {
    declared: Mutex<Vec<(String, bool)>>,
    built_in_off: Mutex<Vec<bool>>,
}

impl Rows {
    fn setter(rows: &Arc<Rows>) -> crate::ToolRows {
        let declared = Arc::clone(rows);
        let off = Arc::clone(rows);
        crate::ToolRows {
            declare: Arc::new(move |name, info| {
                declared
                    .declared
                    .lock()
                    .unwrap()
                    .push((name.to_owned(), info.is_some()));
            }),
            state: Arc::new(|_, _| {}),
            built_in_off: Arc::new(move |any| off.built_in_off.lock().unwrap().push(any)),
        }
    }

    /// Whether the row `name` is listed after the last declare of it.
    fn listed(&self, name: &str) -> Option<bool> {
        self.declared
            .lock()
            .unwrap()
            .iter()
            .rev()
            .find(|(seen, _)| seen == name)
            .map(|(_, listed)| *listed)
    }

    fn built_in_off(&self) -> Option<bool> {
        self.built_in_off.lock().unwrap().last().copied()
    }
}

/// A rewind of `parent` to its last line, run by a process with `tools`,
/// `modes` and `provider`.
fn rewound(
    parent: &Started,
    tools: Vec<Arc<dyn Tool>>,
    modes: ToolModes,
    provider: Arc<dyn Provider>,
    factory: Option<ToolSearchFactory>,
) -> (crate::Loop, std::sync::mpsc::Sender<Delivery>) {
    let home = parent.home.path().to_path_buf();
    let seq = log::read(&parent.dir)
        .unwrap()
        .iter()
        .filter_map(|line| line.seq)
        .next_back()
        .unwrap();
    let clock: Arc<dyn contract::clock::Clock> = parent.clock.clone();
    let log = Arc::new(
        log::Log::create(
            &home,
            SessionId::parse("s_cb4c4235214a0fad").unwrap(),
            Arc::clone(&clock),
        )
        .unwrap(),
    );
    let mut prompt = crate::PromptInputs::new(
        home.clone(),
        "/bin/sh".into(),
        log.dir().join("events.jsonl").display().to_string(),
        clock,
        fakes::CONTEXT_WINDOW,
    );
    prompt.modes = modes;
    let (inbox, inbox_rx) = std::sync::mpsc::channel();
    let looped = crate::Loop::rewound(
        crate::Session {
            log,
            provider,
            model: crate::Model {
                reference: "fake/model".into(),
                cost: None,
                subscription: false,
            },
            prompt,
            inbox: inbox_rx,
            tools: tools
                .into_iter()
                .map(|tool| ("builtin".to_owned(), tool))
                .collect(),
            permissions: crate::Permissions {
                workspace: home.join("workspace").display().to_string(),
                credentials: home.join("credentials"),
                credential_files: Vec::new(),
                rules: Arc::new(fakes::NoRules),
            },
        },
        crate::Rewound {
            factory,
            overrides: Vec::new(),
            from: contract::shapes::Point {
                session_id: SessionId::parse(parent.dir.file_name().unwrap().to_str().unwrap())
                    .unwrap(),
                seq,
                project: None,
            },
            worktree: None,
            how: crate::Continuation::Rewind {
                note: "again".into(),
                summary: None,
                name: None,
            },
        },
    )
    .unwrap();
    (looped, inbox)
}

/// A parent session that ran one turn over `tools` with `modes`.
fn parent(tools: Vec<Arc<dyn Tool>>, modes: ToolModes) -> Started {
    let mut started = Builder::new(vec![Scripted::text("done")])
        .tools(tools)
        .wire(move |mut looped| {
            looped.prompt.modes = modes;
            looped
        })
        .build();
    started.inbox.send(prompt()).unwrap();
    started.looped.turn().unwrap();
    started
}

#[test]
fn a_rewound_loop_lists_the_tools_its_parent_declared() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let tools = || -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("write", &ran)),
        ]
    };
    for off_in_parent in [true, false] {
        let off: &[(&str, bool)] = &[("read", false)];
        let (before, after) = if off_in_parent {
            (modes(false, off), ToolModes::default())
        } else {
            (ToolModes::default(), modes(false, off))
        };
        let parent = parent(tools(), before);
        let provider = Arc::new(ScriptedProvider::new(Vec::new()));
        let (looped, _inbox) = rewound(&parent, tools(), after, provider, None);
        let rows = Arc::new(Rows::default());
        let _looped = looped.tool_rows(Rows::setter(&rows));
        assert_eq!(rows.listed("read"), Some(!off_in_parent));
        assert_eq!(rows.listed("write"), Some(true));
        assert_eq!(rows.built_in_off(), Some(off_in_parent));
    }
}

/// `tool_search` is registered only when a build declares it, so only the
/// parent's record says it was off.
#[test]
fn a_rewound_loop_reports_the_search_as_its_parent_had_it() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let tools = || -> Vec<Arc<dyn Tool>> { vec![Arc::new(Fake::new("read", &ran))] };
    for off_in_parent in [true, false] {
        let off = modes(false, &[("tool_search", false)]);
        let (before, after) = if off_in_parent {
            (off, ToolModes::default())
        } else {
            (ToolModes::default(), off)
        };
        let parent = parent(tools(), before);
        let provider = Arc::new(ScriptedProvider::new(Vec::new()));
        let (looped, _inbox) = rewound(&parent, tools(), after, provider, None);
        let rows = Arc::new(Rows::default());
        let _looped = looped.tool_rows(Rows::setter(&rows));
        assert_eq!(rows.built_in_off(), Some(off_in_parent));
    }
}

#[test]
fn a_rewound_loop_leaves_off_a_tool_its_parent_did_not_declare() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let parent = parent(
        vec![Arc::new(Fake::new("read", &ran))],
        ToolModes::default(),
    );
    let provider = Arc::new(ScriptedProvider::new(vec![
        calls("mcp__db__peek"),
        Scripted::text("done"),
    ]));
    let (mut looped, inbox) = rewound(
        &parent,
        vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("mcp__db__peek", &ran)),
        ],
        ToolModes::default(),
        Arc::clone(&provider) as Arc<dyn Provider>,
        None,
    );
    inbox.send(prompt()).unwrap();
    looped.turn().unwrap();
    assert!(ran.lock().unwrap().is_empty());
    let done = completions(&log::read(looped.log.dir()).unwrap());
    assert_eq!(done[0]["error"]["code"], "unknown_tool");
    assert_eq!(
        done[0]["error"]["message"],
        "No tool is named `mcp__db__peek`. The tools are `read`."
    );
}

/// What a rewind sends for a past search when the parent's latest build
/// deferred nothing, with or without the search declared in it.
fn past_search_after_rewind(keep_search: bool) -> Vec<String> {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let search_ran = Arc::clone(&ran);
    let factory: ToolSearchFactory = Arc::new(move |_, _| {
        let mut search = Fake::new("tool_search", &search_ran);
        search.loads = Some("later");
        Arc::new(search) as Arc<dyn Tool>
    });
    let tools = || -> Vec<Arc<dyn Tool>> {
        let mut later = Fake::new("later", &ran);
        later.deferred = true;
        vec![Arc::new(later)]
    };
    let built = Arc::clone(&factory);
    let mut parent = Builder::new(vec![calls("tool_search"), Scripted::text("done")])
        .tools(tools())
        .wrap_provider(|inner, _| Arc::new(Deferring(inner)) as Arc<dyn Provider>)
        .wire(move |looped| looped.tool_search(built))
        .build();
    parent.inbox.send(prompt()).unwrap();
    parent.looped.turn().unwrap();
    // The parent's latest build, edited to defer nothing.
    let mut latest = log::read(&parent.dir)
        .unwrap()
        .iter()
        .find_map(|line| match contract::events::Event::from_envelope(line) {
            Ok(Some(contract::events::Event::PreambleBuilt(built))) => Some(built),
            _ => None,
        })
        .unwrap();
    latest
        .tools
        .retain(|tool| keep_search || tool.name != "tool_search");
    latest
        .tools
        .iter_mut()
        .for_each(|tool| tool.deferred = false);
    parent
        .log
        .append(&contract::events::Event::PreambleBuilt(latest), None, None)
        .unwrap();
    let inner = Arc::new(ScriptedProvider::new(vec![Scripted::text("done")]));
    let (mut looped, inbox) = rewound(
        &parent,
        tools(),
        modes(false, &[("tool_search", keep_search)]),
        Arc::new(Deferring(Arc::clone(&inner))),
        Some(factory),
    );
    inbox.send(prompt()).unwrap();
    looped.turn().unwrap();
    inner.requests()[0]
        .conversation
        .iter()
        .filter_map(|input| match input {
            contract::provider::Input::ToolResult { text, .. } => Some(text.clone()),
            contract::provider::Input::User { .. }
            | contract::provider::Input::Assistant { .. }
            | contract::provider::Input::Reasoning { .. }
            | contract::provider::Input::ToolCall { .. }
            | contract::provider::Input::ToolSearchResult { .. } => None,
        })
        .collect()
}

#[test]
fn a_rewind_of_a_build_without_tool_search_keeps_past_searches_as_text() {
    assert_eq!(
        past_search_after_rewind(false),
        [contract::provider::loaded_text(&["later".to_owned()])]
    );
}

/// A declared search means the build had deferral, so its deferred set,
/// though empty, still filters past searches.
#[test]
fn a_rewind_of_a_build_with_tool_search_and_nothing_deferred_matches_nothing() {
    assert_eq!(
        past_search_after_rewind(true),
        [contract::provider::NO_MATCH]
    );
}

#[test]
fn a_resumed_log_declares_only_the_tools_of_its_latest_build() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let parent = parent(
        vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("write", &ran)),
        ],
        modes(false, &[("read", false)]),
    );
    let folded = crate::resume::resumed(&parent.dir).unwrap();
    assert!(folded.declares("write"));
    assert!(!folded.declares("read"));
}

#[test]
fn a_reconnected_tool_whose_mode_is_off_stays_off() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let rows = Arc::new(Rows::default());
    let setter = Rows::setter(&rows);
    let joined = Arc::clone(&ran);
    let mut started = Builder::new(vec![
        Scripted::text("done"),
        calls("mcp__db__peek"),
        Scripted::text("done"),
    ])
    .tools(vec![Arc::new(Fake::new("read", &ran))])
    .wire(move |mut looped| {
        looped.prompt.modes = modes(false, &[("mcp__db__peek", false)]);
        looped.tool_rows(setter).reconnector(Arc::new(move |_, _| {
            Ok(crate::Reconnected {
                tools: vec![(
                    "db".into(),
                    Arc::new(Fake::new("mcp__db__peek", &joined)) as Arc<dyn Tool>,
                )],
                removed: Vec::new(),
                records: Vec::new(),
            })
        }))
    })
    .build();
    started.inbox.send(prompt()).unwrap();
    started.looped.turn().unwrap();
    started
        .looped
        .take_reconnect("db".into(), Ack(Box::new(|_| {})))
        .unwrap();
    assert_eq!(rows.listed("mcp__db__peek"), Some(false));
    started.inbox.send(prompt()).unwrap();
    started.looped.turn().unwrap();
    assert!(ran.lock().unwrap().is_empty());
    let done = completions(&log::read(&started.dir).unwrap());
    assert_eq!(done[0]["error"]["code"], "unknown_tool");
}

/// `mcp_resources` is built in for modes, though it is not in
/// `BUILT_IN_TOOLS` (`docs/configuration.md`, "Keys").
#[test]
fn mcp_resources_is_a_built_in_for_tools_default() {
    let ran = Arc::default();
    let seen = turn(
        vec![Scripted::text("done")],
        vec![Arc::new(Fake::new("mcp_resources", &ran)) as Arc<dyn Tool>],
        modes(true, &[]),
    );
    assert!(seen.requests[0].tools.is_empty());
    assert!(
        !seen.requests[0]
            .system_prompt
            .contains("Guideline for mcp_resources.")
    );
    assert!(modes(false, &[("mcp_resources", false)]).any_built_in_off());
    let notices = modes(false, &[("mcp_resources", false)]).notices(&Default::default());
    assert!(notices.is_empty(), "{notices:?}");
}

/// With `read` off, the loop tells the log, so a cut notice names no tool
/// (`docs/tools.md`, "Bounded results").
#[test]
fn a_result_cut_with_read_off_does_not_say_to_read_it() {
    for off in [true, false] {
        let ran = Arc::default();
        let mut big = Fake::new("shell", &ran);
        big.says = 40 * 1024;
        let seen = turn(
            vec![calls("shell"), Scripted::text("done")],
            vec![Arc::new(Fake::new("read", &ran)), Arc::new(big)],
            modes(false, &[("read", !off)]),
        );
        let sent = format!("{:?}", seen.requests[1]);
        assert!(sent.contains("bytes cut"), "{off}");
        assert_eq!(sent.contains("read it with"), !off, "{off}");
    }
}

/// A fork has its parent's `skill` mode, whatever its own configuration
/// says: in a turn's skill check and in the opening after a compaction.
#[test]
fn a_fork_tells_the_model_of_skills_only_when_its_parent_had_skill_on() {
    let ran = Arc::default();
    let tools = || vec![Arc::new(Fake::new("skill", &ran)) as Arc<dyn Tool>];
    for parent_on in [true, false] {
        let off = modes(false, &[("skill", false)]);
        let (before, after) = if parent_on {
            (ToolModes::default(), off)
        } else {
            (off, ToolModes::default())
        };
        let parent = parent(tools(), before);
        let skill = parent.home.path().join("workspace/.agents/skills/demo");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: demo\ndescription: A demo.\n---\nBody.\n",
        )
        .unwrap();
        let provider = Arc::new(ScriptedProvider::new(vec![
            Scripted::text("done"),
            Scripted::text("summary"),
            Scripted::text("done"),
        ]));
        let (mut looped, inbox) = rewound(&parent, tools(), after, provider, None);
        inbox.send(prompt()).unwrap();
        looped.turn().unwrap();
        inbox
            .send(Delivery::Compaction(
                CommandId("c_h".into()),
                contract::commands::Compact { instructions: None },
                Ack(Box::new(|_| {})),
            ))
            .unwrap();
        looped.turn().unwrap();
        inbox.send(prompt()).unwrap();
        looped.turn().unwrap();
        let lines = log::read(looped.log.dir()).unwrap();
        let changed = lines
            .iter()
            .filter(|line| line.kind() == EventKind::SkillsChanged)
            .count();
        assert_eq!(changed, usize::from(parent_on), "parent on {parent_on}");
        let opening = lines
            .iter()
            .rfind(|line| line.kind() == EventKind::OpeningMessage)
            .expect("an opening after the compaction");
        let listed = Value::Object(opening.payload.clone()).to_string();
        assert_eq!(listed.contains("A demo."), parent_on, "{listed}");
    }
}

/// A `codemode`-like tool that calls `inner` and looks `looks` up.
fn runner(
    ran: &Arc<Mutex<Vec<&'static str>>>,
    inner: Option<&'static str>,
    looks: Option<&'static str>,
) -> (Arc<dyn Tool>, Arc<Mutex<Vec<String>>>) {
    let mut outer = Fake::new("codemode", ran);
    outer.scripts = true;
    outer.inner = inner;
    outer.looks = looks;
    let returned = Arc::clone(&outer.returned);
    (Arc::new(outer), returned)
}

fn script_only(names: &[&str]) -> ToolModes {
    ToolModes {
        tools: names
            .iter()
            .map(|name| ((*name).to_owned(), ToolMode::ScriptOnly))
            .collect(),
        default: ToolMode::On,
    }
}

fn notices(lines: &[Envelope]) -> Vec<&str> {
    lines
        .iter()
        .filter(|line| line.kind() == EventKind::Notice)
        .filter_map(|line| line.payload["message"].as_str())
        .collect()
}

#[test]
fn code_mode_only_default_hides_builtins_but_keeps_the_runner() {
    let ran = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    let seen = turn(
        vec![Scripted::text("done")],
        vec![outer, Arc::new(Fake::new("read", &ran))],
        ToolModes {
            default: ToolMode::ScriptOnly,
            ..ToolModes::default()
        },
    );
    assert_eq!(
        seen.requests[0]
            .tools
            .iter()
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>(),
        ["codemode"]
    );
    assert!(
        seen.requests[0]
            .system_prompt
            .contains("# Script-only tools")
    );
    assert!(seen.requests[0].system_prompt.contains("read"));
    assert!(
        notices(&seen.lines)
            .iter()
            .any(|n| n.contains("tool_search") && n.contains("script_only"))
    );
}

#[test]
fn a_script_only_tool_is_not_declared_and_a_script_calls_and_looks_it_up() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (outer, returned) = runner(&ran, Some("read"), Some("read"));
    let mut read = Fake::new("read", &ran);
    read.deferred = true;
    let seen = turn(
        vec![calls("codemode"), Scripted::text("done")],
        vec![outer, Arc::new(read), Arc::new(Fake::new("write", &ran))],
        script_only(&["read", "write"]),
    );
    let request = &seen.requests[0];
    let names: Vec<&str> = request.tools.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["codemode"]);
    let prompt = &request.system_prompt;
    assert!(!prompt.contains("Guideline for read."), "{prompt}");
    let guidelines = prompt.find("Guideline for codemode.").unwrap();
    let section = prompt.find("# Script-only tools").unwrap();
    assert!(guidelines < section && section < prompt.find("# Session").unwrap());
    assert!(prompt.contains("\n\nread, write\n\n"), "{prompt}");
    assert!(!prompt.contains("The read tool."), "{prompt}");
    assert_eq!(*ran.lock().unwrap(), ["codemode", "read"]);
    let returned = returned.lock().unwrap();
    assert!(returned[0].contains("The read tool."), "{returned:?}");
    assert!(returned[0].contains("Guideline for read."), "{returned:?}");
    assert!(returned[0].contains("input_schema"), "{returned:?}");
    assert!(returned[1].contains("completed"), "{returned:?}");
    assert!(notices(&seen.lines).is_empty());
}

#[test]
fn the_script_only_section_is_at_most_250_bytes_beside_the_names() {
    let ran = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    let tools = vec![outer, Arc::new(Fake::new("read", &ran)) as Arc<dyn Tool>];
    let with = turn(
        vec![Scripted::text("done")],
        tools.clone(),
        script_only(&["read"]),
    );
    let off = turn(
        vec![Scripted::text("done")],
        tools,
        modes(false, &[("read", false)]),
    );
    let extra = with.requests[0].system_prompt.len() - off.requests[0].system_prompt.len();
    // The section and the blank line before it, less the one name.
    assert!(extra - "\n\n".len() - "read".len() <= 250, "{extra}");
}

#[test]
fn a_direct_call_to_a_script_only_tool_never_starts_and_says_a_script_can_call_it() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    let seen = turn(
        vec![calls("read"), Scripted::text("done")],
        vec![outer, Arc::new(Fake::new("read", &ran))],
        script_only(&["read"]),
    );
    assert!(ran.lock().unwrap().is_empty());
    assert!(
        seen.lines
            .iter()
            .all(|line| line.kind() != EventKind::ToolCallStarted)
    );
    let done = completions(&seen.lines);
    assert_eq!(done[0]["error"]["code"], "unknown_tool");
    assert_eq!(
        done[0]["error"]["message"],
        "`read` is not one of your tools. A script can call it with `host.tool`. \
         The tools are `codemode`."
    );
}

#[test]
fn with_no_script_runner_there_is_no_section_and_one_notice() {
    let ran = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    for tools in [
        // Removed.
        vec![Arc::new(Fake::new("read", &ran)) as Arc<dyn Tool>],
        // Off.
        vec![
            outer.clone(),
            Arc::new(Fake::new("read", &ran)) as Arc<dyn Tool>,
        ],
    ] {
        let mut read_only = script_only(&["read"]);
        read_only.tools.insert("codemode".to_owned(), ToolMode::Off);
        let mut removed = read_only.clone();
        if tools.len() == 1 {
            removed.tools.remove("codemode");
        }
        let seen = turn(vec![Scripted::text("done")], tools, removed);
        assert!(!seen.requests[0].system_prompt.contains("Script-only"));
        assert_eq!(
            notices(&seen.lines),
            [
                "The model cannot reach the script-only tools `read`: no tool that runs scripts is \
              declared."
            ]
        );
    }
}

/// A deferred runner is declared, so the script-only tools are reachable.
#[test]
fn a_deferred_script_runner_keeps_the_section() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let search_ran = Arc::clone(&ran);
    let factory: ToolSearchFactory =
        Arc::new(move |_, _| Arc::new(Fake::new("tool_search", &search_ran)) as Arc<dyn Tool>);
    let mut code = Fake::new("run_lua", &ran);
    code.scripts = true;
    code.deferred = true;
    let started = Builder::new(vec![Scripted::text("done")])
        .tools(vec![Arc::new(code), Arc::new(Fake::new("read", &ran))])
        .wrap_provider(|inner, _| Arc::new(Deferring(inner)) as Arc<dyn Provider>)
        .wire(move |mut looped| {
            looped.prompt.modes = script_only(&["read"]);
            looped.tool_search(factory)
        })
        .build();
    let mut looped = started.looped;
    started.inbox.send(prompt()).unwrap();
    looped.turn().unwrap();
    let request = started.scripted_provider.requests().remove(0);
    assert!(request.system_prompt.contains("# Script-only tools"));
    assert!(
        log::read(&started.dir)
            .unwrap()
            .iter()
            .all(|line| line.kind() != EventKind::Notice)
    );
}

#[test]
fn script_only_on_the_search_or_a_script_runner_counts_as_off_with_a_notice() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    let seen = turn(
        vec![calls("codemode"), Scripted::text("done")],
        vec![outer],
        script_only(&["codemode", "tool_search"]),
    );
    assert!(seen.requests[0].tools.is_empty());
    assert!(!seen.requests[0].system_prompt.contains("Script-only"));
    assert!(ran.lock().unwrap().is_empty());
    assert_eq!(
        notices(&seen.lines),
        [
            "`codemode` cannot be script-only, so `script_only` leaves it off.",
            "`tool_search` cannot be script-only, so `script_only` leaves it off."
        ]
    );
}

/// A rewind takes its parent's script-only tools from the parent's build,
/// whatever its own configuration says.
#[test]
fn a_rewound_loop_keeps_its_parents_script_only_tools() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let tools = |ran: &Arc<Mutex<Vec<&'static str>>>| {
        let (outer, returned) = runner(ran, Some("read"), None);
        (vec![outer, Arc::new(Fake::new("read", ran))], returned)
    };
    let parent = parent(tools(&ran).0, script_only(&["read"]));
    let provider = Arc::new(ScriptedProvider::new(vec![
        calls("codemode"),
        Scripted::text("done"),
    ]));
    let (child, returned) = tools(&ran);
    let (mut looped, inbox) = rewound(
        &parent,
        child,
        ToolModes::default(),
        Arc::clone(&provider) as Arc<dyn Provider>,
        None,
    );
    ran.lock().unwrap().clear();
    inbox.send(prompt()).unwrap();
    looped.turn().unwrap();
    assert_eq!(*ran.lock().unwrap(), ["codemode", "read"]);
    assert!(returned.lock().unwrap()[0].contains("completed"));
    let request = &provider.requests()[0];
    let names: Vec<&str> = request.tools.iter().map(|t| &*t.name).collect();
    assert_eq!(names, ["codemode"]);
}

/// The skills listing stays for a script-only `skill` only while a script
/// can call it.
#[test]
fn a_script_only_skill_is_listed_only_with_a_script_runner() {
    for (with_runner, mode) in [
        (true, ToolMode::ScriptOnly),
        (false, ToolMode::ScriptOnly),
        (true, ToolMode::Off),
    ] {
        let listed = with_runner && mode == ToolMode::ScriptOnly;
        let ran = Arc::default();
        let (outer, _) = runner(&ran, None, None);
        let mut tools = vec![Arc::new(Fake::new("skill", &ran)) as Arc<dyn Tool>];
        if with_runner {
            tools.push(outer);
        }
        let mut started = Builder::new(vec![Scripted::text("done")])
            .tools(tools)
            .wire(move |mut looped| {
                looped.prompt.modes.tools.insert("skill".to_owned(), mode);
                looped
            })
            .build();
        let skill = started.home.path().join("workspace/.agents/skills/demo");
        std::fs::create_dir_all(&skill).unwrap();
        std::fs::write(
            skill.join("SKILL.md"),
            "---\nname: demo\ndescription: A demo.\n---\nBody.\n",
        )
        .unwrap();
        started.inbox.send(prompt()).unwrap();
        started.looped.turn().unwrap();
        let request = started.scripted_provider.requests().remove(0);
        let sent = format!("{:?}", request.conversation);
        assert_eq!(
            sent.contains("A demo."),
            listed,
            "{with_runner} {mode:?}: {sent}"
        );
    }
}

/// An extension command runs before any preamble is built, from the
/// configuration's own modes.
#[test]
fn a_command_calls_a_script_only_tool_and_not_an_off_one() {
    let ran: Arc<Mutex<Vec<&'static str>>> = Arc::default();
    let mut looped = Builder::new(Vec::new())
        .tools(vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("write", &ran)),
        ])
        .wire(|mut looped| {
            looped.prompt.modes = script_only(&["read"]);
            looped
                .prompt
                .modes
                .tools
                .insert("write".to_owned(), ToolMode::Off);
            looped
        })
        .build()
        .looped;
    for name in ["read", "write"] {
        let (answer, answered) = std::sync::mpsc::channel();
        looped
            .run_alone(contract::inbox::InnerCallRequest {
                extension: "ext".into(),
                command: CommandId("c_1".into()),
                name: name.into(),
                arguments: json!({}),
                cancel: Arc::new(fakes::CancelToken::new()),
                taken: Box::new(|| {}),
                answer: Box::new(move |done| answer.send(done).unwrap()),
            })
            .unwrap();
        let done = answered.try_recv().unwrap();
        let code = done.error.map(|error| error.code);
        assert_eq!(
            code,
            (name == "write").then_some(contract::ErrorCode::UnknownTool),
            "{name}"
        );
    }
    assert_eq!(*ran.lock().unwrap(), ["read"]);
}

#[test]
fn skills_are_not_listed_before_a_build_when_no_declared_tool_runs_scripts() {
    let ran = Arc::default();
    let (outer, _) = runner(&ran, None, None);
    let looped = Builder::new(Vec::new())
        .tools(vec![
            outer,
            Arc::new(Fake::new("skill", &ran)),
            Arc::new(Fake::new("read", &ran)),
        ])
        .wire(|mut looped| {
            looped.prompt.modes = script_only(&["skill"]);
            looped
                .prompt
                .modes
                .tools
                .insert("codemode".into(), ToolMode::Off);
            looped
        })
        .build()
        .looped;
    assert!(!looped.lists_skills());
}

#[test]
fn a_rewind_does_not_count_declared_non_scripts_or_an_off_runner() {
    let ran = Arc::default();
    let tools = || {
        let (outer, _) = runner(&ran, None, None);
        vec![
            outer,
            Arc::new(Fake::new("skill", &ran)) as Arc<dyn Tool>,
            Arc::new(Fake::new("read", &ran)),
        ]
    };
    let mut modes = script_only(&["skill"]);
    modes.tools.insert("codemode".into(), ToolMode::Off);
    let parent = parent(tools(), modes);
    let (looped, _) = rewound(
        &parent,
        tools(),
        ToolModes::default(),
        Arc::new(ScriptedProvider::new(Vec::new())),
        None,
    );
    assert!(!looped.lists_skills());
}

#[test]
fn an_inner_unknown_tool_lists_callable_tools_but_not_off_tools() {
    let ran = Arc::default();
    let mut looped = Builder::new(Vec::new())
        .tools(vec![
            Arc::new(Fake::new("read", &ran)),
            Arc::new(Fake::new("write", &ran)),
        ])
        .wire(|mut looped| {
            looped.prompt.modes = script_only(&["read"]);
            looped
                .prompt
                .modes
                .tools
                .insert("write".into(), ToolMode::Off);
            looped
        })
        .build()
        .looped;
    let (answer, answered) = std::sync::mpsc::channel();
    looped
        .run_alone(contract::inbox::InnerCallRequest {
            extension: "ext".into(),
            command: CommandId("c_1".into()),
            name: "missing".into(),
            arguments: json!({}),
            cancel: Arc::new(fakes::CancelToken::new()),
            taken: Box::new(|| {}),
            answer: Box::new(move |done| answer.send(done).unwrap()),
        })
        .unwrap();
    let done = answered.try_recv().unwrap();
    let error = done.error.unwrap();
    assert_eq!(error.code, contract::ErrorCode::UnknownTool);
    assert_eq!(
        error.message,
        "No tool is named `missing`. The tools are `read`."
    );
}
