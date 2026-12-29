//! Tests for `prompt::section` and `prompt::fill`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::path::PathBuf;
use std::sync::Arc;

use super::{PromptInputs, fill, message, oversize, section, system_prompt};

/// Every optional input absent, for system prompt tests: the opening
/// message fields never reach `system_prompt`.
fn empty_inputs() -> PromptInputs {
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    PromptInputs::new(
        PathBuf::from("/test-home"),
        "/bin/sh".into(),
        "/test-home/s_test/events.jsonl".into(),
        clock,
        fakes::CONTEXT_WINDOW,
    )
}

fn full_inputs() -> PromptInputs {
    let mut inputs = empty_inputs();
    inputs.system = Some("Custom system.".into());
    inputs.append = Some("Appendix.".into());
    inputs.addendum = Some("Addendum.".into());
    inputs.extensions = vec![
        ("zeta".into(), "Z text.".into()),
        ("alpha".into(), "A text.".into()),
    ];
    inputs
}

fn installed_inputs() -> PromptInputs {
    let mut inputs = empty_inputs();
    inputs.docs = Some(super::DocsPlace::Installed(PathBuf::from(
        "/home/u/.fiber/docs",
    )));
    inputs
}

fn website_inputs() -> PromptInputs {
    let mut inputs = empty_inputs();
    inputs.docs = Some(super::DocsPlace::Website(
        "https://aakshintala.com/fiber/nightly/",
    ));
    inputs
}

fn tools() -> Vec<(String, Option<String>, bool)> {
    vec![
        ("write".into(), Some("Write guide.".into()), false),
        ("read".into(), Some("Read guide.".into()), false),
    ]
}

#[test]
fn system_prompt_orders_all_five_parts() {
    let prompt = system_prompt(&full_inputs(), "fake/model-1", true, &tools(), &[]);
    let custom = prompt.find("Custom system.").unwrap();
    let tools_at = prompt.find("# Tools").unwrap();
    let session = prompt.find("# Session").unwrap();
    let alpha = prompt.find("alpha").unwrap();
    let appendix = prompt.find("Appendix.").unwrap();
    assert!(custom < tools_at && tools_at < session && session < alpha && alpha < appendix);
    assert!(prompt.contains("Nobody is present"));
    assert!(prompt.contains("Addendum."));
    // Tools and extensions in name order regardless of input order.
    assert!(prompt.find("### read").unwrap() < prompt.find("### write").unwrap());
    assert!(alpha < prompt.find("zeta").unwrap());
}

#[test]
fn system_md_replaces_fibers_text_and_keeps_the_rest() {
    let prompt = system_prompt(&full_inputs(), "m", false, &[], &[]);
    assert!(prompt.contains("Custom system."));
    assert!(!prompt.contains("operating inside Fiber"));
    assert!(prompt.contains("# Session"));
}

#[test]
fn default_inputs_use_fibers_text() {
    let prompt = system_prompt(&empty_inputs(), "m", false, &[], &[]);
    assert!(prompt.contains("operating inside Fiber"));
}

#[test]
fn deferred_tools_leave_their_guidelines_out() {
    let tools = vec![
        ("read".into(), Some("Read guide.".into()), true),
        ("write".into(), Some("Write guide.".into()), false),
    ];
    let prompt = system_prompt(&empty_inputs(), "m", false, &tools, &[]);
    assert!(!prompt.contains("Read guide."));
    assert!(prompt.contains("Write guide."));
}

#[test]
fn unattended_line_only_when_unattended() {
    let plain = system_prompt(&empty_inputs(), "m", false, &[], &[]);
    assert!(!plain.contains("Nobody is present"));
    assert!(!plain.contains("`ask_user`"));
    let away = system_prompt(&empty_inputs(), "m", true, &[], &[]);
    assert!(away.contains("Nobody is present"));
    assert!(away.contains("Ask with `ask_user` only when you cannot go on"));
}

#[test]
fn empty_parts_leave_no_blank_line() {
    let prompt = system_prompt(&empty_inputs(), "m", false, &[], &[]);
    assert!(!prompt.contains("\n\n\n"));
    assert!(!prompt.contains("# Tools"));
    assert!(!prompt.contains("Appendix"));
    // Whitespace-only files count as absent.
    let mut inputs = empty_inputs();
    inputs.system = Some("   \n".into());
    inputs.append = Some("\n".into());
    inputs.addendum = Some("  ".into());
    inputs.extensions = vec![("e".into(), "  ".into())];
    let prompt = system_prompt(&inputs, "m", false, &[], &[]);
    assert!(prompt.contains("operating inside Fiber"));
    assert!(!prompt.contains("# Tools"));
}

#[test]
fn installed_docs_line_follows_the_model_line() {
    let prompt = system_prompt(&installed_inputs(), "m", false, &[], &[]);
    let at = prompt.find("# Session").unwrap();
    assert_eq!(
        &prompt[at..],
        "# Session\n\nYou are running as m.\n\nFiber's own documentation is in /home/u/.fiber/docs: `user/` for using Fiber, and the rest for how Fiber works, including the extension API. Read it with your file tools when a question is about Fiber itself."
    );
}

#[test]
fn website_docs_line_names_the_url() {
    let prompt = system_prompt(&website_inputs(), "m", false, &[], &[]);
    let at = prompt.find("# Session").unwrap();
    assert_eq!(
        &prompt[at..],
        "# Session\n\nYou are running as m.\n\nFiber's own documentation is at https://aakshintala.com/fiber/nightly/: `user/` for using Fiber, and the rest for how Fiber works, including the extension API. Read it there when a question is about Fiber itself."
    );
}

#[test]
fn docs_line_precedes_the_unattended_line() {
    let prompt = system_prompt(&installed_inputs(), "m", true, &[], &[]);
    let docs_at = prompt.find("Fiber's own documentation").unwrap();
    let away_at = prompt.find("Nobody is present").unwrap();
    let session_at = prompt.find("# Session").unwrap();
    assert!(session_at < docs_at && docs_at < away_at);
}

#[test]
fn no_docs_place_keeps_todays_bytes() {
    let prompt = system_prompt(&empty_inputs(), "m", false, &[], &[]);
    assert!(!prompt.contains("Fiber's own documentation"));
    let at = prompt.find("# Session").unwrap();
    assert_eq!(&prompt[at..], "# Session\n\nYou are running as m.");
}

#[test]
fn same_docs_inputs_give_equal_strings_twice() {
    assert_eq!(
        system_prompt(&installed_inputs(), "m", true, &tools(), &[]),
        system_prompt(&installed_inputs(), "m", true, &tools(), &[])
    );
    assert_eq!(
        system_prompt(&website_inputs(), "m", true, &tools(), &[]),
        system_prompt(&website_inputs(), "m", true, &tools(), &[])
    );
}

#[test]
fn same_inputs_give_equal_strings_twice() {
    let inputs = full_inputs();
    let tools = tools();
    assert_eq!(
        system_prompt(&inputs, "m", true, &tools, &[]),
        system_prompt(&inputs, "m", true, &tools, &[])
    );
}

fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 14_695_981_039_346_656_037;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(1_099_511_628_211);
    }
    hash
}

fn pinned(bytes: &[u8], len: usize, hash: u64) {
    assert_eq!(
        bytes.len(),
        len,
        "length changed: edit is a reviewed change"
    );
    assert_eq!(
        fnv1a(bytes),
        hash,
        "bytes changed: edit is a reviewed change"
    );
}

#[test]
fn system_md_bytes_are_pinned() {
    pinned(
        include_bytes!("../prompt/system.md"),
        1580,
        0x9ca094c1a02a1054,
    );
}

#[test]
fn opening_md_bytes_are_pinned() {
    pinned(
        include_bytes!("../prompt/opening.md"),
        424,
        0xf50a9f974a4b1e60,
    );
}

#[test]
fn messages_md_bytes_are_pinned() {
    pinned(
        include_bytes!("../prompt/messages.md"),
        7733,
        0xbe44cd02f0b1a9f8,
    );
}

#[test]
fn reviewer_md_bytes_are_pinned() {
    pinned(
        include_bytes!("../prompt/reviewer.md"),
        17_959,
        0xf6016f6385bdbd55,
    );
}

#[test]
fn the_reviewer_second_pass_asks_for_the_verdict_tool_and_keeps_the_prose_form() {
    let second = crate::reviewer::sections().second;
    assert!(second.contains(
        "Give your verdict by calling the `verdict` tool. Fill in `reason` first, in one sentence, then `verdict`, which is `allow` or `block`. A `block` needs a reason."
    ));
    assert!(second.contains(
        "When no `verdict` tool is offered, state your reason first, in one sentence, then put the standalone verdict word `allow` or `block` on the last non-empty line."
    ));
    // Stage one stays one word: neither of its sections names the tool.
    let sections = crate::reviewer::sections();
    assert!(!sections.first.contains("`verdict` tool"));
    assert!(!sections.shared.contains("`verdict` tool"));
}

#[test]
fn messages_md_holds_every_section_the_doc_names() {
    for name in [
        "tools",
        "tool",
        "session",
        "docs",
        "docs-website",
        "unattended",
        "instruction-file",
        "no-instruction-files",
        "subdirectory-file",
        "subdirectory-stub",
        "created-file",
        "created-section-file",
        "replaced-file",
        "diff-file",
        "deleted-file",
        "date",
        "extension",
        "nudge",
        "compaction-note",
        "compaction-focus",
        "compaction-jobs",
        "compaction-earlier",
        "compaction-new",
        "compaction-skill",
        "job-line",
        "job-line-suppressed",
        "session-message",
        "session-message-unnamed",
        "delegate-finished",
        "delegate-finished-empty",
        "delegate-questions",
        "fork-task",
        "extension-section",
        "extension-file",
        "budget-line",
        "rewind-note",
        "rewind-summary",
        "rewind-summary-point",
        "rewind-written",
        "rewind-ran",
        "rewind-unchanged",
        "rewind-jobs",
        "skill-added",
        "skill-removed",
        "quota-notice",
        "quota-notice-reset",
        "search-cancelled",
    ] {
        assert!(
            !message(name).is_empty(),
            "messages.md has no ## {name} section"
        );
    }
}

#[test]
fn an_unknown_message_is_empty() {
    assert_eq!(message("no-such-section"), "");
}

#[test]
fn a_cancelled_search_reads_its_result_line() {
    assert_eq!(
        message("search-cancelled"),
        "The search was cancelled; no tool was loaded."
    );
}

#[test]
fn oversize_passes_exactly_ten_percent_and_marks_a_byte_more() {
    assert_eq!(oversize(400, 1000, vec![("a", 300), ("b", 200)]), None);
    assert_eq!(
        oversize(401, 1000, vec![("a", 300), ("b", 200)]),
        Some("a (300 bytes), b (200 bytes)".into())
    );
}

#[test]
fn oversize_marks_a_total_too_big_to_multiply() {
    assert_eq!(
        oversize(u128::MAX, 1, Vec::<(&str, u128)>::new()),
        Some(String::new())
    );
}

#[test]
fn fill_replaces_known_and_leaves_unknown_alone() {
    assert_eq!(
        fill("hello {name}, {x}!", &[("name", "world")]),
        "hello world, {x}!"
    );
}

#[test]
fn fill_does_not_rescan_inserted_text() {
    assert_eq!(
        fill("at {path}", &[("path", "/tmp/{date}"), ("date", "today")]),
        "at /tmp/{date}"
    );
}

#[test]
fn fill_names_may_hold_dashes_underscores_slashes_and_digits() {
    assert_eq!(fill("{a-b}", &[("a-b", "X")]), "X");
    assert_eq!(fill("{a_b}", &[("a_b", "X")]), "X");
    assert_eq!(fill("{a/b}", &[("a/b", "X")]), "X");
    assert_eq!(fill("{a1}", &[("a1", "X")]), "X");
    assert_eq!(fill("{a-b_c/d1}", &[("a-b_c/d1", "X")]), "X");
}

#[test]
fn fill_leaves_unclosed_and_empty_braces_alone() {
    assert_eq!(fill("a {oops", &[]), "a {oops");
    assert_eq!(fill("a {", &[]), "a {");
    assert_eq!(fill("a {}", &[]), "a {}");
    assert_eq!(fill("{} {name}", &[("name", "X")]), "{} X");
}

#[test]
fn fill_leaves_a_brace_inside_a_name_alone() {
    assert_eq!(fill("{a{b}", &[]), "{a{b}");
    assert_eq!(fill("{a{b}", &[("b", "B")]), "{aB");
}

#[test]
fn fill_keeps_multibyte_text_around_placeholders() {
    assert_eq!(
        fill("héllo {name} wörld ", &[("name", "X")]),
        "héllo X wörld "
    );
    assert_eq!(fill("日{name}本", &[("name", "X")]), "日X本");
}

#[test]
fn fill_value_holding_placeholders_is_not_rescanned() {
    assert_eq!(
        fill("{a} {date}", &[("a", "{date}"), ("date", "today")]),
        "{date} today"
    );
}

#[test]
fn section_strips_blank_lines_at_its_ends() {
    let md = "## a\n\nbody\n\n\n## b\nother\n";
    assert_eq!(section(md, "a"), "## a\n\nbody");
    assert_eq!(section(md, "b"), "## b\nother");
}

#[test]
fn missing_section_is_empty() {
    assert_eq!(section("## a\nbody\n", "b"), "");
}

fn sent(name: &str, by: &str, deferred: bool, pad: usize) -> contract::events::SentTool {
    let mut definition = serde_json::Map::new();
    definition.insert("pad".into(), "x".repeat(pad).into());
    contract::events::SentTool {
        name: name.into(),
        registered_by: by.into(),
        deferred,
        definition,
    }
}

fn built(window: u64, tools: Vec<contract::events::SentTool>) -> contract::events::PreambleBuilt {
    contract::events::PreambleBuilt {
        built_in_off: false,
        script_only: Vec::new(),
        reason: contract::events::PreambleReason::Start,
        model: "m".into(),
        context_window: window,
        trigger_at: None,
        budget: None,
        thinking: None,
        tool_choice: "auto".into(),
        cache_lifetime: contract::events::CacheLifetime::OneHour,
        credential: None,
        system_prompt: String::new(),
        tools,
        replaced: Vec::new(),
    }
}

#[test]
fn definitions_notice_names_the_largest_source_and_the_disabling_configuration() {
    // Each definition is its pad plus 10 bytes of JSON: {"pad":"..."}.
    // `docs/tools.md`, "Size warning", promises only the largest sources
    // and the disabling configuration: no count, no order.
    let tools = vec![
        sent("a", "small", false, 10),
        sent("b", "big", false, 300),
        sent("c", "mid", false, 100),
        sent("d", "smaller", false, 20),
    ];
    let notice = super::definitions_notice(&built(100, tools), true, true).unwrap();
    let text = notice.message;
    assert!(text.contains("big (310 bytes)"), "{text}");
    assert!(text.contains("tools.disabled"), "{text}");
}

#[test]
fn definitions_notice_ignores_deferred_tools() {
    let deferred = vec![sent("a", "mcp__s", true, 10_000)];
    assert!(super::definitions_notice(&built(100, deferred), false, true).is_none());
}

#[test]
fn definitions_notice_says_deferral_is_off_only_when_not_deferring() {
    // One definition of 310 serialized bytes (`{"pad":"..."}` with a
    // 300-byte pad): 77 tokens, over 10% of a 100-token window.
    let event = built(100, vec![sent("a", "big", false, 300)]);
    let on = "Tool definitions declared in full are about 77 tokens, over 10% of the 100-token context window. Largest: big (310 bytes). Leave tools out with `tools.disabled` in an MCP server's or extension's configuration, or defer one with `tools.\"<name>\".deferred`.";
    let message = |supported, search_on| {
        super::definitions_notice(&event, supported, search_on)
            .unwrap()
            .message
    };
    assert_eq!(message(true, true), on);
    assert_eq!(
        message(false, true),
        format!("{on} Deferral is off for this model, so every tool is declared in full.")
    );
    let no_advice = "Tool definitions declared in full are about 77 tokens, over 10% of the 100-token context window. Largest: big (310 bytes). Leave tools out with `tools.disabled` in an MCP server's or extension's configuration.";
    assert_eq!(
        message(true, false),
        format!(
            "{no_advice} Deferral is off because `tool_search` is off, so every tool is declared in full."
        )
    );
    assert_eq!(
        message(false, false),
        format!("{no_advice} Deferral is off for this model, so every tool is declared in full.")
    );
}

/// A test tool with a fixed definition and guidelines, for build tests.
struct BuildTool {
    definition: contract::provider::ToolDefinition,
    guidelines: Option<String>,
}

impl contract::tool::Tool for BuildTool {
    fn definition(&self) -> contract::provider::ToolDefinition {
        self.definition.clone()
    }

    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        Ok(contract::tool::Effects {
            deny_paths: Vec::new(),
            declared: contract::shapes::DeclaredEffects {
                effects: vec![contract::shapes::Effect::Reads],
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

    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        contract::tool::Output::default()
    }

    fn guidelines(&self) -> Option<String> {
        self.guidelines.clone()
    }
}

fn tool_definition(name: &str, deferred: bool) -> contract::provider::ToolDefinition {
    contract::provider::ToolDefinition {
        name: name.into(),
        description: format!("The test tool {name}."),
        input_schema: serde_json::json!({
            "type": "object",
            "properties": {"city": {"type": "string"}},
            "required": ["city"],
            "additionalProperties": false
        }),
        deferred,
        hosted: None,
    }
}

fn registered(
    name: &str,
    by: &str,
    deferred: bool,
    guidelines: Option<&str>,
) -> (
    String,
    std::sync::Arc<dyn contract::tool::Tool>,
    contract::provider::ToolDefinition,
) {
    let tool = std::sync::Arc::new(BuildTool {
        definition: tool_definition(name, deferred),
        guidelines: guidelines.map(str::to_owned),
    });
    (by.into(), tool, tool_definition(name, deferred))
}

fn registered_hosted(
    name: &str,
    by: &str,
    deferred: bool,
    guidelines: Option<&str>,
) -> (
    String,
    std::sync::Arc<dyn contract::tool::Tool>,
    contract::provider::ToolDefinition,
) {
    let mut definition = tool_definition(name, deferred);
    definition.hosted = Some("web_search_20250305".to_owned());
    let tool = std::sync::Arc::new(BuildTool {
        definition: definition.clone(),
        guidelines: guidelines.map(str::to_owned),
    });
    (by.into(), tool, definition)
}

/// A provider answering `defers`, never called by `build`.
struct DefersProvider {
    defers: bool,
}

struct NoCall;

impl contract::provider::ModelCall for NoCall {
    fn run(
        &self,
        _: &mut dyn FnMut(contract::provider::Delta),
    ) -> Result<contract::provider::Reply, contract::provider::CallError> {
        Err(contract::provider::CallError::Cancelled {
            usage: Box::new(contract::provider::CallUsage::unnamed(
                contract::provider::InputSize {
                    bytes: 0,
                    media: false,
                },
            )),
        })
    }

    fn cancel(&self) {}
}

impl contract::provider::Provider for DefersProvider {
    fn call(&self, _: &contract::provider::ModelRequest) -> Box<dyn contract::provider::ModelCall> {
        Box::new(NoCall)
    }

    fn wire_tools(
        &self,
        tools: &[contract::provider::ToolDefinition],
    ) -> Vec<serde_json::Map<String, serde_json::Value>> {
        fakes::wire_tools(tools)
    }

    fn defers(&self) -> bool {
        self.defers
    }
}

/// A factory building the search tool `tool_search`, recording its inputs.
#[allow(
    clippy::type_complexity,
    reason = "the test observes the factory's catalogue and sources"
)]
fn search_factory(
    seen: &std::sync::Arc<
        std::sync::Mutex<Vec<(Vec<contract::provider::ToolDefinition>, Vec<String>)>>,
    >,
) -> crate::ToolSearchFactory {
    let seen = std::sync::Arc::clone(seen);
    std::sync::Arc::new(
        move |catalogue: &[contract::provider::ToolDefinition], sources: &[String]| {
            seen.lock()
                .unwrap()
                .push((catalogue.to_vec(), sources.to_vec()));
            std::sync::Arc::new(BuildTool {
                definition: contract::provider::ToolDefinition {
                    name: "tool_search".into(),
                    description: "Finds deferred tools.".into(),
                    input_schema: serde_json::json!({
                        "type": "object",
                        "properties": {
                            "query": {"type": "string", "minLength": 1},
                            "limit": {"type": "integer", "minimum": 1, "default": 8}
                        },
                        "required": ["query"],
                        "additionalProperties": false
                    }),
                    deferred: false,
                    hosted: None,
                },
                guidelines: Some("Search guide.".into()),
            }) as std::sync::Arc<dyn contract::tool::Tool>
        },
    )
}

fn build_inputs() -> PromptInputs {
    empty_inputs()
}

#[allow(
    clippy::too_many_arguments,
    clippy::type_complexity,
    reason = "test helper wires one build; the tuple is the build's"
)]
fn run_build(
    inputs: &PromptInputs,
    tools: &std::collections::BTreeMap<
        String,
        (
            String,
            std::sync::Arc<dyn contract::tool::Tool>,
            contract::provider::ToolDefinition,
        ),
    >,
    defers: bool,
    factory: Option<&crate::ToolSearchFactory>,
    replaced: Vec<contract::events::ToolReplaced>,
) -> (
    String,
    Vec<contract::provider::ToolDefinition>,
    contract::events::PreambleBuilt,
    Option<(
        std::sync::Arc<dyn contract::tool::Tool>,
        contract::provider::ToolDefinition,
    )>,
) {
    super::build(
        inputs,
        "m",
        false,
        tools,
        &DefersProvider { defers },
        contract::events::PreambleReason::Start,
        replaced,
        None,
        factory,
    )
}

fn tools_map(
    entries: Vec<(
        String,
        std::sync::Arc<dyn contract::tool::Tool>,
        contract::provider::ToolDefinition,
    )>,
) -> std::collections::BTreeMap<
    String,
    (
        String,
        std::sync::Arc<dyn contract::tool::Tool>,
        contract::provider::ToolDefinition,
    ),
> {
    entries
        .into_iter()
        .map(|(by, tool, definition)| (definition.name.clone(), (by, tool, definition)))
        .collect()
}

fn sent_deferred(event: &contract::events::PreambleBuilt, name: &str) -> bool {
    event
        .tools
        .iter()
        .find(|tool| tool.name == name)
        .unwrap()
        .deferred
}

fn sent_names(event: &contract::events::PreambleBuilt) -> Vec<String> {
    event.tools.iter().map(|tool| tool.name.clone()).collect()
}

#[test]
fn build_with_factory_defers_a_deferred_tool_and_adds_the_search() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![
        registered("alpha", "fx", true, Some("Alpha guide.")),
        registered("beta", "builtin", false, Some("Beta guide.")),
    ]);
    let (system, definitions, event, built) =
        run_build(&build_inputs(), &tools, true, Some(&factory), Vec::new());
    assert!(sent_deferred(&event, "alpha"));
    assert!(!sent_deferred(&event, "beta"));
    let (tool, definition) = built.expect("a search is due");
    assert_eq!(definition.name, "tool_search");
    assert!(!definition.deferred);
    assert_eq!(tool.definition().name, "tool_search");
    assert_eq!(sent_names(&event), ["alpha", "beta", "tool_search"]);
    let search = event
        .tools
        .iter()
        .find(|tool| tool.name == "tool_search")
        .unwrap();
    assert!(!search.deferred);
    assert_eq!(search.registered_by, "builtin");
    assert!(
        definitions
            .iter()
            .any(|definition| definition.name == "tool_search")
    );
    assert!(!system.contains("Alpha guide."));
    assert!(system.contains("Beta guide."));
    assert!(system.contains("Search guide."));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0]
            .0
            .iter()
            .map(|definition| definition.name.clone())
            .collect::<Vec<_>>(),
        ["alpha"]
    );
    assert_eq!(seen[0].1, ["fx"]);
}

#[test]
fn build_merges_the_search_ahead_of_later_registered_names() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![
        registered("alpha", "fx", true, Some("Alpha guide.")),
        registered("zebra", "fy", false, Some("Zebra guide.")),
    ]);
    let (_, definitions, event, built) =
        run_build(&build_inputs(), &tools, true, Some(&factory), Vec::new());
    built.expect("a search is due");
    assert_eq!(sent_names(&event), ["alpha", "tool_search", "zebra"]);
    assert_eq!(
        definitions
            .iter()
            .map(|definition| definition.name.clone())
            .collect::<Vec<_>>(),
        ["alpha", "tool_search", "zebra"]
    );
}

#[test]
fn build_without_a_factory_defers_nothing() {
    let tools = tools_map(vec![registered("alpha", "fx", true, Some("Alpha guide."))]);
    let (system, definitions, event, built) =
        run_build(&build_inputs(), &tools, true, None, Vec::new());
    assert!(built.is_none());
    assert!(!sent_deferred(&event, "alpha"));
    assert!(!sent_names(&event).contains(&"tool_search".to_owned()));
    assert!(
        !definitions
            .iter()
            .any(|definition| definition.name == "tool_search")
    );
    assert!(system.contains("Alpha guide."));
}

#[test]
fn build_on_a_model_without_deferral_defers_nothing() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![registered("alpha", "fx", true, Some("Alpha guide."))]);
    let (system, definitions, event, built) =
        run_build(&build_inputs(), &tools, false, Some(&factory), Vec::new());
    assert!(built.is_none());
    assert!(!sent_deferred(&event, "alpha"));
    assert!(!sent_names(&event).contains(&"tool_search".to_owned()));
    assert!(
        !definitions
            .iter()
            .any(|definition| definition.name == "tool_search")
    );
    assert!(system.contains("Alpha guide."));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn build_with_no_deferred_tool_builds_no_search() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![registered("beta", "builtin", false, None)]);
    let (_, _, event, built) = run_build(&build_inputs(), &tools, true, Some(&factory), Vec::new());
    assert!(built.is_none());
    assert!(!sent_names(&event).contains(&"tool_search".to_owned()));
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn build_per_tool_key_overrides_the_definition() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("x".to_owned(), false), ("y".to_owned(), true)]
            .into_iter()
            .collect(),
        full_servers: std::collections::BTreeSet::new(),
    };
    let tools = tools_map(vec![
        registered("x", "fx", true, None),
        registered("y", "ex", false, None),
    ]);
    let (_, _, event, built) = run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(!sent_deferred(&event, "x"));
    assert!(sent_deferred(&event, "y"));
    assert!(built.is_some());
}

#[test]
fn build_full_servers_declare_their_tools_in_full() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: std::collections::BTreeMap::new(),
        full_servers: ["fx".to_owned()].into_iter().collect(),
    };
    let tools = tools_map(vec![
        registered("fx_echo", "fx", true, None),
        registered("mcp_resources", "builtin", true, None),
    ]);
    let (_, _, event, built) = run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(!sent_deferred(&event, "fx_echo"));
    assert!(sent_deferred(&event, "mcp_resources"));
    assert!(built.is_some());
}

#[test]
fn build_per_tool_key_wins_over_full_servers() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("fx_tool".to_owned(), true)].into_iter().collect(),
        full_servers: ["fx".to_owned()].into_iter().collect(),
    };
    let tools = tools_map(vec![registered("fx_tool", "fx", true, None)]);
    let (_, _, event, _) = run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(sent_deferred(&event, "fx_tool"));
}

#[test]
fn build_leaves_a_configured_search_name_in_full() {
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("tool_search".to_owned(), true)].into_iter().collect(),
        full_servers: std::collections::BTreeSet::new(),
    };
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![
        registered("tool_search", "ex", false, Some("Ext search guide.")),
        registered("alpha", "fx", true, None),
    ]);
    let (system, _, event, built) = run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(built.is_none(), "the factory tool is not registered");
    assert!(!sent_deferred(&event, "tool_search"));
    assert!(system.contains("Ext search guide."));
    assert_eq!(
        event.replaced,
        vec![contract::events::ToolReplaced {
            name: "tool_search".into(),
            from: "builtin".into(),
            to: "ex".into(),
        }]
    );
}

#[test]
fn build_without_a_factory_records_no_search_replacement() {
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("tool_search".to_owned(), true)].into_iter().collect(),
        full_servers: std::collections::BTreeSet::new(),
    };
    let tools = tools_map(vec![
        registered("tool_search", "ex", false, None),
        registered("alpha", "fx", true, None),
    ]);
    let (_, _, event, built) = run_build(&inputs, &tools, true, None, Vec::new());
    assert!(built.is_none());
    assert!(event.replaced.is_empty());
}

#[test]
fn build_sources_are_sorted_unique_and_leave_builtin_out() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![
        registered("a1", "zeta", true, None),
        registered("a2", "alpha", true, None),
        registered("a3", "alpha", true, None),
        registered("b", "builtin", true, None),
    ]);
    let (_, _, event, built) = run_build(&build_inputs(), &tools, true, Some(&factory), Vec::new());
    assert!(built.is_some());
    assert!(sent_deferred(&event, "b"), "a builtin tool still defers");
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].1, ["alpha", "zeta"]);
}

/// A returned definition's own deferral flag, by name.
fn returned_deferred(definitions: &[contract::provider::ToolDefinition], name: &str) -> bool {
    definitions
        .iter()
        .find(|definition| definition.name == name)
        .unwrap()
        .deferred
}

/// A key turning a tool off, a server declared in full, and a key
/// winning over both reach the definitions the request sends, matching
/// what `preamble_built` records.
#[test]
fn build_writes_the_effective_flag_into_the_returned_definitions() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("x".to_owned(), false), ("wins".to_owned(), true)]
            .into_iter()
            .collect(),
        full_servers: ["fx".to_owned()].into_iter().collect(),
    };
    let tools = tools_map(vec![
        registered("x", "fx", true, None),
        registered("fx_echo", "fx", true, None),
        registered("wins", "fx", false, None),
        registered("plain", "other", true, None),
    ]);
    let (_, definitions, event, _) = run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(!returned_deferred(&definitions, "x"));
    assert!(!sent_deferred(&event, "x"));
    assert!(!returned_deferred(&definitions, "fx_echo"));
    assert!(!sent_deferred(&event, "fx_echo"));
    assert!(returned_deferred(&definitions, "wins"));
    assert!(sent_deferred(&event, "wins"));
    assert!(returned_deferred(&definitions, "plain"));
    assert!(sent_deferred(&event, "plain"));
}

/// Without deferral, or without a factory, every returned definition is
/// in full whatever its own flag says.
#[test]
fn build_returns_every_definition_in_full_without_deferral_or_factory() {
    let tools = tools_map(vec![registered("x", "fx", true, None)]);
    let (_, definitions, event, built) = run_build(&build_inputs(), &tools, true, None, Vec::new());
    assert!(built.is_none());
    assert!(!returned_deferred(&definitions, "x"));
    assert!(!sent_deferred(&event, "x"));
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let (_, definitions, event, built) =
        run_build(&build_inputs(), &tools, false, Some(&factory), Vec::new());
    assert!(built.is_none());
    assert!(!returned_deferred(&definitions, "x"));
    assert!(!sent_deferred(&event, "x"));
    assert!(seen.lock().unwrap().is_empty());
}

/// A key naming no registered tool changes nothing: no error, the same
/// build as with no key.
#[test]
fn build_ignores_a_key_naming_no_registered_tool() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("ghost".to_owned(), false)].into_iter().collect(),
        full_servers: std::collections::BTreeSet::new(),
    };
    let tools = tools_map(vec![registered("x", "fx", true, None)]);
    let (_, definitions, event, built) =
        run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(returned_deferred(&definitions, "x"));
    assert!(sent_deferred(&event, "x"));
    assert!(built.is_some());
}

/// A hosted tool is never effectively deferred, with or without a key:
/// in full, out of the catalogue, and no search when it is the only
/// deferred candidate.
#[test]
fn build_never_defers_a_hosted_tool() {
    for key in [false, true] {
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let factory = search_factory(&seen);
        let mut inputs = build_inputs();
        if key {
            inputs.deferrals = crate::prompt::Deferrals {
                tools: [("web_search".to_owned(), true)].into_iter().collect(),
                full_servers: std::collections::BTreeSet::new(),
            };
        }
        let tools = tools_map(vec![registered_hosted("web_search", "builtin", true, None)]);
        let (_, definitions, event, built) =
            run_build(&inputs, &tools, true, Some(&factory), Vec::new());
        assert!(!returned_deferred(&definitions, "web_search"), "key {key}");
        assert!(!sent_deferred(&event, "web_search"), "key {key}");
        assert!(built.is_none(), "key {key}");
        assert!(
            !sent_names(&event).contains(&"tool_search".to_owned()),
            "key {key}"
        );
        assert!(seen.lock().unwrap().is_empty(), "key {key}");
    }
}

/// The same name as a tool Fiber itself runs takes the key as usual.
#[test]
fn build_defers_the_same_name_when_it_is_not_hosted() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let mut inputs = build_inputs();
    inputs.deferrals = crate::prompt::Deferrals {
        tools: [("web_search".to_owned(), true)].into_iter().collect(),
        full_servers: std::collections::BTreeSet::new(),
    };
    let tools = tools_map(vec![registered("web_search", "builtin", false, None)]);
    let (_, definitions, event, built) =
        run_build(&inputs, &tools, true, Some(&factory), Vec::new());
    assert!(returned_deferred(&definitions, "web_search"));
    assert!(sent_deferred(&event, "web_search"));
    assert!(built.is_some());
}

/// A hosted tool stays out of the catalogue the factory builds from.
#[test]
fn build_leaves_hosted_tools_out_of_the_catalogue() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let factory = search_factory(&seen);
    let tools = tools_map(vec![
        registered_hosted("web_search", "builtin", true, None),
        registered("echo", "fx", true, None),
    ]);
    let (_, _, _, built) = run_build(&build_inputs(), &tools, true, Some(&factory), Vec::new());
    assert!(built.is_some());
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    assert_eq!(
        seen[0]
            .0
            .iter()
            .map(|definition| definition.name.clone())
            .collect::<Vec<_>>(),
        ["echo"]
    );
}

#[test]
fn the_unattended_line_leaves_out_ask_user_when_it_is_off() {
    let mut inputs = empty_inputs();
    let on = system_prompt(&inputs, "m", true, &[], &[]);
    inputs
        .modes
        .tools
        .insert("ask_user".to_owned(), crate::ToolMode::Off);
    let off = system_prompt(&inputs, "m", true, &[], &[]);
    assert!(
        on.contains("in your final reply. Ask with `ask_user`"),
        "{on}"
    );
    assert!(off.ends_with("in your final reply."), "{off}");
    assert!(!off.contains("ask_user"), "{off}");
}

/// A built-in's stand-in for the pinned default preamble.
struct Named(&'static str);

impl contract::tool::Tool for Named {
    fn definition(&self) -> contract::provider::ToolDefinition {
        contract::provider::ToolDefinition {
            name: self.0.into(),
            description: format!("The {} tool.", self.0),
            input_schema: serde_json::json!({"type": "object", "properties": {}}),
            deferred: false,
            hosted: None,
        }
    }

    fn guidelines(&self) -> Option<String> {
        Some(format!("Guideline for {}.", self.0))
    }

    fn effects(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
    ) -> Result<contract::tool::Effects, contract::tool::EffectsError> {
        panic!("never called")
    }

    fn run(
        &self,
        _: &serde_json::Map<String, serde_json::Value>,
        _: &dyn contract::tool::Cancel,
        _: &dyn contract::emit::Emit,
    ) -> contract::tool::Output {
        panic!("never called")
    }
}

/// With no mode set, the assembled preamble is what it was before modes
/// existed: the length and hash were taken from that build.
#[test]
fn the_default_preamble_bytes_are_unchanged() {
    use std::sync::Arc;
    let tools: Vec<Arc<dyn contract::tool::Tool>> =
        ["ask_user", "codemode", "read", "shell", "skill", "write"]
            .map(|name| Arc::new(Named(name)) as Arc<dyn contract::tool::Tool>)
            .into();
    let mut started = crate::test_world::Builder::new(vec![fakes::Scripted::text("done")])
        .tools(tools)
        .answerable(false)
        .build();
    started
        .inbox
        .send(contract::inbox::Delivery::Prompt(
            contract::inbox::Message {
                content: vec![contract::shapes::ContentPart::Text { text: "go".into() }],
                sender: contract::shapes::Sender {
                    origin: contract::shapes::Origin::Driver,
                    command_id: Some(contract::CommandId("c_1".into())),
                },
            },
            contract::inbox::Ack(Box::new(|_| {})),
        ))
        .unwrap();
    started.looped.turn().unwrap();
    let request = started.scripted_provider.requests().remove(0);
    let bytes = serde_json::to_vec(&(&request.system_prompt, &request.tools)).unwrap();
    assert!(
        request.system_prompt.contains("Ask with `ask_user`"),
        "the unattended line is in the pinned bytes"
    );
    pinned(&bytes, 2891, 0xacd8c74cdc1be657);
}
