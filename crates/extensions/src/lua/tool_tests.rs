//! `fiber.tool`'s registration checks (`docs/extensions.md`, "Registering")
//! and the effects table they share with a call.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code"
)]

use fakes::MUST_SUCCEED_WITHIN;
use std::sync::mpsc;

use contract::clock::Clock as _;
use contract::shapes::{DeclaredEffects, Effect};
use contract::tool::Bound;
use fakes::Deadline;
use fakes::clock::FakeClock;
use serde_json::json;

use super::super::host_calls::Pause;
use super::*;

/// An extension named `fiber.test/t` whose entry script is `init`, in a
/// fresh temporary directory kept beside it.
fn extension(init: &str) -> (fakes::TempDir, Arc<LuaExtension>) {
    let dir = fakes::TempDir::new("fiber-lua-tool");
    std::fs::write(dir.path().join("init.lua"), init).unwrap();
    let ext = LuaExtension::new(
        "fiber.test/t",
        dir.path(),
        "/nonexistent-fiber-home",
        FakeClock::new(),
    );
    (dir, Arc::new(ext))
}

/// Runs `read` on the extension's registrations on a thread, under `MUST_SUCCEED_WITHIN`.
#[track_caller]
fn registered<T: Send + 'static>(
    ext: &Arc<LuaExtension>,
    read: impl Fn(&super::super::CallbackTimeouts) -> T + Send + 'static,
) -> T {
    let (tx, rx) = mpsc::channel();
    let ext = Arc::clone(ext);
    std::thread::spawn(move || tx.send(ext.registered(read)));
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("waited for the entry script")
        .expect("the entry script ran")
}

#[track_caller]
fn tools(ext: &Arc<LuaExtension>) -> BTreeMap<String, DeclaredTool> {
    registered(ext, |timeouts| timeouts.tools.clone())
}

#[track_caller]
fn problems(ext: &Arc<LuaExtension>) -> Vec<String> {
    registered(ext, |timeouts| timeouts.hooks.problems.clone())
}

/// A whole spec as Lua source, with `field` set to `value`, or left out
/// when `value` is empty.
fn spec_with(field: &str, value: &str) -> String {
    let mut fields = vec![
        ("description", "\"d\""),
        ("input_schema", "{ type = \"object\" }"),
        ("effects", "{ effects = {}, reversible = true }"),
        ("timeout", "100"),
        ("run", "function() return \"\" end"),
        ("keep", ""),
    ];
    for slot in &mut fields {
        if slot.0 == field {
            slot.1 = value;
        }
    }
    let body: Vec<String> = fields
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{key} = {value}"))
        .collect();
    format!("{{ {} }}", body.join(", "))
}

#[test]
fn lua_schema_empty_tables_are_normalized_only_at_schema_positions() {
    let cases = [
        ("properties", "{ x = {} }", json!({"x": {}})),
        ("patternProperties", "{ x = {} }", json!({"x": {}})),
        ("$defs", "{ x = {} }", json!({"x": {}})),
        ("definitions", "{ x = {} }", json!({"x": {}})),
        ("dependentSchemas", "{ x = {} }", json!({"x": {}})),
        ("items", "{}", json!({})),
        ("additionalItems", "{}", json!({})),
        ("additionalProperties", "{}", json!({})),
        ("unevaluatedItems", "{}", json!({})),
        ("unevaluatedProperties", "{}", json!({})),
        ("propertyNames", "{}", json!({})),
        ("contains", "{}", json!({})),
        ("contentSchema", "{}", json!({})),
        ("not", "{}", json!({})),
        ("if", "{}", json!({})),
        ("then", "{}", json!({})),
        ("else", "{}", json!({})),
        ("allOf", "{}", json!([])),
        ("anyOf", "{}", json!([])),
        ("oneOf", "{}", json!([])),
        ("prefixItems", "{}", json!([])),
        ("dependencies", "{ x = {} }", json!({"x": []})),
    ];
    for (keyword, value, before) in cases {
        let field = format!(r#"["{keyword}"]"#);
        let source = format!(
            "fiber.tool('x', {{description='d', input_schema={{type='object', {field}={value}}}, effects={{effects={{}},reversible=true}}, timeout=100, run=function() end}})"
        );
        let (_dir, ext) = extension(&source);
        let schema = tools(&ext)["x"].input_schema.clone();
        assert_eq!(schema[keyword], before, "{keyword}: {schema}");
    }
}

#[test]
fn a_nested_property_schema_and_data_keywords_keep_their_conversion() {
    let (_dir, ext) = extension(
        "fiber.tool('x', {description='d', input_schema={type='object', properties={x={properties={}}}, required={}, enum={{properties={}}}, default={}}, effects={effects={},reversible=true}, timeout=100, run=function() end})",
    );
    let schema = &tools(&ext)["x"].input_schema;
    assert_eq!(schema["properties"]["x"]["properties"], json!({}));
    assert_eq!(schema["required"], json!([]));
    assert_eq!(schema["enum"][0]["properties"], json!([]));
    assert_eq!(schema["default"], json!([]));
}

#[test]
fn a_tool_registers_its_description_schema_effects_and_timeout() {
    let (_dir, ext) = extension(
        r#"
        fiber.tool("note_count", {
          description = "Counts the notes in a file.",
          input_schema = { type = "object", required = { "path" }, properties = { path = { type = "string" } } },
          effects = { effects = { "reads", "network", "reads" }, paths = { "note.txt" }, reversible = true },
          timeout = 2000,
          run = function() return "3 notes" end,
        })
        "#,
    );
    let tools = tools(&ext);
    let tool = tools.get("note_count").expect("note_count registered");
    assert_eq!(
        tool,
        &DeclaredTool {
            name: "note_count".to_owned(),
            description: "Counts the notes in a file.".to_owned(),
            input_schema: json!({
                "type": "object",
                "required": ["path"],
                "properties": { "path": { "type": "string" } }
            }),
            effects: Some(StaticEffects {
                declared: DeclaredEffects {
                    effects: vec![Effect::Reads, Effect::Network],
                    reversible: true,
                    paths: Some(vec!["note.txt".to_owned()]),
                    confined: false,
                },
                hosts: None,
            }),
            timeout: Duration::from_millis(2000),
            keep: Bound::DEFAULT,
        }
    );
    assert_eq!(
        serde_json::to_string(&tool.input_schema).unwrap(),
        r#"{"properties":{"path":{"type":"string"}},"required":["path"],"type":"object"}"#,
        "keys sorted, arrays kept in order"
    );
    assert!(problems(&ext).is_empty());
}

#[test]
fn a_duplicate_tool_registration_is_refused_and_keeps_the_first() {
    let (_dir, ext) = extension(
        r#"
        fiber.tool("same", {
          description = "First registration",
          input_schema = { type = "object" },
          effects = { effects = {}, reversible = true },
          timeout = 1000,
          run = function() return "first" end,
        })
        fiber.tool("same", {
          description = "Second registration",
          input_schema = { type = "object" },
          effects = { effects = {}, reversible = true },
          timeout = 1000,
          run = function() return "second" end,
        })
        "#,
    );
    assert_eq!(problems(&ext), ["`same` tool is already registered"]);
    assert_eq!(tools(&ext)["same"].description, "First registration");
    let running = Arc::clone(&ext);
    let result = on_thread(move || running.tool_run("same", json!({}), &fakes::CancelToken::new()));
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&result)
            .expect("the first tool run completes")
            .expect("the first tool runs"),
        Some(json!("first"))
    );
}

#[test]
fn an_effects_function_registers_with_no_static_effects() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"x\", {})\n",
        spec_with("effects", "function() return {} end")
    ));
    assert_eq!(tools(&ext).get("x").unwrap().effects, None);
}

#[test]
fn each_bad_spec_leaves_one_problem_and_the_rest_stand() {
    let schema = "`input_schema` must be a JSON object whose `type` is `object`";
    let timeout = "`timeout` must be a whole number of milliseconds above 0";
    let cases = [
        (
            "description",
            "",
            "`description` must be a non-empty string",
        ),
        (
            "description",
            "\"\"",
            "`description` must be a non-empty string",
        ),
        (
            "description",
            "7",
            "`description` must be a non-empty string",
        ),
        ("input_schema", "", schema),
        ("input_schema", "{}", schema),
        ("input_schema", "{ type = \"array\" }", schema),
        ("input_schema", "\"object\"", schema),
        ("effects", "", "missing `effects`"),
        (
            "effects",
            "\"reads\"",
            "`effects` must be a table or a function",
        ),
        (
            "effects",
            "{ effects = { \"reads\", \"deletes\" }, reversible = true }",
            "`effects`: \"deletes\" is not `reads`, `writes`, `executes` or `network`",
        ),
        (
            "effects",
            "{ effects = { \"reads\" } }",
            "`effects`: missing `reversible`",
        ),
        (
            "effects",
            "{ effects = {}, reversible = true, risky = true }",
            "`effects`: `risky` is not `effects`, `paths`, `reversible` or `hosts`",
        ),
        ("timeout", "", "missing `timeout`"),
        ("timeout", "0", timeout),
        ("timeout", "-5", timeout),
        ("timeout", "1.5", timeout),
        ("timeout", "\"100\"", timeout),
        ("run", "", "`run` must be a function"),
        ("run", "\"go\"", "`run` must be a function"),
    ];
    for (field, value, why) in cases {
        let (_dir, ext) = extension(&format!(
            "fiber.tool(\"bad\", {})\n\
             fiber.tool(\"good\", {})\n\
             fiber.command(\"c\", {{ timeout = 100, run = function() end }})\n",
            spec_with(field, value),
            spec_with("", ""),
        ));
        assert_eq!(
            problems(&ext),
            vec![format!("`bad` tool not registered: {why}")],
            "{field} = {value:?}"
        );
        let names: Vec<String> = tools(&ext).into_keys().collect();
        assert_eq!(names, ["good"], "{field} = {value:?}");
        assert!(
            registered(&ext, |t| t.commands.contains_key("c")),
            "{field} = {value:?}: the command stands"
        );
    }
}

/// The smallest accepted timeout, 1 ms, registers.
#[test]
fn a_timeout_of_one_millisecond_registers() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"x\", {})\n",
        spec_with("timeout", "1")
    ));
    assert_eq!(
        tools(&ext).get("x").unwrap().timeout,
        Duration::from_millis(1)
    );
}

#[test]
fn a_spec_that_is_not_a_table_is_refused() {
    let (_dir, ext) = extension("fiber.tool(\"x\", \"run\")\n");
    assert_eq!(
        problems(&ext),
        [
            "`x` tool not registered: it takes a table of `description`, `input_schema`, `effects`, `timeout`, `run` and optionally `keep`"
        ]
    );
    assert!(tools(&ext).is_empty());
}

#[test]
fn keep_absent_or_nil_registers_the_default_bound() {
    for spec in [spec_with("", ""), spec_with("keep", "nil")] {
        let (_dir, ext) = extension(&format!("fiber.tool(\"x\", {spec})\n"));
        assert_eq!(tools(&ext).get("x").unwrap().keep, Bound::DEFAULT, "{spec}");
        assert!(problems(&ext).is_empty(), "{spec}");
    }
}

#[test]
fn keep_declares_how_many_bytes_of_each_end_the_model_is_sent() {
    let cases = [
        (
            "{ head = 1024, tail = 1024 }",
            Bound {
                start: 1024,
                end: 1024,
            },
        ),
        ("{ tail = 8 }", Bound { start: 0, end: 8 }),
        ("{ head = 5 }", Bound { start: 5, end: 0 }),
        ("{ head = 0, tail = 1 }", Bound { start: 0, end: 1 }),
        ("{ head = 1, tail = 0 }", Bound { start: 1, end: 0 }),
    ];
    for (keep, bound) in cases {
        let (_dir, ext) = extension(&format!("fiber.tool(\"x\", {})\n", spec_with("keep", keep)));
        assert_eq!(tools(&ext).get("x").unwrap().keep, bound, "{keep}");
        assert!(problems(&ext).is_empty(), "{keep}");
    }
}

#[test]
fn each_bad_keep_leaves_one_problem_and_the_rest_stand() {
    let cases = [
        ("5", "`keep` must be a table of `head` and `tail`"),
        ("\"a\"", "`keep` must be a table of `head` and `tail`"),
        ("{}", "`keep`: `head` and `tail` cannot both be 0"),
        (
            "{ head = 0, tail = 0 }",
            "`keep`: `head` and `tail` cannot both be 0",
        ),
        (
            "{ head = -1 }",
            "`keep`: `head` must be a whole number of bytes",
        ),
        (
            "{ tail = -2 }",
            "`keep`: `tail` must be a whole number of bytes",
        ),
        (
            "{ head = 1.5 }",
            "`keep`: `head` must be a whole number of bytes",
        ),
        (
            "{ head = 1024.0 }",
            "`keep`: `head` must be a whole number of bytes",
        ),
        (
            "{ head = \"9\" }",
            "`keep`: `head` must be a whole number of bytes",
        ),
        ("{ stop = 5 }", "`keep`: `stop` is not `head` or `tail`"),
        ("{ start = 5 }", "`keep`: `start` is not `head` or `tail`"),
        ("{ [\"end\"] = 5 }", "`keep`: `end` is not `head` or `tail`"),
        ("{ 5 }", "`keep`: `1` is not `head` or `tail`"),
    ];
    for (keep, why) in cases {
        let (_dir, ext) = extension(&format!(
            "fiber.tool(\"bad\", {})\nfiber.tool(\"good\", {})\n",
            spec_with("keep", keep),
            spec_with("", ""),
        ));
        assert_eq!(
            problems(&ext),
            vec![format!("`bad` tool not registered: {why}")],
            "{keep}"
        );
        let names: Vec<String> = tools(&ext).into_keys().collect();
        assert_eq!(names, ["good"], "{keep}");
    }
}

#[test]
#[cfg(target_pointer_width = "64")]
fn keep_of_two_maxintegers_registers_on_a_64_bit_target() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"x\", {})\n",
        spec_with("keep", "{ head = math.maxinteger, tail = math.maxinteger }"),
    ));
    assert_eq!(
        tools(&ext).get("x").unwrap().keep,
        Bound {
            start: usize::try_from(i64::MAX).unwrap(),
            end: usize::try_from(i64::MAX).unwrap(),
        }
    );
    assert!(problems(&ext).is_empty());
}

#[test]
fn a_name_is_one_to_128_letters_digits_underscores_and_hyphens() {
    let long = "a".repeat(128);
    let too_long = "a".repeat(129);
    let accepted = [long.as_str(), "a", "Note_count-9"];
    let refused = [too_long.as_str(), "", "a b", "a/b", "a:b", "a.b"];
    let mut init = String::new();
    for name in accepted.iter().chain(&refused) {
        init.push_str(&format!("fiber.tool(\"{name}\", {})\n", spec_with("", "")));
    }
    init.push_str(&format!("fiber.tool(42, {})\n", spec_with("", "")));
    let (_dir, ext) = extension(&init);
    let names: Vec<String> = tools(&ext).into_keys().collect();
    let mut want: Vec<String> = accepted.iter().map(|s| (*s).to_owned()).collect();
    want.sort();
    assert_eq!(names, want);
    let mut expected: Vec<String> = refused
        .iter()
        .map(|name| {
            format!(
                "`{name}` tool not registered: a name is 1 to 128 of `A-Z`, `a-z`, `0-9`, `_` and `-`"
            )
        })
        .collect();
    expected.push("`42` tool not registered: the name must be a string".to_owned());
    assert_eq!(problems(&ext), expected);
}

#[test]
fn a_name_registered_twice_keeps_the_second() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"x\", {})\nfiber.tool(\"x\", {})\n",
        spec_with("description", "\"first\""),
        spec_with("description", "\"second\""),
    ));
    assert_eq!(tools(&ext).get("x").unwrap().description, "second");
}

#[test]
fn fiber_tool_after_the_entry_script_raises_and_registers_nothing() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"first\", {})\n\
         fiber.command(\"late\", {{ timeout = 1000, run = function()\n\
           local ok, e = pcall(function() fiber.tool(\"late\", {}) end)\n\
           return tostring(ok) .. \" \" .. tostring(e)\n\
         end }})\n",
        spec_with("", ""),
        spec_with("", ""),
    ));
    let before: Vec<String> = tools(&ext).into_keys().collect();
    let (tx, rx) = mpsc::channel();
    let caller = Arc::clone(&ext);
    std::thread::spawn(move || tx.send(caller.command("late", "")));
    let said = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&rx)
        .expect("waited for the command")
        .unwrap();
    assert_eq!(
        said,
        "false init.lua:3: fiber.tool: a tool registers only while `init.lua` runs"
    );
    assert_eq!(before, ["first"]);
    let after: Vec<String> = tools(&ext).into_keys().collect();
    assert_eq!(after, before);
    assert!(problems(&ext).is_empty());
}

#[test]
fn effects_from_reads_each_shape_and_refuses_each_bad_one() {
    assert_eq!(
        effects_from(&json!({"effects": [], "reversible": false})),
        Ok((
            DeclaredEffects {
                effects: Vec::new(),
                reversible: false,
                paths: None,
                confined: false,
            },
            None,
        ))
    );
    assert_eq!(
        effects_from(&json!({
            "effects": ["writes", "executes", "writes"],
            "reversible": true,
            "paths": []
        })),
        Ok((
            DeclaredEffects {
                effects: vec![Effect::Writes, Effect::Executes],
                reversible: true,
                paths: Some(Vec::new()),
                confined: false,
            },
            None,
        ))
    );
    let refused = [
        (
            json!(["reads"]),
            "it must be a table of `effects`, `paths`, `reversible` and `hosts`",
        ),
        (json!({"reversible": true}), "missing `effects`"),
        (
            json!({"effects": "reads", "reversible": true}),
            "`effects` must be a list",
        ),
        (
            json!({"effects": [1], "reversible": true}),
            "1 is not `reads`, `writes`, `executes` or `network`",
        ),
        (json!({"effects": []}), "missing `reversible`"),
        (
            json!({"effects": [], "reversible": "yes"}),
            "`reversible` must be true or false",
        ),
        (
            json!({"effects": [], "reversible": true, "paths": [1]}),
            "`paths` must be a list of strings",
        ),
        (
            json!({"effects": [], "reversible": true, "paths": "a"}),
            "`paths` must be a list of strings",
        ),
        (
            json!({"effects": [], "reversible": true, "subject": "a"}),
            "`subject` is not `effects`, `paths`, `reversible` or `hosts`",
        ),
    ];
    for (value, why) in refused {
        assert_eq!(effects_from(&value), Err(why.to_owned()), "{value}");
    }
}

// A tool call runs in the gaps of the extension's ordered stream
// (`docs/extensions.md`, "How an extension runs"): it neither waits behind
// a parked stream item nor holds the stream while it is parked.

/// Waits until `check` holds for the hub's state, or `MUST_SUCCEED_WITHIN` passes.
fn until(ext: &LuaExtension, check: impl Fn(&super::super::Shared) -> bool) -> bool {
    let shared = ext.hub.lock();
    ext.hub.wait_for(shared, MUST_SUCCEED_WITHIN, check)
}

/// Whether a started call is parked on a host call.
fn parked(shared: &super::super::Shared) -> bool {
    shared.calls.values().any(|progress| {
        matches!(
            progress,
            super::super::hub::Progress::Started {
                run: Run::Parked,
                ..
            }
        )
    })
}

/// Runs `call` on its own thread and hands back its result.
fn on_thread<T: Send + 'static>(call: impl FnOnce() -> T + Send + 'static) -> mpsc::Receiver<T> {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || match tx.send(call()) {
        Ok(()) | Err(mpsc::SendError(_)) => {}
    });
    rx
}

/// `require("go_<name>")` in `dir` signals that the callback has started:
/// the loader runs the registered observer before it opens the empty file.
fn go_module(dir: &std::path::Path, name: &str) -> mpsc::Receiver<()> {
    let path = dir.join(format!("go_{name}.lua"));
    std::fs::File::create(&path).unwrap();
    let (tx, rx) = mpsc::channel();
    crate::lua::observe_load(
        path.canonicalize().unwrap(),
        Box::new(move || match tx.send(()) {
            Ok(()) | Err(mpsc::SendError(_)) => {}
        }),
    );
    rx
}

/// A tool spec as Lua source with `timeout` and `run`.
fn tool_spec(timeout: u64, run: &str) -> String {
    format!(
        "{{ description = \"d\", input_schema = {{ type = \"object\" }}, \
           effects = {{ effects = {{}}, reversible = true }}, timeout = {timeout}, run = {run} }}"
    )
}

const AFTER_TOOL_HOOK: &str = "fiber.hook(\"after_tool\", { timeout = 5000, on_failure = \"non-blocking\",\n\
       run = function() return { content = \"hooked\" } end })\n";

#[test]
fn a_tool_call_completes_while_a_command_is_parked_on_an_ask() {
    let (_dir, ext) = extension(&format!(
        "fiber.command(\"wait\", {{ timeout = 5000, run = function() return tostring(host.ask(\"confirm\", {{ prompt = \"go?\" }}).confirmed) end }})\n\
         fiber.tool(\"quick\", {})\n",
        tool_spec(1000, "function() return \"quick\" end")
    ));
    ext.set_answerable(true);
    let waiting = Arc::clone(&ext);
    let _command = on_thread(move || waiting.command("wait", ""));
    assert!(
        until(&ext, |shared| !shared.asks.is_empty()),
        "waited for the command to ask"
    );
    let quick = Arc::clone(&ext);
    let ran = on_thread(move || quick.tool_run("quick", json!({}), &fakes::CancelToken::new()));
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&ran)
            .expect("the tool call ran while the command waited")
            .unwrap(),
        Some(json!("quick"))
    );
    assert_eq!(ext.hub.lock().asks.len(), 1, "the command still waits");
}

#[test]
fn a_hook_runs_to_completion_while_a_tool_call_is_parked() {
    let server = fakes::ProviderServer::start([fakes::Response::status(200, "ok")]).unwrap();
    server.hold();
    let url = server.url();
    let (_dir, ext) = extension(&format!(
        "{AFTER_TOOL_HOOK}fiber.tool(\"hold\", {})\n",
        tool_spec(
            5000,
            &format!("function() return host.http({{ url = \"{url}\" }}).body end")
        )
    ));
    let holding = Arc::clone(&ext);
    let _held = on_thread(move || holding.tool_run("hold", json!({}), &fakes::CancelToken::new()));
    assert!(
        server.await_requests(1, Deadline::after(MUST_SUCCEED_WITHIN)),
        "waited for the tool call to reach the server"
    );
    assert!(until(&ext, parked), "waited for the tool call to park");
    let hooked = Arc::clone(&ext);
    let answer = on_thread(move || hooked.hook("after_tool", 0, json!({"content": "x"})));
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&answer)
            .expect("the hook ran while the tool call was parked")
            .unwrap(),
        json!({"content": "hooked"})
    );
}

/// The VM has one thread: a tool spinning in Lua holds a hook of its
/// extension until the instruction hook stops it at its timeout.
#[test]
fn a_spinning_tool_holds_the_extensions_hook_until_its_timeout() {
    let clock = FakeClock::new();
    let dir = fakes::TempDir::new("fiber-lua-tool");
    std::fs::write(
        dir.path().join("init.lua"),
        format!(
            "{AFTER_TOOL_HOOK}fiber.tool(\"spin\", {})\n",
            tool_spec(100, "function() require(\"go_spin\") while true do end end")
        ),
    )
    .unwrap();
    let went = go_module(dir.path(), "spin");
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/t",
        dir.path(),
        "/nonexistent-fiber-home",
        clock.clone(),
    ));
    let spinning = Arc::clone(&ext);
    let asked = clock.now();
    let spun = on_thread(move || spinning.tool_run("spin", json!({}), &fakes::CancelToken::new()));
    Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&went)
        .expect("waited for the tool to spin");
    let hooked = Arc::clone(&ext);
    let answer = on_thread(move || hooked.hook("after_tool", 0, json!({"content": "x"})));
    assert!(
        until(&ext, |shared| shared
            .queue
            .iter()
            .any(|job| matches!(job.target, Target::Hook { .. }))),
        "waited for the hook to queue"
    );
    assert!(
        Deadline::after(Duration::from_millis(200))
            .recv(&answer)
            .is_err(),
        "the hook started while the tool held the thread"
    );
    let park = asked + Duration::from_millis(100) + crate::lua::GRACE;
    let parked = clock
        .mark_parked(park, fakes::Deadline::after(MUST_SUCCEED_WITHIN))
        .expect("the tool caller parks at the grace");
    let parked = parked.threads();
    assert_eq!(parked.len(), 1, "only the tool caller parks at the grace");
    let tool_caller = parked.into_iter().next().expect("the tool caller thread");
    clock.advance_when_parked(
        Some(park),
        Some(tool_caller),
        Duration::from_millis(100),
        &Deadline::after(MUST_SUCCEED_WITHIN),
    );
    let Err(Error::Timeout { callback, .. }) = Deadline::after(MUST_SUCCEED_WITHIN)
        .recv(&spun)
        .expect("the tool returned")
    else {
        panic!("the spinning tool did not time out");
    };
    assert_eq!(callback, "spin");
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&answer)
            .expect("the hook ran once the tool stopped")
            .unwrap(),
        json!({"content": "hooked"})
    );
}

/// Clears the settle hook when it drops, so a failing test leaves none.
struct SettleGuard;

impl Drop for SettleGuard {
    fn drop(&mut self) {
        super::super::host_calls::unpause_settle();
    }
}

/// A cancel that lands before `host.exec` is admitted ends the call at once,
/// with the clock never moved, and starts no run; the extension stays ready,
/// so the next call of the tool runs to its result. The settle hook orders
/// the cancel before admission, with no sleeps.
#[test]
fn a_cancel_before_exec_admission_ends_the_call_and_keeps_the_extension() {
    let dir = fakes::TempDir::new("fiber-lua-tool");
    let marker = dir.path().join("exec-started");
    std::fs::write(
        dir.path().join("init.lua"),
        format!(
            "fiber.tool(\"admit\", {})\n",
            tool_spec(
                5000,
                &format!(
                    "function() host.exec(\"sh\", {{ \"-c\", \"touch '{}'\" }}) return \"ran\" end",
                    marker.display()
                )
            )
        ),
    )
    .unwrap();
    let ext = Arc::new(LuaExtension::new(
        "fiber.test/t",
        dir.path(),
        "/nonexistent-fiber-home",
        FakeClock::new(),
    ));
    let cancel = fakes::CancelToken::new();
    let fired = Arc::new(std::sync::atomic::AtomicBool::new(false));
    super::super::host_calls::pause_settle({
        let ext = Arc::clone(&ext);
        let cancel = cancel.clone();
        Arc::new(move |target: &Target, pause: Pause| {
            if pause != Pause::Admission {
                return;
            }
            if matches!(target, Target::Tool(name) if name == "admit")
                && !fired.swap(true, Ordering::SeqCst)
            {
                cancel.cancel();
                assert!(
                    until(&ext, |shared| !shared.cancelled.is_empty()),
                    "waited for the cancel to mark the call"
                );
            }
        })
    });
    let _guard = SettleGuard;
    let cancelled = {
        let ext = Arc::clone(&ext);
        let cancel = cancel.clone();
        on_thread(move || ext.tool_run("admit", json!({}), &cancel))
    };
    assert!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&cancelled)
            .expect("the cancelled call returned without the clock moving")
            .unwrap()
            .is_none(),
        "the call ends cancelled"
    );
    assert!(!marker.exists(), "no run starts for a cancelled call");
    let again = Arc::clone(&ext);
    let ran = on_thread(move || again.tool_run("admit", json!({}), &fakes::CancelToken::new()));
    assert_eq!(
        Deadline::after(MUST_SUCCEED_WITHIN)
            .recv(&ran)
            .expect("the next call ran: the extension stayed ready")
            .unwrap(),
        Some(json!("ran"))
    );
    assert!(marker.exists(), "the next call's run started");
}

#[test]
fn is_http_url_delegates_to_the_shared_host_parser() {
    assert!(is_http_url("https://example.com"));
    assert!(!is_http_url("http://example.com:65536"));
}

#[test]
fn urls_from_reads_only_a_list_of_http_or_https_urls() {
    assert_eq!(urls_from(&json!([])), Some(Vec::new()));
    assert_eq!(
        urls_from(&json!(["https://a.test", "http://b.test/x"])),
        Some(vec![
            "https://a.test".to_owned(),
            "http://b.test/x".to_owned()
        ])
    );
    for value in [
        json!("x"),
        json!(null),
        json!({"url": "https://a.test"}),
        json!([1]),
        json!([true]),
        json!([["https://a.test"]]),
        json!(["https://a.test", "nope"]),
        json!(["https://a.test", 1]),
    ] {
        assert_eq!(urls_from(&value), None, "{value}");
    }
}

#[test]
fn effects_from_reads_hosts_beside_the_effects() {
    let network = || DeclaredEffects {
        effects: vec![Effect::Network],
        reversible: true,
        paths: None,
        confined: false,
    };
    assert_eq!(
        effects_from(&json!({"effects": ["network"], "reversible": true})),
        Ok((network(), None))
    );
    assert_eq!(
        effects_from(&json!({"effects": ["network"], "reversible": true, "hosts": []})),
        Ok((network(), Some(Vec::new())))
    );
    assert_eq!(
        effects_from(
            &json!({"effects": ["network"], "reversible": true, "hosts": ["https://a.test/x"]})
        ),
        Ok((network(), Some(vec!["https://a.test/x".to_owned()])))
    );
    for value in [
        json!({"effects": [], "reversible": true, "hosts": "https://a.test"}),
        json!({"effects": [], "reversible": true, "hosts": ["a.test"]}),
        json!({"effects": [], "reversible": true, "hosts": [1]}),
        json!({"effects": [], "reversible": true, "hosts": ["https://a.test", "nope"]}),
        json!({"effects": [], "reversible": true, "hosts": [false]}),
    ] {
        assert_eq!(
            effects_from(&value),
            Err("`hosts` must be a list of http or https URLs".to_owned()),
            "{value}"
        );
    }
}

#[test]
fn a_static_hosts_list_registers_beside_the_effects() {
    let (_dir, ext) = extension(
        "fiber.tool(\"x\", { description = \"d\", input_schema = { type = \"object\" },\n\
           effects = { effects = { \"network\" }, hosts = { \"https://a.test/x\" }, reversible = true },\n\
           timeout = 100, run = function() return \"\" end })\n",
    );
    assert_eq!(
        tools(&ext)
            .get("x")
            .unwrap()
            .effects
            .as_ref()
            .unwrap()
            .hosts,
        Some(vec!["https://a.test/x".to_owned()])
    );
    assert!(problems(&ext).is_empty());
}

#[test]
fn an_empty_hosts_table_registers_no_host_rather_than_unknown() {
    let (_dir, ext) = extension(
        "fiber.tool(\"x\", { description = \"d\", input_schema = { type = \"object\" },\n\
           effects = { effects = { \"network\" }, hosts = {}, reversible = true },\n\
           timeout = 100, run = function() return \"\" end })\n",
    );
    assert_eq!(
        tools(&ext)
            .get("x")
            .unwrap()
            .effects
            .as_ref()
            .unwrap()
            .hosts,
        Some(Vec::new())
    );
    assert!(problems(&ext).is_empty());
}

#[test]
fn an_effects_function_registers_no_static_hosts() {
    let (_dir, ext) = extension(&format!(
        "fiber.tool(\"x\", {})\n",
        spec_with("effects", "function() return {} end")
    ));
    assert_eq!(tools(&ext).get("x").unwrap().effects, None);
}

#[test]
fn a_bad_hosts_list_refuses_the_registration() {
    for hosts in ["\"https://a.test\"", "{ \"a.test\" }", "{ 1 }"] {
        let (_dir, ext) = extension(&format!(
            "fiber.tool(\"bad\", {{ description = \"d\", input_schema = {{ type = \"object\" }},\n\
               effects = {{ effects = {{ \"network\" }}, hosts = {hosts}, reversible = true }},\n\
               timeout = 100, run = function() return \"\" end }})\n\
             fiber.tool(\"good\", {})\n",
            spec_with("", ""),
        ));
        assert_eq!(
            problems(&ext),
            ["`bad` tool not registered: `effects`: `hosts` must be a list of http or https URLs"],
            "{hosts}"
        );
        let names: Vec<String> = tools(&ext).into_keys().collect();
        assert_eq!(names, ["good"], "{hosts}");
    }
}
