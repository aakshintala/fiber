//! Loader and picker boundary tests (`docs/tui.md`, extension loading).
use super::*;
use contract::clock::Clock;
use fakes::clock::FakeClock;
use tui::ext::{
    AnswerDisposition, Decision, FocusedInput, HandlerResult, KeyOutcome, LayoutInput,
    LedgerResult, RawRect, RawSpan, TuiCommand, TurnCardState, TurnGroupState, ValueInput,
};
use tui::layout::Region;

const TUI_DOC: &str = include_str!("../../../docs/tui.md");

fn assert_documented_fields(slot: &str, fields: &[&str]) {
    let marker = format!("**`{slot}`**");
    let mut lines = TUI_DOC.lines();
    let Some(heading) = lines.position(|line| line.starts_with(&marker)) else {
        panic!("docs/tui.md has no table for {slot}");
    };
    let table = TUI_DOC
        .lines()
        .skip(heading + 1)
        .take_while(|line| !line.starts_with("**"));
    let documented = table
        .filter_map(|line| line.strip_prefix("| "))
        .flat_map(|line| line.split('|'))
        .flat_map(|cell| cell.split('`').skip(1).step_by(2))
        .collect::<std::collections::BTreeSet<_>>();
    for field in fields.iter().copied().filter(|field| *field != "flat") {
        assert!(
            documented.contains(field),
            "docs/tui.md omits {field:?} from {slot}'s table"
        );
    }
}

#[test]
fn home_input_is_forwarded_as_its_exact_projected_table() {
    let expected = json!({
        "version": "0.1.0",
        "glyph": "⌇",
        "header": {"counts": [{"role": "muted", "text": "2 idle"}]},
        "chips": [],
        "list": [],
        "empty": true,
        "blockers": [],
        "blocker_keys": [],
        "foot": {"text": "help", "spans": [{"text": "help"}]},
        "placeholder": true,
        "flat": true,
    });
    let input = Input::Home(ValueInput::new(expected.clone(), true));
    assert_eq!(input_value(&input), expected);
}

#[test]
fn view_slot_input_is_forwarded_as_its_exact_projected_table() {
    let expected = json!({
        "spend": [{"turn": "t_1", "line": {"model": "m", "input_tokens": 3}}],
        "turns": ["t_1"],
        "delegates": [],
        "jobs": [],
        "flat": true,
    });
    let input = Input::View(ValueInput::new(expected.clone(), true));
    assert_eq!(input_value(&input), expected);
}

#[test]
// The approval input and replacement line count follow `docs/tui.md`, "The slots".
fn slot_draw_only_approval_reads_focus_choices_and_field_in_lua() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "approval",
        None,
        Some(concat!(
            "fiber.slot('approval',{timeout=100,render=function(input,width)\n",
            " assert(width == 40 and input.flat)\n",
            " assert(input.position == 2 and input.total == 4 and input.session == 'worker')\n",
            " assert(input.irreversible and input.call.tool == 'shell')\n",
            " assert(input.call.argument == 'npm test' and input.call.changed_by[1] == 'guard')\n",
            " assert(input.choices[1].id == 'once' and input.choices[1].label == 'Allow once')\n",
            " assert(input.focus == 'deny' and input.field == 7)\n",
            " local lines = builtin(input,width)\n",
            " assert(#lines == 1)\n",
            " return lines\n",
            "end})",
        )),
    );
    let (renderer, _notices) = loader.load();
    let input = Input::Approval(ValueInput::new(
        json!({
            "position": 2,
            "total": 4,
            "session": "worker",
            "irreversible": true,
            "call": {"tool": "shell", "argument": "npm test", "changed_by": ["guard"]},
            "facts": "runs a command · reviewer blocked the last calls",
            "choices": [
                {"id": "once", "label": "Allow once"},
                {"id": "deny", "label": "Deny  type to add feedback"}
            ],
            "focus": "deny",
            "field": 7,
            "flat": true,
        }),
        true,
    ));
    assert_documented_fields(
        "approval",
        &[
            "position",
            "total",
            "session",
            "irreversible",
            "call",
            "tool",
            "argument",
            "changed_by",
            "facts",
            "choices",
            "id",
            "label",
            "focus",
            "field",
            "flat",
        ],
    );
    let Decision::Draw { lines, .. } =
        renderer.render(&ctx(None), "approval", &input, 40, &|_, _| {
            vec![vec![RawSpan {
                text: "built".into(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the Lua approval slot draws its built-in lines")
    };
    assert_eq!(lines.len(), 1);
}

#[test]
// The form's tabs, options and choices follow `docs/tui.md`, "The slots".
fn slot_draw_only_question_form_reads_tabs_options_and_field_in_lua() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "form",
        None,
        Some(concat!(
            "fiber.slot('question_form',{timeout=100,render=function(input,width)\n",
            " assert(width == 40 and input.flat)\n",
            " assert(input.session == 'worker' and input.place.position == 1)\n",
            " assert(input.question_count == 2 and input.tabs[2].header == 'Publish')\n",
            " assert(input.question.text == 'Which targets?' and input.question.multi_select)\n",
            " assert(input.options[1].label == 'debug' and input.options[1].description == 'fast')\n",
            " assert(input.options[1].chosen and input.words.text == 'release')\n",
            " assert(input.words.cursor == 7 and input.next == 'Next →')\n",
            " assert(input.choices[1].id == 'tab:1' and input.focus == 'words')\n",
            " assert(input.field == 10)\n",
            " return builtin(input,width)\n",
            "end})",
        )),
    );
    let (renderer, _notices) = loader.load();
    let input = Input::QuestionForm(ValueInput::new(
        json!({
            "session": "worker",
            "place": {"position": 1, "total": 2},
            "question_count": 2,
            "tabs": [
                {"header": "Build", "answered": true},
                {"header": "Publish", "answered": false},
                {"header": "Submit", "answered": false}
            ],
            "question": {"text": "Which targets?", "multi_select": true},
            "options": [
                {"label": "debug", "description": "fast", "chosen": true},
                {"label": "release", "chosen": false}
            ],
            "words": {"text": "release", "cursor": 7},
            "next": "Next →",
            "choices": [{"id": "tab:1", "label": " Build "}],
            "focus": "words",
            "field": 10,
            "flat": true,
        }),
        true,
    ));
    assert_documented_fields(
        "question_form",
        &[
            "session",
            "place",
            "position",
            "total",
            "question_count",
            "tabs",
            "header",
            "answered",
            "question",
            "text",
            "multi_select",
            "options",
            "label",
            "description",
            "chosen",
            "words",
            "cursor",
            "next",
            "choices",
            "id",
            "focus",
            "field",
            "answers",
            "answer",
            "skipped",
            "note",
            "flat",
        ],
    );
    let Decision::Draw { lines, .. } =
        renderer.render(&ctx(None), "question_form", &input, 40, &|_, _| {
            vec![vec![RawSpan {
                text: "built".into(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the Lua question_form slot draws its built-in lines")
    };
    assert_eq!(lines[0][0].text, "built");
}

#[test]
// Offer items and decisions stay in input order (`docs/tui.md`, "The slots").
fn slot_draw_only_repository_offer_reads_items_and_decisions_in_lua() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "repository-offer",
        None,
        Some(concat!(
            "fiber.slot('repository_offer',{timeout=100,render=function(input,width)\n",
            " assert(width == 40 and not input.flat)\n",
            " assert(input.items[1].kind == 'extension' and input.items[1].name == 'lint')\n",
            " assert(input.items[1].summary == 'name: lint' and input.items[1].files[1] == 'init.lua')\n",
            " assert(input.items[1].version == '1.2.0' and input.items[1].diff == 'changed')\n",
            " assert(input.decisions[1] == 'approve' and input.cursor == 1)\n",
            " assert(input.focus == 'choice:1:approve')\n",
            " assert(input.choices[1].id == 'choice:1:approve')\n",
            " return builtin(input,width)\n",
            "end})",
        )),
    );
    let (renderer, _notices) = loader.load();
    let input = Input::RepositoryOffer(ValueInput::new(
        json!({
            "items": [{
                "kind": "extension",
                "name": "lint",
                "summary": "name: lint",
                "files": ["init.lua"],
                "version": "1.2.0",
                "diff": "changed"
            }],
            "decisions": ["approve"],
            "cursor": 1,
            "choices": [{"id": "choice:1:approve", "label": "approve"}],
            "focus": "choice:1:approve",
            "flat": false,
        }),
        false,
    ));
    assert_documented_fields(
        "repository_offer",
        &[
            "items",
            "kind",
            "extension",
            "hook",
            "mcp_server",
            "name",
            "summary",
            "files",
            "version",
            "diff",
            "decisions",
            "approve",
            "skip",
            "never",
            "cursor",
            "send",
            "close",
            "focus",
            "choices",
            "id",
            "label",
            "flat",
        ],
    );
    let Decision::Draw { .. } =
        renderer.render(&ctx(None), "repository_offer", &input, 40, &|_, _| {
            vec![vec![RawSpan {
                text: "built".into(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the Lua repository_offer slot draws its built-in lines")
    };
}

#[test]
fn view_slot_usage_reads_source_fields_and_can_call_builtin() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "view",
        None,
        Some(concat!(
            "fiber.slot('view:usage',{timeout=100,render=function(input,width)\n",
            " assert(input.flat and input.turns[1] == 't_1')\n",
            " assert(input.spend[1].line.model == 'm')\n",
            " assert(input.width == nil and input.search == nil and input.scroll == nil)\n",
            " local lines = builtin(input,width)\n",
            " lines[1][1].text = lines[1][1].text .. '|' .. input.spend[1].line.model\n",
            " return lines\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let input = Input::View(ValueInput::new(
        json!({
            "spend": [{"turn": "t_1", "line": {"model": "m", "input_tokens": 3}}],
            "turns": ["t_1"],
            "delegates": [],
            "jobs": [],
            "flat": true,
        }),
        true,
    ));
    let Decision::Draw { lines, .. } =
        renderer.render(&ctx(None), "view:usage", &input, 20, &|input, width| {
            assert_eq!(width, 20);
            assert!(matches!(input, Input::View(_)));
            vec![vec![RawSpan {
                text: "built in".to_owned(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the view slot returns its decorated built-in row")
    };
    assert_eq!(lines[0][0].text, "built in|m");
}

#[test]
fn view_slot_settings_reads_its_documented_fields_and_can_call_builtin() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "view",
        None,
        Some(concat!(
            "fiber.slot('view:settings',{timeout=100,render=function(input,width)\n",
            " assert(input.flat == false)\n",
            " assert(input.rows[1].kind == 'setting' and input.rows[1].key == 'tui.theme')\n",
            " assert(input.rows[1].value.kind == 'value' and input.rows[1].value.value == 'dark')\n",
            " assert(input.view.kind == 'choices' and input.view.key == 'tui.theme')\n",
            " assert(input.view.names[1] == 'auto' and input.view.current == 'dark')\n",
            " assert(input.width == nil and input.search == nil and input.scroll == nil)\n",
            " local lines = builtin(input,width)\n",
            " lines[1][1].text = lines[1][1].text .. '|' .. input.rows[1].key\n",
            " return lines\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let input = Input::View(ValueInput::new(
        json!({
            "rows": [{
                "kind": "setting",
                "key": "tui.theme",
                "value": {"kind": "value", "value": "dark"},
                "layer": "global",
                "tab": "appearance",
                "label": "Theme",
                "description": "Color theme",
                "control": {"kind": "theme"},
                "scope": "any_without_repository",
            }],
            "view": {
                "kind": "choices",
                "key": "tui.theme",
                "layer": "global",
                "names": ["auto", "dark", "light"],
                "current": "dark",
            },
            "flat": false,
        }),
        false,
    ));
    let Decision::Draw { lines, .. } =
        renderer.render(&ctx(None), "view:settings", &input, 40, &|input, width| {
            assert_eq!(width, 40);
            assert!(matches!(input, Input::View(_)));
            vec![vec![RawSpan {
                text: "Settings".to_owned(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the settings view slot draws its decorated built-in row")
    };
    assert_eq!(lines[0][0].text, "Settings|tui.theme");
}

#[test]
fn view_slot_quota_decorates_its_builtin_first_row() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "view",
        None,
        Some(concat!(
            "fiber.slot('view:quota',{timeout=100,render=function(input,width)\n",
            " assert(input.rows[1].provider == 'example')\n",
            " local lines = builtin(input,width)\n",
            " lines[1][1].text = lines[1][1].text .. '|' .. input.rows[1].provider\n",
            " return lines\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let input = Input::View(ValueInput::new(
        json!({
            "rows": [{"provider": "example", "credential": "work", "windows": []}],
            "notice_at": 80.0,
            "fetching": false,
            "flat": false,
        }),
        false,
    ));
    let Decision::Draw { lines, .. } =
        renderer.render(&ctx(None), "view:quota", &input, 20, &|_, _| {
            vec![vec![RawSpan {
                text: "Quota".to_owned(),
                ..RawSpan::default()
            }]]
        })
    else {
        panic!("the quota slot draws its decorated built-in row")
    };
    assert_eq!(lines[0][0].text, "Quota|example");
}

#[test]
fn home_slot_receives_home_source_and_can_call_builtin() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "home",
        None,
        Some(concat!(
            "fiber.slot('home',{timeout=100,render=function(input,width)\n",
            " assert(input.flat and input.version == '0.1.0')\n",
            " assert(input.logo == nil and input.question == nil)\n",
            " assert(input.list[1].since == nil and input.list[1].name == 'worker')\n",
            " local lines = builtin(input,width-1)\n",
            " lines[1][1].text = lines[1][1].text .. '|' .. input.version\n",
            " return lines\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let input = Input::Home(ValueInput::new(
        json!({
            "version": "0.1.0",
            "glyph": "⌇",
            "header": {"counts": []},
            "chips": [],
            "list": [{"kind": "live", "name": "worker"}],
            "empty": false,
            "blockers": [],
            "blocker_keys": [],
            "foot": {"text": "", "spans": []},
            "placeholder": false,
            "flat": true,
        }),
        true,
    ));
    let terminal_thread = std::thread::current().id();
    let decision = renderer.render(&ctx(None), "home", &input, 20, &|_, width| {
        assert_eq!(std::thread::current().id(), terminal_thread);
        assert_eq!(width, 19);
        vec![vec![RawSpan {
            text: "built in".into(),
            ..RawSpan::default()
        }]]
    });
    let Decision::Draw { lines, .. } = decision else {
        panic!("the home slot draws its built-in lines: {decision:?}")
    };
    assert_eq!(lines[0][0].text, "built in|0.1.0");
}

#[test]
fn layout_input_projects_only_size_shown_regions_and_flat() {
    let input = Input::Layout(LayoutInput::new(
        160,
        40,
        vec![Region::Rail, Region::Conversation, Region::Panel],
        true,
    ));
    assert_eq!(
        input_value(&input),
        json!({
            "width": 160,
            "height": 40,
            "regions": ["rail", "conversation", "panel"],
            "flat": true,
        })
    );
}

#[test]
fn layout_slot_reads_its_input_and_builtin_returns_a_region_map() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "layout",
        None,
        Some(concat!(
            "fiber.slot('layout',{timeout=100,render=function(input,width)\n",
            " assert(input.width == 160 and input.height == 40 and width == 160)\n",
            " assert(input.flat == true and #input.regions == 2)\n",
            " assert(input.regions[1] == 'conversation' and input.regions[2] == 'panel')\n",
            " return builtin(input,width)\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let input = LayoutInput::new(160, 40, vec![Region::Conversation, Region::Panel], true);
    let built = vec![
        (
            Region::Conversation,
            RawRect {
                x: 0,
                y: 0,
                width: 120,
                height: 40,
            },
        ),
        (
            Region::Panel,
            RawRect {
                x: 120,
                y: 0,
                width: 40,
                height: 40,
            },
        ),
    ];
    let Decision::Draw { lines: regions, .. } =
        renderer.render_layout(&ctx(None), &input, &|_| built.clone())
    else {
        panic!("the compatible layout slot draws")
    };
    let mut actual = regions;
    actual.sort_by_key(|left| left.0);
    let mut expected = built;
    expected.sort_by_key(|left| left.0);
    assert_eq!(actual, expected);
}

#[test]
fn layout_slot_rejects_unknown_lua_region_names_as_failure() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "layout",
        None,
        Some(concat!(
            "fiber.slot('layout',{timeout=100,render=function(input,width)\n",
            " return {other={x=0,y=0,width=160,height=40}}\n",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "load notices: {notices:?}");
    let input = LayoutInput::new(160, 40, vec![Region::Conversation], true);
    let decision = renderer.render_layout(&ctx(None), &input, &|_| {
        vec![(
            Region::Conversation,
            RawRect {
                x: 0,
                y: 0,
                width: 160,
                height: 40,
            },
        )]
    });
    assert!(
        matches!(decision, Decision::Fail(_)),
        "unexpected decision: {decision:?}"
    );
}

#[test]
fn turn_card_message_entries_serialize_all_message_fields() {
    let entry = tui::ext::TurnEntry::Message {
        source: "session",
        label: std::borrow::Cow::Borrowed("worker"),
        text: "please check",
        images: vec![tui::ext::PromptImage {
            path: "image.png",
            width: 12,
            height: 8,
        }],
        ts: 1234,
    };
    assert_eq!(
        entry_value(&entry),
        json!({
            "kind": "message",
            "source": "session",
            "label": "worker",
            "text": "please check",
            "images": [{"path": "image.png", "width": 12, "height": 8}],
            "ts": 1234
        })
    );
}

fn fixture() -> (fakes::TempDir, Loader) {
    let dir = fakes::TempDir::new("fiber-tui-loader");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    (dir, Loader::new(sources, FakeClock::new()))
}

#[test]
fn a_top_level_c_hang_abandons_the_load_and_keeps_startup_unblocked() {
    let (_dir, loader) = fixture();
    let entry = package(
        &loader,
        "stalled",
        None,
        Some(concat!(
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'\n",
            "string.match(text, '^%s*(.-)%s*$')\n",
            "fiber.slot('error_line',{timeout=100,render=function() return {{{text='extension'}}} end})",
        )),
    );
    let sources = loader.sources.clone();
    let origin = FakeClock::new().now();
    let load_timeout = extensions::TuiVm::load_timeout();
    let (loaded_tx, loaded_rx) = std::sync::mpsc::channel();
    let loading = std::thread::spawn(move || {
        let clock = std::sync::Arc::new(FrozenWorkerDeadlineClock::new(
            origin,
            load_timeout + std::time::Duration::from_millis(1),
        ));
        let loader = Loader::new(sources, clock);
        let (renderer, notices) = loader.load();
        let pending = renderer.take_pending();
        let extension_loaded =
            renderer.fills_for(&ctx(None), "error_line") != SlotSelection::Absent;
        loaded_tx
            .send((notices, pending, extension_loaded))
            .unwrap();
    });
    let (load_notices, pending, extension_loaded) =
        fakes::Deadline::after(std::time::Duration::from_secs(10))
            .recv_or_fail(&loaded_rx, "the terminal-home TUI load to finish");
    loading.join().unwrap();

    assert!(load_notices.is_empty(), "load notices: {load_notices:?}");
    assert!(!extension_loaded, "the C-hung extension was registered");
    assert_eq!(pending.len(), 1, "pending notices: {pending:?}");
    assert_eq!(pending[0].0, "extension_abandoned", "{pending:?}");
    assert!(
        pending[0].1.contains("Extension `stalled` was abandoned")
            && pending[0].1.contains("`tui/init.lua` could not be stopped"),
        "pending notices: {pending:?}"
    );

    std::fs::write(
        entry.join("tui/init.lua"),
        "fiber.slot('error_line',{timeout=100,render=function() return {{{text='clean'}}} end})",
    )
    .unwrap();
    let clean_loader = Loader::new(loader.sources.clone(), FakeClock::new());
    let (renderer, notices) = clean_loader.load();
    assert!(notices.is_empty(), "clean load notices: {notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "error_line"),
        SlotSelection::Draw {
            extension: "stalled".into()
        }
    );
    assert!(renderer.take_pending().is_empty());
}
fn package(
    loader: &Loader,
    name: &str,
    range: Option<Value>,
    source: Option<&str>,
) -> std::path::PathBuf {
    let dir = config::extensions_dir(&loader.sources.home).join(name);
    std::fs::create_dir_all(&dir).unwrap();
    let mut manifest = json!({"name":name,"version":"v3.0.0","fiber":"0.1.0","api":1});
    if let Some(range) = range {
        manifest["tui"] = json!({"session_versions":range});
    }
    std::fs::write(dir.join("extension.json"), manifest.to_string()).unwrap();
    if let Some(source) = source {
        std::fs::create_dir_all(dir.join("tui")).unwrap();
        std::fs::write(dir.join("tui/init.lua"), source).unwrap();
    }
    dir
}
const SCRIPT: &str = "fiber.slot('ledger_row', {timeout=100, render=function(input,width) return {{{text='custom'}}} end})";
fn ctx(half: Option<Vec<(&str, &str)>>) -> SessionCtx {
    SessionCtx {
        session_id: Some(contract::SessionId("s".into())),
        halves: half.map(|pairs| {
            pairs
                .into_iter()
                .map(|(k, v)| (k.into(), v.into()))
                .collect()
        }),
    }
}

fn render(renderer: &dyn Renderer, ctx: &SessionCtx) -> Decision {
    let args = json!({});
    let row = tui::ext::LedgerRow {
        changed_by: None,
        name: "shell",
        arguments: &args,
        state: CallState::Completed(LedgerResult {
            exit: Some(0),
            duration_ms: Some(1),
            lines: 1,
            changes: &[],
            output: "",
        }),
        answer: None,
        recipient: None,
        flat: false,
    };
    renderer.render(
        ctx,
        "ledger_row",
        &Input::LedgerRow(row),
        80,
        &|_, _| vec![],
    )
}
#[test]
fn client_only_receives_each_session_and_reload_rereads_source() {
    let (_dir, loader) = fixture();
    let dir = package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,render=function(input) return {{{text=input.session_id}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    for session in ["parent", "delegate"] {
        let mut ctx = ctx(Some(vec![]));
        ctx.session_id = Some(contract::SessionId(session.into()));
        let Decision::Draw { lines, .. } = render(&*renderer, &ctx) else {
            panic!("client-only draws")
        };
        assert_eq!(lines[0][0].text, session);
    }
    std::fs::write(dir.join("tui/init.lua"), SCRIPT).unwrap();
    let (renderer, _) = loader.load();
    let Decision::Draw { lines, .. } = render(&*renderer, &ctx(None)) else {
        panic!("rebuilt")
    };
    assert_eq!(lines[0][0].text, "custom");
}
#[test]
fn compatible_boundaries_and_zero_contender_version_notices_are_deduplicated() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        Some(json!({"min":"v1.2.0","before":"v2.0.0"})),
        Some(SCRIPT),
    );
    let (renderer, _) = loader.load();
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Absent
    );
    assert!(renderer.take_pending().is_empty());
    for version in ["v1.2.0", "v1.9.9"] {
        assert_eq!(
            renderer.fills_for(&ctx(Some(vec![("a", version)])), "ledger_row"),
            SlotSelection::Draw {
                extension: "a".into()
            }
        );
    }
    for version in ["v1.1.9", "v2.0.0", "not-a-tag"] {
        for _ in 0..2 {
            assert_eq!(
                renderer.fills_for(&ctx(Some(vec![("a", version)])), "ledger_row"),
                SlotSelection::Absent
            );
        }
        let notices = renderer.take_pending();
        // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "extension_incompatible");
        assert!(notices[0].1.contains("v3.0.0"));
        assert!(notices[0].1.contains(version));
    }
    for _ in 0..2 {
        renderer.fills_for(&ctx(Some(vec![])), "ledger_row");
    }
    let notices = renderer.take_pending();
    // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
    assert_eq!(notices.len(), 1);
    assert!(notices[0].1.contains("not loaded"));
    let (renderer, _) = loader.load();
    renderer.fills_for(&ctx(Some(vec![])), "ledger_row");
    // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
    assert_eq!(
        renderer.take_pending().len(),
        1,
        "reload resets version notice cadence"
    );
}
#[test]
fn invalid_winner_single_contender_and_compatible_rival_win_silently() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        Some(json!({"min":"v1.0.0","before":"v2.0.0"})),
        Some(SCRIPT),
    );
    package(&loader, "b", None, Some(SCRIPT));
    for winner in ["a", "missing", "disabled"] {
        std::fs::write(
            loader.sources.home.join("config.json"),
            json!({"tui":{"slots":{"ledger_row":winner}}}).to_string(),
        )
        .unwrap();
        let (renderer, _) = loader.load();
        assert_eq!(
            renderer.fills_for(&ctx(Some(vec![("a", "v2.0.0")])), "ledger_row"),
            SlotSelection::Draw {
                extension: "b".into()
            }
        );
        let notices = renderer.take_pending();
        // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "extension_incompatible");
    }
}
#[test]
fn changed_compatible_sets_and_configured_values_get_new_conflict_notices() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(SCRIPT));
    package(&loader, "b", None, Some(SCRIPT));
    package(&loader, "c", Some(json!({"min":"v1.0.0"})), Some(SCRIPT));
    let (renderer, _) = loader.load();
    for state in [ctx(None), ctx(Some(vec![("c", "v1.0.0")]))] {
        for _ in 0..2 {
            assert_eq!(
                renderer.fills_for(&state, "ledger_row"),
                SlotSelection::Suppressed
            );
        }
        let notices = renderer.take_pending();
        // `docs/tui.md`, "When two extensions want one slot": one command_conflict per slot and set of contenders until /reload.
        assert_eq!(notices.len(), 1);
        assert_eq!(notices[0].0, "command_conflict");
    }
    // Exercise the key itself on one composite, without resetting the notice sets.
    let mut composite = Composite::default();
    let config = config::Config::load(loader.sources.clone()).unwrap();
    for name in ["a", "b"] {
        let dir = config::extensions_dir(&loader.sources.home).join(name);
        composite.candidates.insert(
            name.into(),
            load_one(&dir, &config, &loader.clock).unwrap().unwrap(),
        );
    }
    for value in ["bad-one", "bad-two"] {
        composite
            .configured
            .insert("ledger_row".into(), value.into());
        assert_eq!(
            composite.fills_for(&ctx(None), "ledger_row"),
            SlotSelection::Suppressed
        );
        let notices = composite.take_pending();
        // `docs/tui.md`, "When two extensions want one slot": one command_conflict per slot and set of contenders until /reload.
        assert_eq!(notices.len(), 1);
        assert!(notices[0].1.contains(value));
    }
}
#[test]
fn config_reload_error_keeps_existing_error_code_and_empty_renderer() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(SCRIPT));
    std::fs::write(loader.sources.home.join("config.json"), "{").unwrap();
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "Notices": an event notice reports its failure once.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "config_invalid");
    assert!(!renderer.fills("ledger_row"));
}
#[test]
fn runtime_and_wrong_shape_callbacks_keep_typed_hook_failure_identity() {
    for source in [
        "fiber.slot('ledger_row',{timeout=100,render=function() error('fixture') end})",
        "fiber.slot('ledger_row',{timeout=100,render=function() return false end})",
    ] {
        let (_dir, loader) = fixture();
        package(&loader, "a", None, Some(source));
        let (renderer, _) = loader.load();
        let Decision::Fail(failure) = render(&*renderer, &ctx(None)) else {
            panic!("callback fails")
        };
        assert_eq!(failure.kind, FailureKind::HookFailed);
        assert_eq!(failure.extension, "a");
        assert!(
            renderer.fills("ledger_row"),
            "non-timeout errors do not disable the VM"
        );
    }
}

// The detach gate lives in the worker thread's own state. `VmThread::spawn`
// runs the setup closure on the worker while it loads the VM, so the value
// the closure stores here dies on the worker when its thread exits, after
// the worker-owned VM has dropped. The test thread never touches this
// storage, and the test holds no `Arc` to anything the worker drops, so no
// teardown drop can land on the wrong thread by construction.
thread_local! {
    static WORKER_TEARDOWN_GATE: std::cell::RefCell<Option<WorkerTeardownGate>> =
        const { std::cell::RefCell::new(None) };
}

struct WorkerTeardownGate {
    entered: std::sync::mpsc::Sender<std::thread::ThreadId>,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    finished: std::sync::mpsc::Sender<()>,
}

impl Drop for WorkerTeardownGate {
    fn drop(&mut self) {
        let _entered = self.entered.send(std::thread::current().id());
        if let Ok(release) = self.release.get_mut() {
            let _released = release.recv();
        }
        let _finished = self.finished.send(());
    }
}

#[test]
fn dropping_vm_thread_does_not_wait_for_worker_owned_vm_drop() {
    const WAIT: std::time::Duration = std::time::Duration::from_secs(10);

    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (finished_tx, finished_rx) = std::sync::mpsc::channel();
    let clock = FakeClock::new();
    let worker_clock: std::sync::Arc<dyn Clock> = clock.clone();
    let (mut vm, _) = VmThread::spawn(
        "drop-gate",
        move || {
            // This closure runs on the worker, so the gate it stores dies
            // on the worker. Pure Lua cannot create a value whose drop
            // signals the test: the setup channel into the worker carries
            // only the source text, so the worker thread's own state is
            // where the test places its gate.
            WORKER_TEARDOWN_GATE.with(|gate| {
                *gate.borrow_mut() = Some(WorkerTeardownGate {
                    entered: entered_tx,
                    release: std::sync::Mutex::new(release_rx),
                    finished: finished_tx,
                });
            });
            Ok(
                "fiber.slot('error_line',{timeout=100,render=function() return {{{text='ok'}}} end})"
                    .to_owned(),
            )
        },
        worker_clock.clone(),
    )
    .unwrap();
    assert!(
        vm.call(
            std::time::Duration::from_millis(100),
            "error_line",
            None,
            &json!({}),
            80,
            &|_, _| Vec::new(),
        )
        .is_ok()
    );
    drop(worker_clock);
    drop(clock);

    // The drop runs on this thread, so reaching the next statement proves
    // it returned; no channel handoff bounds that observation.
    let main_id = std::thread::current().id();
    drop(vm);
    // The worker sends `entered` from its teardown gate before blocking on
    // `release`, and `release` is still unsent, so the worker cannot have
    // finished; its sender is alive, so the channel cannot be disconnected
    // either. Every wall-clock wait below guards worker progress the test
    // drives, never the drop's return.
    let entered = fakes::Deadline::after(WAIT)
        .recv_or_fail(&entered_rx, "the worker teardown to reach its gate");
    assert_eq!(
        finished_rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty)
    );
    assert_ne!(entered, main_id);
    let _released = release_tx.send(());
    fakes::Deadline::after(WAIT).recv_or_fail(&finished_rx, "the worker teardown to finish");
}

#[test]
fn hanging_renderer_misses_its_deadline() {
    const CALLBACK: std::time::Duration = std::time::Duration::from_millis(50);
    const WAIT: std::time::Duration = std::time::Duration::from_millis(100);
    // Pins prompt abandon once the fake advance passes the worker's
    // deadline: any full wall-budget burn fails here.
    const TIGHT: std::time::Duration = std::time::Duration::from_millis(25);

    let dir = fakes::TempDir::new("fiber-tui-hanging-renderer");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let clock = FakeClock::new();
    let loader = Loader::new(sources, clock.clone());
    package(
        &loader,
        "slow",
        None,
        Some(concat!(
            "fiber.slot('error_line',{timeout=50,render=function(input,width) ",
            "builtin(input,width); ",
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); ",
            "return {{{text='late'}}} end})",
        )),
    );
    let (started_tx, started_rx) = std::sync::mpsc::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let (result_tx, result_rx) = std::sync::mpsc::channel();
    let call = std::thread::Builder::new()
        .name("tui-hanging-renderer-test".to_owned())
        .spawn(move || {
            let (renderer, notices) = loader.load();
            assert!(notices.is_empty(), "load notices: {notices:?}");
            let builtin = move |_: &Input<'_>, _width| {
                let _started = started_tx.send(());
                // Holds the loader here until the test has advanced past
                // the worker's deadline, so the budget read below sees the
                // advance on every run instead of racing it. The test owns
                // the sender: its panic drops it and releases this wait.
                let _released = release_rx.recv();
                Vec::new()
            };
            let input = Input::ErrorLine(tui::ext::ErrorLine {
                code: contract::ErrorCode::IoFailed,
                message: "fixture",
                provider: None,
                flat: false,
            });
            let decision = renderer.render(&ctx(None), "error_line", &input, 80, &builtin);
            let pending = renderer.take_pending();
            let second = renderer.render(&ctx(None), "error_line", &input, 80, &builtin);
            let second_pending = renderer.take_pending();
            drop(result_tx.send((decision, pending, second, second_pending)));
        })
        .unwrap();

    #[allow(
        clippy::disallowed_methods,
        reason = "the test bounds the helper-thread signal before checking its result"
    )]
    let started = started_rx.recv_timeout(WAIT);
    assert!(started.is_ok(), "the renderer requests its builtin in time");
    #[allow(
        clippy::disallowed_methods,
        reason = "the test advances its fake clock only after the renderer requested builtin"
    )]
    clock.advance(CALLBACK);
    // Releases the loader only after the advance: its budget read lands
    // past the worker's deadline on every run, so the first render
    // abandons promptly instead of burning its wall budget.
    let _released = release_tx.send(());
    #[allow(
        clippy::disallowed_methods,
        reason = "the test bounds the answer below the full wall budget the losing interleave burns"
    )]
    let result = result_rx.recv_timeout(TIGHT);
    let Ok((decision, notices, second, second_notices)) = result else {
        drop(call);
        panic!("hanging renderer did not answer inside two declared deadlines: {result:?}");
    };
    assert!(
        matches!(decision, Decision::NotForSession { .. }),
        "an abandoned renderer falls back to the built-in: {decision:?}"
    );
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "extension_abandoned");
    assert!(
        notices[0]
            .1
            .contains("`render` could not be stopped at its timeout")
    );
    assert!(matches!(second, Decision::NotForSession { .. }));
    assert!(second_notices.is_empty(), "the abandoned VM is latched off");
    assert!(matches!(
        started_rx.try_recv(),
        Err(std::sync::mpsc::TryRecvError::Empty | std::sync::mpsc::TryRecvError::Disconnected)
    ));
    call.join().unwrap();
}

#[test]
fn render_deadline_reports_typed_extension_failure_and_switches_off() {
    // The binary cases keep the screen fallback; this one proves that a
    // cooperative VM timeout remains a typed failure, not an abandon.
    let dir = fakes::TempDir::new("fiber-tui-render-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let origin = FakeClock::new().now();
    let clock = std::sync::Arc::new(WorkerDeadlineClock::new(origin));
    let loader = Loader::new(sources, clock.clone());
    package(
        &loader,
        "slow",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,render=function() builtin() while true do end end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let args = json!({});
    let row = tui::ext::LedgerRow {
        changed_by: None,
        name: "shell",
        arguments: &args,
        state: CallState::Completed(LedgerResult {
            exit: Some(0),
            duration_ms: Some(1),
            lines: 1,
            changes: &[],
            output: "",
        }),
        answer: None,
        recipient: None,
        flat: false,
    };
    let input = Input::LedgerRow(row);
    // The builtin signals that the callback is waiting. Only the VM thread's
    // clock advances, so its hook answers before the terminal's deadline.
    let over = |_: &Input<'_>, _: u16| {
        clock.advance();
        Vec::new()
    };
    let Decision::Fail(failure) = renderer.render(&ctx(None), "ledger_row", &input, 80, &over)
    else {
        panic!("overdue render fails")
    };
    assert_eq!(failure.kind, FailureKind::ExtensionFailedAlreadyReported);
    assert_eq!(failure.extension, "slow");
    // A cooperative timeout switches the extension off and reports once.
    let notices = renderer.take_pending();
    assert_eq!(notices.len(), 1, "timeout notices: {notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    assert!(
        notices[0].1.contains("slow"),
        "timeout notices: {notices:?}"
    );
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Absent
    );
    assert!(!renderer.fills("ledger_row"));
    let Decision::NotForSession { .. } =
        renderer.render(&ctx(None), "ledger_row", &input, 80, &|_, _| vec![])
    else {
        panic!("off renderer stays inert")
    };
    assert!(renderer.take_pending().is_empty(), "no repeated notice");
}

#[test]
fn compatible_first_selection_and_notice_cadence() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        Some(json!({"min":"v1.0.0","before":"v2.0.0"})),
        Some(SCRIPT),
    );
    package(&loader, "b", None, Some(SCRIPT));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
    assert!(renderer.take_pending().is_empty());
    for _ in 0..2 {
        assert_eq!(
            renderer.fills_for(&ctx(Some(vec![])), "ledger_row"),
            SlotSelection::Draw {
                extension: "b".into()
            }
        );
    }
    let notices = renderer.take_pending();
    // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "extension_incompatible");
    assert!(notices[0].1.contains("v3.0.0"));
    assert!(notices[0].1.contains("not loaded"));
    let both = ctx(Some(vec![("a", "v1.0.0")]));
    assert_eq!(
        renderer.fills_for(&both, "ledger_row"),
        SlotSelection::Suppressed
    );
    assert_eq!(
        renderer.fills_for(&both, "ledger_row"),
        SlotSelection::Suppressed
    );
    let notices = renderer.take_pending();
    // `docs/tui.md`, "When two extensions want one slot": one command_conflict per slot and set of contenders until /reload.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "command_conflict");
    assert!(notices[0].1.contains("a, b"));
    assert_eq!(
        renderer.fills_for(&ctx(Some(vec![("a", "v2.0.0")])), "ledger_row"),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
    // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
    assert_eq!(renderer.take_pending().len(), 1);
    assert_eq!(
        renderer.fills_for(
            &ctx(Some(vec![("a", "v1.0.0-nightly.20260101")])),
            "ledger_row"
        ),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
}

#[test]
fn reload_rereads_winner_and_enabled_files_and_empty_composite() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(SCRIPT));
    package(&loader, "b", None, Some(SCRIPT));
    let write = |value: Value| {
        std::fs::write(loader.sources.home.join("config.json"), value.to_string()).unwrap()
    };
    write(json!({"tui":{"slots":{"ledger_row":"a"}}}));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    write(json!({"tui":{"slots":{"ledger_row":"b"}}}));
    let (renderer, _) = loader.load();
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
    write(json!({"tui":{"slots":{"ledger_row":"missing"}}}));
    let (renderer, _) = loader.load();
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Suppressed
    );
    let notices = renderer.take_pending();
    assert!(notices[0].1.contains("tui.slots.\"ledger_row\""));
    assert!(notices[0].1.contains("`missing`"));
    write(json!({"extensions":{"a":{"enabled":false},"b":{"enabled":false}}}));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Absent
    );
}

#[test]
fn declared_half_load_failures_and_absent_optional_half() {
    for failure in [
        "absent",
        "missing",
        "unreadable",
        "manifest",
        "compile",
        "runtime",
    ] {
        let (_dir, loader) = fixture();
        let dir = package(&loader, "a", None, None);
        if failure != "absent" {
            std::fs::create_dir_all(dir.join("tui")).unwrap();
        }
        match failure {
            "unreadable" => std::fs::create_dir(dir.join("tui/init.lua")).unwrap(),
            "manifest" => std::fs::write(dir.join("extension.json"), "{").unwrap(),
            "compile" => std::fs::write(dir.join("tui/init.lua"), "this is not lua").unwrap(),
            "runtime" => std::fs::write(dir.join("tui/init.lua"), "error('init')").unwrap(),
            _ => {}
        }
        let (renderer, notices) = loader.load();
        assert_eq!(
            renderer.fills_for(&ctx(None), "ledger_row"),
            SlotSelection::Absent
        );
        // `docs/tui.md`, "Notices": an event notice reports its failure once.
        assert_eq!(notices.len(), usize::from(failure != "absent"), "{failure}");
        if failure != "absent" {
            assert_eq!(notices[0].0, "extension_failed");
        }
    }
}

#[cfg(unix)]
#[test]
fn entrypoint_symlink_cannot_execute_outside_package() {
    let (dir, loader) = fixture();
    let package = package(&loader, "a", None, None);
    std::fs::create_dir(package.join("tui")).unwrap();
    let outside = dir.path().join("outside.lua");
    std::fs::write(&outside, SCRIPT).unwrap();
    std::os::unix::fs::symlink(outside, package.join("tui/init.lua")).unwrap();
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "Notices": an event notice reports its failure once.
    assert_eq!(notices.len(), 1);
    assert_eq!(notices[0].0, "extension_failed");
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Absent
    );
}

fn render_slot(
    renderer: &dyn Renderer,
    ctx: &SessionCtx,
    slot: &str,
    input: &Input<'_>,
) -> Decision {
    renderer.render(ctx, slot, input, 80, &|_, _| vec![])
}

fn prompt_input<'a>(text: &'a str, images: Vec<tui::ext::PromptImage<'a>>) -> Input<'a> {
    Input::Prompt(tui::ext::Prompt {
        text,
        images,
        flat: false,
    })
}

/// The 4a tables reach Lua with the doc's keys: a prompt renderer reads
/// the text, the first image's path and the flat flag.
#[test]
fn a_prompt_renderer_reads_the_docs_keys() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('prompt',{timeout=100,render=function(input) return {{{text=input.text .. '|' .. input.images[1].path .. '|' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let input = prompt_input(
        "go",
        vec![tui::ext::PromptImage {
            path: "a.png",
            width: 10,
            height: 8,
        }],
    );
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "prompt", &input) else {
        panic!("a prompt draws")
    };
    assert_eq!(lines[0][0].text, "go|a.png|false");
}

#[test]
fn the_prompt_table_holds_text_images_and_flat() {
    let input = prompt_input(
        "go",
        vec![tui::ext::PromptImage {
            path: "a.png",
            width: 10,
            height: 8,
        }],
    );
    assert_eq!(
        input_value(&input),
        json!({"text": "go", "images": [{"path": "a.png", "width": 10, "height": 8}], "flat": false}),
    );
    // No image carries the log's type: the one-line rows never read it.
    let table = input_value(&input);
    assert!(table.get("mime_type").is_none());
    for image in table["images"].as_array().expect("images") {
        // (`docs/tui.md`, "The slots", `prompt`: each image carries `path`, `width` and `height`.)
        let mut keys = image
            .as_object()
            .expect("object")
            .keys()
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(keys, ["height", "path", "width"]);
        assert!(image.get("mime_type").is_none());
    }
}

#[test]
fn the_reply_table_holds_text_and_flat() {
    let input = Input::Reply(tui::ext::ReplyText {
        text: "ok",
        flat: true,
    });
    assert_eq!(input_value(&input), json!({"text": "ok", "flat": true}));
}

#[test]
fn the_thinking_line_table_holds_when_and_open() {
    for ended in [None, Some(2)] {
        let input = Input::ThinkingLine(tui::ext::ThinkingLine {
            text: "plan",
            started: 1,
            ended,
            open: true,
            flat: false,
        });
        assert_eq!(
            input_value(&input),
            json!({"text": "plan", "started": 1, "ended": ended, "open": true, "flat": false}),
        );
    }
}

/// A card input holding one reply entry and running totals.
fn card() -> tui::ext::TurnCard<'static> {
    tui::ext::TurnCard {
        prompts: vec![tui::ext::CardPrompt {
            text: "go",
            images: vec![tui::ext::PromptImage {
                path: "a.png",
                width: 10,
                height: 8,
            }],
        }],
        entries: vec![tui::ext::TurnEntry::Reply { text: "ok" }],
        started: 1,
        calls: 2,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 3,
                cache_read: 4,
                cache_write: [("ephemeral".to_owned(), 5)].into_iter().collect(),
                output: 6,
            },
            cost: Some(0.5),
            subscription_cost: 1.5,
        },
        state: TurnCardState::Ended(tui::ext::TurnEnded::Failed {
            ended_ts: 7,
            error: Some(tui::ext::TurnError {
                code: contract::ErrorCode::IoFailed,
                message: "boom",
            }),
        }),
        flat: false,
    }
}

#[test]
fn the_turn_card_table_matches_the_doc() {
    let table = input_value(&Input::TurnCard(card()));
    assert_eq!(
        table,
        json!({
            "prompts": [{"text": "go", "images": [{"path": "a.png", "width": 10, "height": 8}]}],
            "entries": [{"kind": "reply", "text": "ok"}],
            "started": 1,
            "calls": 2,
            "usage": {"tokens": {"input": 3, "cache_read": 4, "cache_write": {"ephemeral": 5}, "output": 6}, "cost": 0.5, "subscription_cost": 1.5},
            "ended": {"outcome": "failed", "ended_ts": 7, "error": {"code": "io_failed", "message": "boom"}},
            "running": false,
            "flat": false,
        }),
    );
}

#[test]
fn the_turn_card_entries_groups_and_ending_follow_the_doc() {
    use tui::ext::{TurnAnswers, TurnAside, TurnBand, TurnBandState, TurnEntry};
    let entries = vec![
        TurnEntry::Reply { text: "ok" },
        TurnEntry::Steer {
            text: "wait",
            images: vec![],
            ts: 1,
        },
        TurnEntry::Aside(TurnAside::Warning { message: "down" }),
        TurnEntry::Aside(TurnAside::Orphans {
            jobs: vec![tui::ext::TurnOrphan {
                name: "job",
                message: "left",
            }],
            open: true,
        }),
        TurnEntry::Band(TurnBand {
            trigger: "automatic",
            ts: 2,
            state: TurnBandState::Unchanged { cancelled: true },
        }),
        TurnEntry::Answers(TurnAnswers::Declined),
    ];
    let table = input_value(&Input::TurnCard(tui::ext::TurnCard {
        prompts: vec![],
        entries,
        started: 0,
        calls: 0,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: Default::default(),
                output: 0,
            },
            cost: None,
            subscription_cost: 0.0,
        },
        state: TurnCardState::Running,
        flat: true,
    }));
    let entries = table["entries"].as_array().expect("entries");
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["kind"].as_str().expect("kind"))
            .collect::<Vec<_>>(),
        ["reply", "steer", "aside", "aside", "band", "answers"],
    );
    assert_eq!(
        entries[1],
        json!({"kind": "steer", "text": "wait", "images": [], "ts": 1}),
    );
    assert_eq!(
        entries[2],
        json!({"kind": "aside", "aside": {"kind": "warning", "message": "down"}}),
    );
    assert_eq!(
        entries[3],
        json!({"kind": "aside", "aside": {"kind": "orphans", "jobs": [{"name": "job", "message": "left"}], "open": true}}),
    );
    assert_eq!(
        entries[4],
        json!({"kind": "band", "trigger": "automatic", "ts": 2, "state": {"kind": "unchanged", "cancelled": true}}),
    );
    assert_eq!(
        entries[5],
        json!({"kind": "answers", "outcome": "declined", "parts": [], "note": null, "ts": null}),
    );
    assert_eq!(table["ended"], Value::Null);
    assert_eq!(table["running"], true);
}

#[test]
fn the_turn_card_group_entry_lists_sections_streaming_and_failed() {
    use tui::ext::{
        CallState, TurnEntry, TurnFailed, TurnGroup, TurnSection, TurnStreaming, TurnThought,
    };
    let table = input_value(&Input::TurnCard(tui::ext::TurnCard {
        prompts: vec![],
        entries: vec![TurnEntry::Group(TurnGroup {
            first: 1,
            last: 2,
            state: TurnGroupState::Running,
            open: false,
            sections: vec![TurnSection {
                step: 3,
                thoughts: vec![TurnThought {
                    text: "plan",
                    started: 4,
                    ended: None,
                    open: false,
                }],
                calls: vec![tui::ext::TurnCall {
                    changed_by: None,
                    name: "read",
                    arguments: &json!({"path": "a.rs"}),
                    state: CallState::Running,
                    answer: None,
                    recipient: None,
                    open: true,
                    asking: false,
                }],
                failed: vec![TurnFailed {
                    code: "rate_limited",
                    attempt: 1,
                }],
            }],
            streaming: vec![TurnStreaming {
                message: "m",
                index: 0,
                name: Some("shell"),
                text: "arg",
            }],
        })],
        started: 0,
        calls: 1,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: Default::default(),
                output: 0,
            },
            cost: None,
            subscription_cost: 0.0,
        },
        state: TurnCardState::Running,
        flat: false,
    }));
    let entries = table["entries"].as_array().expect("entries");
    // (`docs/tui.md`, "The slots", `turn_card`: the card's items in order, each with its `kind`.)
    assert_eq!(entries.len(), 1);
    assert_eq!(
        entries[0],
        json!({
            "kind": "group",
            "first": 1,
            "last": 2,
            "running": true,
            "open": false,
            "cut": false,
            "sections": [{
                "step": 3,
                "thoughts": [{"text": "plan", "started": 4, "ended": null, "open": false}],
                "calls": [{
                    "name": "read",
                    "arguments": {"path": "a.rs"},
                    "status": "running",
                    "exit": null,
                    "duration_ms": null,
                    "lines": 0,
                    "changes": [],
                    "error": null,
                    "output": "done",
                    "headline": "",
                    "content": "",
                    "answer": null,
                    "images": [],
                    "open": true,
                    "asking": false,
                }],
                "failed": [{"code": "rate_limited", "attempt": 1}],
            }],
            "streaming": [{"message": "m", "index": 0, "name": "shell", "text": "arg"}],
        }),
    );
}

/// The 4b tables reach Lua with the doc's keys: a steer renderer reads
/// the text, the first image's path and the landing time, never the
/// log's type.
#[test]
fn the_steer_table_holds_text_images_ts_and_flat() {
    let input = Input::Steer(tui::ext::Steer {
        text: "wait",
        images: vec![tui::ext::PromptImage {
            path: "a.png",
            width: 10,
            height: 8,
        }],
        ts: 1,
        flat: false,
    });
    assert_eq!(
        input_value(&input),
        json!({"text": "wait", "images": [{"path": "a.png", "width": 10, "height": 8}], "ts": 1, "flat": false}),
    );
    let table = input_value(&input);
    assert!(table.get("mime_type").is_none());
    for image in table["images"].as_array().expect("images") {
        assert!(image.get("mime_type").is_none());
    }
}

#[test]
fn the_answers_table_holds_outcome_parts_note_and_ts() {
    let given = Input::Answers(tui::ext::Answers {
        answers: tui::ext::TurnAnswers::Given {
            parts: vec![tui::ext::TurnAnswerPart {
                header: "Base",
                disposition: AnswerDisposition::Answered { text: "main" },
            }],
            note: Some("go"),
            ts: 1,
        },
        flat: false,
    });
    assert_eq!(
        input_value(&given),
        json!({"outcome": "given", "parts": [{"header": "Base", "text": "main", "skipped": false}], "note": "go", "ts": 1, "flat": false}),
    );
    let declined = Input::Answers(tui::ext::Answers {
        answers: tui::ext::TurnAnswers::Declined,
        flat: false,
    });
    assert_eq!(
        input_value(&declined),
        json!({"outcome": "declined", "parts": [], "note": null, "ts": null, "flat": false}),
    );
}

/// A skip projects the literal text the built-in row drew, and an
/// answered text that happens to read "skipped" stays an answer.
#[test]
fn skipped_answers_project_the_literal_text() {
    let skipped = Input::Answers(tui::ext::Answers {
        answers: tui::ext::TurnAnswers::Given {
            parts: vec![tui::ext::TurnAnswerPart {
                header: "Base",
                disposition: AnswerDisposition::Skipped,
            }],
            note: None,
            ts: 1,
        },
        flat: false,
    });
    assert_eq!(
        input_value(&skipped),
        json!({"outcome": "given", "parts": [{"header": "Base", "text": "skipped", "skipped": true}], "note": null, "ts": 1, "flat": false}),
    );
    let answered = Input::Answers(tui::ext::Answers {
        answers: tui::ext::TurnAnswers::Given {
            parts: vec![tui::ext::TurnAnswerPart {
                header: "Base",
                disposition: AnswerDisposition::Answered { text: "skipped" },
            }],
            note: None,
            ts: 1,
        },
        flat: false,
    });
    assert_eq!(
        input_value(&answered),
        json!({"outcome": "given", "parts": [{"header": "Base", "text": "skipped", "skipped": false}], "note": null, "ts": 1, "flat": false}),
    );
}

/// A ledger row's `recipient` rides its input only when the terminal
/// held one: an optional key is absent, never `null`.
#[test]
fn a_ledger_row_input_holds_recipient_only_when_held() {
    let args = json!({"id": "j_abc", "message": "hi"});
    let table = |recipient| {
        input_value(&Input::LedgerRow(tui::ext::LedgerRow {
            changed_by: None,
            name: "delegate_message",
            arguments: &args,
            state: CallState::Pending,
            answer: None,
            recipient,
            flat: false,
        }))
    };
    assert_eq!(table(Some("Fix the parser"))["recipient"], "Fix the parser");
    let absent = table(None);
    assert!(
        !absent
            .as_object()
            .expect("a table")
            .contains_key("recipient")
    );
}

/// Every call state projects its documented Lua shape: no-payload
/// states carry the current defaults, terminal states carry their
/// result, a failure carries its split code and message, and a denial
/// carries its reason as the headline.
#[test]
fn every_call_state_projects_its_documented_shape() {
    use tui::ext::{CallState, LedgerResult, RowError, TurnCallResult};
    fn ledger(state: CallState<'static, LedgerResult<'static>, ()>) -> serde_json::Value {
        let args = json!({});
        input_value(&Input::LedgerRow(tui::ext::LedgerRow {
            changed_by: None,
            name: "shell",
            arguments: &args,
            state,
            answer: None,
            recipient: None,
            flat: false,
        }))
    }
    fn terminal() -> LedgerResult<'static> {
        LedgerResult {
            exit: None,
            duration_ms: Some(2),
            lines: 1,
            changes: &[],
            output: "first",
        }
    }
    // Pending, running and unknown carry no result: the projection
    // keeps the current defaults.
    for (state, status) in [
        (CallState::Pending, "pending"),
        (CallState::Running, "running"),
        (CallState::Unknown, "unknown"),
    ] {
        let table = ledger(state);
        assert_eq!(table["status"], status);
        assert_eq!(table["exit"], serde_json::Value::Null);
        assert_eq!(table["duration_ms"], serde_json::Value::Null);
        assert_eq!(table["lines"], 0);
        assert_eq!(table["changes"], json!([]));
        assert_eq!(table["error"], serde_json::Value::Null);
        assert_eq!(table["output"], "done");
    }
    // A terminal call may lack its exit: the absent data stays null.
    let table = ledger(CallState::Completed(terminal()));
    assert_eq!(table["status"], "completed");
    assert_eq!(table["exit"], serde_json::Value::Null);
    assert_eq!(table["duration_ms"], 2);
    assert_eq!(table["output"], "first");
    let table = ledger(CallState::Cancelled(terminal()));
    assert_eq!(table["status"], "cancelled");
    // Both error fields empty gives an empty headline; an empty code
    // gives the message; otherwise it is "code: message".
    for (code, message, headline) in [
        ("", "", ""),
        ("", "bad key", "bad key"),
        ("io_failed", "bad key", "io_failed: bad key"),
    ] {
        let table = ledger(CallState::Failed {
            result: terminal(),
            error: RowError { code, message },
        });
        assert_eq!(table["status"], "failed");
        assert_eq!(
            table["error"],
            json!({"code": code, "message": message}),
            "code {code:?} message {message:?}"
        );
        let call = tui::ext::TurnCall {
            changed_by: None,
            name: "shell",
            arguments: &json!({}),
            state: CallState::Failed {
                result: TurnCallResult {
                    exit: None,
                    duration_ms: Some(2),
                    lines: 1,
                    changes: &[],
                    output: "first",
                    content: "full",
                    images: Vec::new(),
                },
                error: RowError { code, message },
            },
            answer: None,
            recipient: None,
            open: false,
            asking: false,
        };
        let table = input_value(&Input::TurnCard(tui::ext::TurnCard {
            prompts: Vec::new(),
            entries: vec![tui::ext::TurnEntry::Group(tui::ext::TurnGroup {
                first: 1,
                last: 2,
                state: TurnGroupState::Finished,
                open: false,
                sections: vec![tui::ext::TurnSection {
                    step: 1,
                    thoughts: Vec::new(),
                    calls: vec![call],
                    failed: Vec::new(),
                }],
                streaming: Vec::new(),
            })],
            started: 0,
            calls: 0,
            usage: contract::shapes::Usage {
                tokens: contract::shapes::Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: Default::default(),
                    output: 0,
                },
                cost: None,
                subscription_cost: 0.0,
            },
            state: TurnCardState::Running,
            flat: false,
        }));
        let shown = &table["entries"][0]["sections"][0]["calls"][0];
        assert_eq!(
            shown["headline"], headline,
            "code {code:?} message {message:?}"
        );
        assert_eq!(shown["content"], "full");
    }
    // A denial carries its reason as the headline and no error.
    let table = ledger(CallState::Denied {
        result: terminal(),
        detail: (),
    });
    assert_eq!(table["status"], "denied");
    assert_eq!(table["error"], serde_json::Value::Null);
    let denied = tui::ext::TurnCall {
        changed_by: None,
        name: "shell",
        arguments: &json!({}),
        state: CallState::Denied {
            result: TurnCallResult {
                exit: None,
                duration_ms: None,
                lines: 0,
                changes: &[],
                output: "done",
                content: "",
                images: Vec::new(),
            },
            detail: "not allowed",
        },
        answer: None,
        recipient: None,
        open: false,
        asking: false,
    };
    assert_eq!(denied.headline(), "not allowed");
}

/// A card call's `recipient` rides its input, in a card's group entry and
/// in a group line, only when the terminal held one: absent, never `null`.
#[test]
fn a_card_call_input_holds_recipient_only_when_held() {
    let args = json!({"id": "j_abc", "message": "hi"});
    let call = |recipient| tui::ext::TurnCall {
        changed_by: None,
        name: "delegate_message",
        arguments: &args,
        state: CallState::Pending,
        answer: None,
        recipient,
        open: false,
        asking: false,
    };
    let line = |recipient| {
        input_value(&Input::GroupLine(tui::ext::GroupLine {
            running: false,
            calls: vec![call(recipient)],
            streaming: Vec::new(),
            thoughts: Vec::new(),
            failed: Vec::new(),
            first: 1,
            last: 2,
            open: false,
            flat: false,
        }))["calls"][0]
            .take()
    };
    assert_eq!(line(Some("Fix the parser"))["recipient"], "Fix the parser");
    assert!(
        !line(None)
            .as_object()
            .expect("a table")
            .contains_key("recipient")
    );
    let card = |recipient| {
        input_value(&Input::TurnCard(tui::ext::TurnCard {
            prompts: Vec::new(),
            entries: vec![tui::ext::TurnEntry::Group(tui::ext::TurnGroup {
                first: 1,
                last: 2,
                state: TurnGroupState::Finished,
                open: false,
                sections: vec![tui::ext::TurnSection {
                    step: 1,
                    thoughts: Vec::new(),
                    calls: vec![call(recipient)],
                    failed: Vec::new(),
                }],
                streaming: Vec::new(),
            })],
            started: 0,
            calls: 0,
            usage: contract::shapes::Usage {
                tokens: contract::shapes::Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: Default::default(),
                    output: 0,
                },
                cost: None,
                subscription_cost: 0.0,
            },
            state: TurnCardState::Running,
            flat: false,
        }))["entries"][0]["sections"][0]["calls"][0]
            .take()
    };
    assert_eq!(card(Some("Fix the parser"))["recipient"], "Fix the parser");
    assert!(
        !card(None)
            .as_object()
            .expect("a table")
            .contains_key("recipient")
    );
}

/// A running card and an ended card project the documented `running`
/// and `ended` keys, and each group lifecycle projects its own pair.
#[test]
fn card_and_group_states_project_their_documented_keys() {
    use tui::ext::{TurnCardState, TurnEnded};
    let ended = |state| {
        input_value(&Input::TurnCard(tui::ext::TurnCard {
            prompts: Vec::new(),
            entries: Vec::new(),
            started: 0,
            calls: 0,
            usage: contract::shapes::Usage {
                tokens: contract::shapes::Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: Default::default(),
                    output: 0,
                },
                cost: None,
                subscription_cost: 0.0,
            },
            state,
            flat: false,
        }))
    };
    let table = ended(TurnCardState::Running);
    assert_eq!(table["running"], true);
    assert_eq!(table["ended"], serde_json::Value::Null);
    let table = ended(TurnCardState::Ended(TurnEnded::Completed { ended_ts: 7 }));
    assert_eq!(table["running"], false);
    assert_eq!(
        table["ended"],
        json!({"outcome": "completed", "ended_ts": 7, "error": null}),
    );
    let card = |state| {
        input_value(&Input::TurnCard(tui::ext::TurnCard {
            prompts: Vec::new(),
            entries: vec![tui::ext::TurnEntry::Group(tui::ext::TurnGroup {
                first: 1,
                last: 2,
                state,
                open: false,
                sections: Vec::new(),
                streaming: Vec::new(),
            })],
            started: 0,
            calls: 0,
            usage: contract::shapes::Usage {
                tokens: contract::shapes::Tokens {
                    input: 0,
                    cache_read: 0,
                    cache_write: Default::default(),
                    output: 0,
                },
                cost: None,
                subscription_cost: 0.0,
            },
            state: TurnCardState::Running,
            flat: false,
        }))["entries"][0]
            .take()
    };
    let group = |state| card(state);
    assert_eq!(group(TurnGroupState::Running)["running"], true);
    assert_eq!(group(TurnGroupState::Running)["cut"], false);
    assert_eq!(group(TurnGroupState::Finished)["running"], false);
    assert_eq!(group(TurnGroupState::Finished)["cut"], false);
    assert_eq!(group(TurnGroupState::Cut)["running"], false);
    assert_eq!(group(TurnGroupState::Cut)["cut"], true);
}

#[test]
fn the_group_line_table_holds_running_and_aggregates() {
    let input = Input::GroupLine(tui::ext::GroupLine {
        running: true,
        calls: Vec::new(),
        streaming: Vec::new(),
        thoughts: Vec::new(),
        failed: Vec::new(),
        first: 1,
        last: 2,
        open: false,
        flat: false,
    });
    assert_eq!(
        input_value(&input),
        json!({"running": true, "calls": [], "streaming": [], "thoughts": [], "failed": [], "first": 1, "last": 2, "open": false, "flat": false}),
    );
}

#[test]
fn the_compaction_band_table_holds_trigger_ts_state_and_sizes() {
    use tui::ext::{CompactionBand, TurnBandState, TurnSizes};
    let band = |state: TurnBandState| {
        Input::CompactionBand(CompactionBand {
            trigger: "the model compacted",
            ts: 1,
            state,
            flat: false,
        })
    };
    assert_eq!(
        input_value(&band(TurnBandState::Writing)),
        json!({"trigger": "the model compacted", "ts": 1, "state": {"kind": "writing"}, "flat": false}),
    );
    assert_eq!(
        input_value(&band(TurnBandState::Done(TurnSizes {
            before: 1,
            after: Some(2),
        }))),
        json!({"trigger": "the model compacted", "ts": 1, "state": {"kind": "done", "before": 1, "after": 2}, "flat": false}),
    );
    assert_eq!(
        input_value(&band(TurnBandState::Unchanged { cancelled: true })),
        json!({"trigger": "the model compacted", "ts": 1, "state": {"kind": "unchanged", "cancelled": true}, "flat": false}),
    );
    assert_eq!(
        input_value(&band(TurnBandState::Done(TurnSizes {
            before: 1,
            after: None,
        }))),
        json!({"trigger": "the model compacted", "ts": 1, "state": {"kind": "done", "before": 1, "after": null}, "flat": false}),
    );
    // The band row reads no note and no open flag.
    let table = input_value(&band(TurnBandState::Writing));
    assert!(table.get("open").is_none());
    assert!(table.get("note").is_none());
}

#[test]
fn the_error_line_table_holds_code_message_and_provider() {
    let table = {
        let provider = contract::shapes::ProviderFailure {
            name: "fake".to_owned(),
            status: Some(401),
            message: "bad key".to_owned(),
        };
        let failed = Input::ErrorLine(tui::ext::ErrorLine {
            code: contract::ErrorCode::AuthenticationFailed,
            message: "sign in",
            provider: Some(&provider),
            flat: false,
        });
        input_value(&failed)
    };
    assert_eq!(
        table,
        json!({"code": "authentication_failed", "message": "sign in", "provider": {"name": "fake", "status": 401, "message": "bad key"}, "flat": false}),
    );
    let plain = Input::ErrorLine(tui::ext::ErrorLine {
        code: contract::ErrorCode::IoFailed,
        message: "read failed",
        provider: None,
        flat: false,
    });
    assert_eq!(
        input_value(&plain),
        json!({"code": "io_failed", "message": "read failed", "provider": null, "flat": false}),
    );
}

/// An error line input for the sessionless adapter tests.
fn failed_input() -> Input<'static> {
    Input::ErrorLine(tui::ext::ErrorLine {
        code: contract::ErrorCode::IoFailed,
        message: "read failed",
        provider: None,
        flat: false,
    })
}

#[test]
fn a_sessionless_adapter_sends_no_session_id_key() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('error_line',{timeout=100,render=function(input) if input.session_id == nil then return {{{text='none'}}} else return {{{text=input.session_id}}} end end})",
        ),
    );
    let (renderer, _) = loader.load();
    // Home binds no session: the client-only renderer draws and Lua
    // reads nil, never a reused, empty or synthetic id.
    let ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx, "error_line", &failed_input())
    else {
        panic!("a client-only renderer draws sessionless")
    };
    assert_eq!(lines[0][0].text, "none");
}

/// Renders frame `frame` at wall time `now` of the `ledger_row` slot
/// through the animated path, with an empty built-in fallback.
/// The frame wall time the animated calls send: a fixed Unix
/// millisecond, so the tests pin the value Lua reads.
const NOW: u64 = 1_720_000_000_000;

fn render_frame(
    renderer: &dyn Renderer,
    ctx: &SessionCtx,
    frame: u64,
    now: u64,
) -> (Decision, bool) {
    let args = json!({});
    let row = tui::ext::LedgerRow {
        changed_by: None,
        name: "shell",
        arguments: &args,
        state: CallState::Completed(LedgerResult {
            exit: Some(0),
            duration_ms: Some(1),
            lines: 1,
            changes: &[],
            output: "",
        }),
        answer: None,
        recipient: None,
        flat: false,
    };
    renderer.render_animated(
        ctx,
        "ledger_row",
        &Input::LedgerRow(row),
        80,
        frame,
        now,
        &|_, _| vec![],
    )
}

#[test]
fn registration_clamps_the_animation_interval_to_the_tick_floor() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "clamped",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=80},render=function() return {{{text='tick'}}} end})",
        ),
    );
    package(
        &loader,
        "raw",
        None,
        Some(
            "fiber.slot('group_line',{timeout=100,animate={interval_ms=500},render=function() return {{{text='tick'}}} end})",
        ),
    );
    package(
        &loader,
        "still",
        None,
        Some(
            "fiber.slot('prompt',{timeout=100,render=function(input) return {{{text=input.text}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    // Below the floor stores the floor; at or above stores raw; absent
    // stores none. The seam clamps defensively again at its dues.
    assert_eq!(
        renderer.animate_interval(&ctx(None), "ledger_row"),
        Some(std::time::Duration::from_millis(120))
    );
    assert_eq!(
        renderer.animate_interval(&ctx(None), "group_line"),
        Some(std::time::Duration::from_millis(500))
    );
    assert_eq!(renderer.animate_interval(&ctx(None), "prompt"), None);
}

#[test]
fn animated_calls_pass_frame_width_and_input_through() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=500},render=function(input,width) return {{{text=input.frame .. ':' .. width .. ':' .. input.session_id}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    for frame in [0, 7] {
        let (decision, continues) = render_frame(&*renderer, &ctx(None), frame, NOW);
        let Decision::Draw { lines, .. } = decision else {
            panic!("frame {frame} draws")
        };
        assert_eq!(lines[0][0].text, format!("{frame}:80:s"));
        assert!(continues, "a plain list continues");
    }
}

#[test]
fn animated_returns_map_continue_and_stop() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=500},render=function(input) if input.frame == 0 then return {lines={{{text='first'}}},animate=false} end return {lines={{{text='next'}}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    // `{ lines, animate = false }` draws once, then stops until its
    // input changes; `{ lines }` continues.
    let (stopped, continues) = render_frame(&*renderer, &ctx(None), 0, NOW);
    let Decision::Draw { lines, .. } = stopped else {
        panic!("the stopping frame draws")
    };
    assert_eq!(lines[0][0].text, "first");
    assert!(!continues);
    let (kept, continues) = render_frame(&*renderer, &ctx(None), 1, NOW);
    let Decision::Draw { lines, .. } = kept else {
        panic!("the continuing frame draws")
    };
    assert_eq!(lines[0][0].text, "next");
    assert!(continues);
}

#[test]
fn animated_wrong_shapes_fail_like_still_calls() {
    for (name, returned) in [
        ("truthy", "{lines={{{text='tick'}}},animate=true}"),
        ("extra", "{lines={{{text='tick'}}},extra=1}"),
        ("missing", "{animate=false}"),
    ] {
        let (_dir, loader) = fixture();
        package(
            &loader,
            "a",
            None,
            Some(&format!(
                "fiber.slot('ledger_row',{{timeout=100,animate={{interval_ms=500}},render=function() return {returned} end}})"
            )),
        );
        let (renderer, notices) = loader.load();
        assert!(notices.is_empty());
        // Each wrong keyed shape fails exactly as a still wrong shape
        // does, and stops: the VM refuses the call, never the draw.
        let (decision, continues) = render_frame(&*renderer, &ctx(None), 3, NOW);
        let Decision::Fail(failure) = decision else {
            panic!("{name} fails")
        };
        assert_eq!(failure.kind, FailureKind::HookFailed, "{name}");
        assert_eq!(failure.extension, "a");
        assert!(!continues, "{name} stops");
    }
}

#[test]
fn animated_deadline_abandons_the_unresponsive_worker() {
    // The animated path uses the same terminal deadline as a still call:
    // when the worker misses it, the built-in draws and the extension is
    // switched off until rebuild.
    let dir = fakes::TempDir::new("fiber-tui-animated-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let origin = FakeClock::new().now();
    let clock = std::sync::Arc::new(FrozenWorkerDeadlineClock::new(
        origin,
        std::time::Duration::from_millis(200),
    ));
    let loader = Loader::new(sources, clock);
    package(
        &loader,
        "slow",
        None,
        Some(concat!(
            "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=500},render=function() ",
            "builtin(); ",
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); ",
            "return {{{text='late'}}} end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let args = json!({});
    let row = tui::ext::LedgerRow {
        changed_by: None,
        name: "shell",
        arguments: &args,
        state: CallState::Completed(LedgerResult {
            exit: Some(0),
            duration_ms: Some(1),
            lines: 1,
            changes: &[],
            output: "",
        }),
        answer: None,
        recipient: None,
        flat: false,
    };
    let input = Input::LedgerRow(row);
    // The terminal-side clock is past the deadline while the worker remains
    // frozen in the C-bound match, so it cannot answer before abandonment.
    let over = |_: &Input<'_>, _: u16| Vec::new();
    let (decision, continues) =
        renderer.render_animated(&ctx(None), "ledger_row", &input, 80, 0, NOW, &over);
    assert!(matches!(decision, Decision::NotForSession { .. }));
    assert!(!continues);
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_abandoned");
    // Switched off until rebuild: a later frame never reaches it.
    assert_eq!(
        renderer.fills_for(&ctx(None), "ledger_row"),
        SlotSelection::Absent
    );
    assert!(!renderer.fills("ledger_row"));
    let (decision, _) =
        renderer.render_animated(&ctx(None), "ledger_row", &input, 80, 1, NOW, &over);
    assert!(matches!(decision, Decision::NotForSession { .. }));
}

#[test]
fn a_sessionless_range_bound_renderer_stays_inert_without_notice() {
    let (_dir, loader) = fixture();
    package(&loader, "a", Some(json!({"min": "v1.0.0"})), Some(SCRIPT));
    let (renderer, _) = loader.load();
    // No session half has been seen on home: the contender stays inert
    // without an incompatibility notice.
    let ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    assert_eq!(
        renderer.fills_for(&ctx, "ledger_row"),
        SlotSelection::Absent
    );
    // (`docs/tui.md`, "How a TUI extension runs": a range-bound client half stays inert without notice until the session's first `extensions_loaded`.)
    assert!(renderer.take_pending().is_empty());
}

/// A loader whose `keys` holds `entries`: the person's live ownership.
fn keyed_loader(entries: &[(&str, Value)]) -> (fakes::TempDir, Loader) {
    let (dir, loader) = fixture();
    let mut keys = serde_json::Map::new();
    for (id, value) in entries {
        keys.insert((*id).to_owned(), value.clone());
    }
    std::fs::write(
        loader.sources.home.join("config.json"),
        json!({"keys": keys}).to_string(),
    )
    .unwrap();
    (dir, loader)
}

/// A loader whose `tui.slots` holds `entries`, keyed as written.
fn slotted_loader(entries: &[(&str, &str)]) -> (fakes::TempDir, Loader) {
    let (dir, loader) = fixture();
    let mut slots = serde_json::Map::new();
    for (slot, winner) in entries {
        slots.insert((*slot).to_owned(), Value::String((*winner).to_owned()));
    }
    std::fs::write(
        loader.sources.home.join("config.json"),
        json!({"tui": {"slots": slots}}).to_string(),
    )
    .unwrap();
    (dir, loader)
}

#[test]
fn malformed_key_registrations_become_extension_failed_load_notices() {
    for (source, field) in [
        (
            "fiber.key(5, { timeout = 100, run = function() end })",
            "key",
        ),
        ("fiber.key('ctrl+o', 'run')", "table"),
        ("fiber.key('ctrl+o', {})", "run"),
        (
            "fiber.key('ctrl+o', { timeout = 100, run = function() end, action = 'send' })",
            "run",
        ),
        ("fiber.key('ctrl+o', { run = function() end })", "timeout"),
        (
            "fiber.key('ctrl+o', { timeout = 0, run = function() end })",
            "timeout",
        ),
        ("fiber.key('ctrl+o', { timeout = 100, run = 'yes' })", "run"),
        (
            "fiber.key('alt+h', { action = 'move_word', variant = 'left', timeout = 100 })",
            "timeout",
        ),
        (
            "fiber.key('ctrl+o', { timeout = 100, run = function() end, variant = 'left' })",
            "variant",
        ),
        ("fiber.key('ctrl+o', { action = 5 })", "action"),
        (
            "fiber.key('ctrl+o', { action = 'no_such_action' })",
            "no_such_action",
        ),
        (
            "fiber.key('ctrl+q', { action = 'clear_then_quit' })",
            "clear_then_quit",
        ),
        ("fiber.key('alt+h', { action = 'move_word' })", "variant"),
        (
            "fiber.key('alt+h', { action = 'move_word', variant = 'up' })",
            "up",
        ),
        ("fiber.key('ctrl+c', { action = 'send' })", "ctrl+c"),
        ("fiber.key('bogus', { action = 'send' })", "bogus"),
        (
            "fiber.key('ctrl+q', { timeout = 100, run = function() end })\n\
             fiber.key('ctrl+q', { timeout = 100, run = function() end })",
            "twice",
        ),
    ] {
        let (_dir, loader) = fixture();
        package(&loader, "a", None, Some(source));
        let (renderer, notices) = loader.load();
        // `docs/extensions.md`, "Whole-screen keys": any other shape records one rejection, reported as one load notice.
        assert_eq!(notices.len(), 1, "{source}: {notices:?}");
        assert_eq!(notices[0].0, "extension_failed", "{source}: {notices:?}");
        assert!(
            notices[0].1.contains("extension a"),
            "{source}: {notices:?}"
        );
        assert!(notices[0].1.contains(field), "{source}: {notices:?}");
        // The duplicate keeps its first registration; every other shape
        // holds no binding.
        let drawn = (field == "twice").then_some("key:ctrl+q");
        for slot in ["key:ctrl+o", "key:ctrl+q", "key:alt+h"] {
            if Some(slot) == drawn {
                assert_eq!(
                    renderer.fills_for(&ctx(None), slot),
                    SlotSelection::Draw {
                        extension: "a".into()
                    },
                    "{source}"
                );
            } else {
                assert_eq!(
                    renderer.fills_for(&ctx(None), slot),
                    SlotSelection::Absent,
                    "{source}"
                );
            }
        }
        assert!(renderer.take_pending().is_empty(), "{source}");
    }
}

#[test]
fn a_builtin_view_on_key_is_one_named_notice_and_keeps_the_slot() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('view:settings', { timeout = 100, \
             render = function() return {} end, \
             on_key = { timeout = 100, run = function() return true end } })",
        ),
    );

    let (renderer, notices) = loader.load();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed", "{notices:?}");
    assert!(notices[0].1.contains("extension a"), "{notices:?}");
    assert!(notices[0].1.contains("view:settings"), "{notices:?}");
    assert!(notices[0].1.contains("on_key"), "{notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "view:settings"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
}

#[test]
fn a_canonical_duplicate_keeps_the_first_registration() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.key('ctrl+o', { action = 'send' })\n\
             fiber.key('control+o', { action = 'go_home' })",
        ),
    );
    let (renderer, notices) = loader.load();
    // `docs/extensions.md`, "Whole-screen keys" and `docs/tui.md`, "When two extensions want one slot": the first registration wins; a later one is skipped with one notice.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    assert!(notices[0].1.contains("twice"), "{notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    // The first registration's raw spelling and action win.
    assert_eq!(
        renderer.key_action(&ctx(None), "ctrl+o", false),
        Some(("send".to_owned(), None))
    );
}

#[test]
fn a_person_owned_binding_stays_dormant_with_one_notice() {
    let (_dir, loader) = keyed_loader(&[("send", json!("ctrl+q"))]);
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+q', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": a person-bound key stays theirs, with one notice naming the extension.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    assert!(notices[0].1.contains("extension a"), "{notices:?}");
    // Dormant but retained: selection still names the contender, while
    // dispatch with a live person binding stays silent and skips it.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+q"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    assert_eq!(renderer.key_action(&ctx(None), "ctrl+q", true), None);
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+q", true),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

/// A slot named `slot` whose click handler is `body`, so adapter tests
/// draw no fixture beyond the click seam.
fn clickable(slot: &str, body: &str) -> String {
    format!(
        "fiber.slot('{slot}', {{ timeout = 100, render = function() return {{}} end, \
         on_click = {{ timeout = 100, run = function(input) {body} end }} }})"
    )
}

/// An `error_line` slot whose click handler is `body`.
fn clickable_error_line(body: &str) -> String {
    clickable("error_line", body)
}

/// A slot whose focused-key handler is `body`.
fn keyable(slot: &str, body: &str) -> String {
    format!(
        "fiber.slot('{slot}', {{ timeout = 100, render = function() return {{}} end, on_key = {{ timeout = 100, run = function(input) {body} end }} }})"
    )
}

#[test]
fn focused_key_dispatch_forwards_each_input_kind() {
    for (event, field, value, missing) in [
        (
            FocusedInput::Key("ctrl+o"),
            "key",
            "ctrl+o",
            "input.text == nil and input.paste == nil",
        ),
        (
            FocusedInput::Text("typed"),
            "text",
            "typed",
            "input.key == nil and input.paste == nil",
        ),
        (
            FocusedInput::Paste("whole paste"),
            "paste",
            "whole paste",
            "input.key == nil and input.text == nil",
        ),
    ] {
        let (_dir, loader) = fixture();
        package(
            &loader,
            "a",
            None,
            Some(&keyable(
                "input_box",
                &format!(
                    "return input.session_id == 's' and input.{field} == '{value}' and {missing}"
                ),
            )),
        );
        let (renderer, notices) = loader.load();
        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(
            renderer.on_key(&ctx(None), "input_box", event),
            KeyOutcome::Handled,
            "{field}"
        );
        assert!(renderer.take_pending().is_empty());
    }
}

#[test]
fn focused_key_missing_or_incompatible_slot_falls_through() {
    let (_dir, loader) = fixture();
    package(&loader, "empty", None, Some("return {}"));
    package(
        &loader,
        "ranged",
        Some(json!({"min":"v4.0.0"})),
        Some(&keyable("input_box", "return true")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    let event = FocusedInput::Key("esc");
    assert_eq!(
        renderer.on_key(&ctx(None), "missing", event),
        KeyOutcome::NotHandled
    );
    assert_eq!(
        renderer.on_key(&ctx(Some(vec![])), "input_box", event),
        KeyOutcome::NotHandled
    );
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_incompatible");
}

#[test]
fn focused_key_failure_is_not_handled_and_noticed_once() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&keyable("input_box", "error('boom')")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    for _ in 0..2 {
        assert_eq!(
            renderer.on_key(&ctx(None), "input_box", FocusedInput::Text("x")),
            KeyOutcome::NotHandled
        );
    }
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("boom"), "{pending:?}");
}

#[test]
fn focused_key_timeout_switches_off_the_extension() {
    let dir = fakes::TempDir::new("fiber-tui-on-key-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let clock = std::sync::Arc::new(WorkerDeadlineClock::new(FakeClock::new().now()));
    let loader = Loader::new(sources, clock.clone());
    package(
        &loader,
        "slow",
        None,
        Some(&keyable("input_box", "return true")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    clock.advance();
    for _ in 0..2 {
        assert_eq!(
            renderer.on_key(&ctx(None), "input_box", FocusedInput::Key("esc")),
            KeyOutcome::NotHandled
        );
    }
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_failed");
    assert!(pending[0].1.contains("slow"), "{pending:?}");
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn click_dispatch() {
    let (_dir, loader) = keyed_loader(&[("send", json!("ctrl+q"))]);
    package(
        &loader,
        "a",
        None,
        Some(&format!(
            "{}\n fiber.key('ctrl+q', {{ timeout = 100, run = function() return true end }})",
            clickable_error_line("if input.click == 'badge' then return true end return false")
        )),
    );
    let (renderer, notices) = loader.load();
    // The person-owned key binding reports once at load; the click
    // handler registers untouched beside it.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    // A handled id stops dispatch; an unhandled id falls through to the
    // terminal with no notice.
    assert_eq!(
        renderer.on_click(&ctx(None), "error_line", "badge"),
        KeyOutcome::Handled
    );
    assert_eq!(
        renderer.on_click(&ctx(None), "error_line", "other"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
    // A click never consults the person's keys: the dormant binding stays
    // silent and unrun.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+q", true),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn click_error_notice_once() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&clickable("error_line", "error('boom')")),
    );
    // A second slot keeps its own winner, so the wrong shape dispatches
    // too instead of suppressing on a shared slot.
    package(&loader, "b", None, Some(&clickable("home", "return 5")));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    for _ in 0..2 {
        // `docs/tui.md`, "When an extension fails": an erroring or
        // wrong-shaped click handler counts as not having handled it.
        assert_eq!(
            renderer.on_click(&ctx(None), "error_line", "badge"),
            KeyOutcome::NotHandled
        );
        assert_eq!(
            renderer.on_click(&ctx(None), "home", "badge"),
            KeyOutcome::NotHandled
        );
    }
    // One hook_failed notice per extension and slot until /reload
    // (`docs/tui.md`, "When an extension fails": one notice names the extension, the slot
    // and the Lua error, once for each extension and slot until `/reload`; a key or click
    // handler that errors counts as not having handled the input).
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 2, "{pending:?}");
    for notice in &pending {
        assert_eq!(notice.0, "hook_failed");
    }
    assert!(
        pending
            .iter()
            .any(|notice| notice.1.contains("extension a"))
    );
    assert!(
        pending
            .iter()
            .any(|notice| notice.1.contains("extension b"))
    );
    // A hook failure leaves the VM on and deduplicated: a later failing
    // click still falls through with no new notice.
    assert_eq!(
        renderer.on_click(&ctx(None), "error_line", "badge"),
        KeyOutcome::NotHandled
    );
    assert_eq!(
        renderer.on_click(&ctx(None), "home", "badge"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn click_timeout_abandons_worker() {
    let dir = fakes::TempDir::new("fiber-tui-click-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let origin = FakeClock::new().now();
    let clock = std::sync::Arc::new(FrozenWorkerDeadlineClock::new(
        origin,
        std::time::Duration::from_millis(200),
    ));
    let loader = Loader::new(sources, clock);
    package(
        &loader,
        "slow",
        None,
        Some(&clickable_error_line(concat!(
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); return true",
        ))),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // The terminal-side clock is past the deadline while the worker remains
    // frozen in the C-bound match, so it cannot answer before abandonment.
    assert_eq!(
        renderer.on_click(&ctx(None), "error_line", "badge"),
        KeyOutcome::NotHandled
    );
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_abandoned");
    assert!(
        pending[0].1.contains("`click` could not be stopped"),
        "{pending:?}"
    );
    // Off until reload: selection drops the VM, and a later click stays
    // silent with no second notice.
    assert_eq!(
        renderer.fills_for(&ctx(None), "error_line"),
        SlotSelection::Absent
    );
    assert_eq!(
        renderer.on_click(&ctx(None), "error_line", "badge"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn click_inert_and_conflict() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "ranged",
        Some(json!({"min":"v1.0.0"})),
        Some(&clickable_error_line("return true")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // An inert session keeps the built-in: the handler would answer
    // handled, so not-handled proves it never ran.
    assert_eq!(
        renderer.on_click(&ctx(Some(vec![])), "error_line", "badge"),
        KeyOutcome::NotHandled
    );
    assert_eq!(
        renderer.on_click(
            &ctx(Some(vec![("ranged", "v1.0.0")])),
            "error_line",
            "badge"
        ),
        KeyOutcome::Handled
    );
    package(
        &loader,
        "rival",
        None,
        Some(&clickable_error_line("return true")),
    );
    let (renderer, _) = loader.load();
    // Both contend once the ranged half loads: neither handler runs.
    let loaded = ctx(Some(vec![("ranged", "v1.0.0")]));
    for _ in 0..2 {
        // `docs/tui.md`, "When two extensions want one slot": two
        // extensions drawing one slot suppress, and neither handler runs.
        assert_eq!(
            renderer.on_click(&loaded, "error_line", "badge"),
            KeyOutcome::NotHandled
        );
    }
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When two extensions want one slot": the notice comes once for each slot and set of contenders until `/reload`.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "command_conflict");
}

#[test]
fn click_home_no_session() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&clickable_error_line(
            "return input.session_id == nil and input.click == 'badge'",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // Home has no session: the handler still runs, with no session_id key.
    let home = SessionCtx {
        session_id: None,
        halves: None,
    };
    assert_eq!(
        renderer.on_click(&home, "error_line", "badge"),
        KeyOutcome::Handled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn two_extensions_binding_one_key_suppress_with_one_conflict() {
    let (_dir, loader) = fixture();
    for name in ["a", "b"] {
        package(
            &loader,
            name,
            None,
            Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
        );
    }
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    for _ in 0..2 {
        assert_eq!(
            renderer.fills_for(&ctx(None), "key:ctrl+o"),
            SlotSelection::Suppressed
        );
    }
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When two extensions want one slot": two extensions binding one key suppress, with one notice per slot and contenders.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "command_conflict");
    assert!(pending[0].1.contains("extensions a, b"), "{pending:?}");
    // Neither contender runs while suppressed.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::NotHandled
    );
    assert_eq!(renderer.key_action(&ctx(None), "ctrl+o", false), None);
}

#[test]
fn a_configured_key_winner_selects_the_contender() {
    let (_dir, loader) = slotted_loader(&[("key:control+o", "b")]);
    for name in ["a", "b"] {
        package(
            &loader,
            name,
            None,
            Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
        );
    }
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // The suffix canonicalizes with the key parser: `control` reads as `ctrl`.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn an_unparseable_key_setting_notices_with_the_full_setting() {
    let (_dir, loader) = slotted_loader(&[("key:ctrl+", "a")]);
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": an unparseable suffix or setting naming no contender selects none, with one notice naming the full setting.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "command_conflict");
    assert_eq!(
        notices[0].1,
        "Invalid key binding setting: tui.slots.\"key:ctrl+\"; the key does not parse; no extension wins."
    );
    // The setting names nothing, so the lone contender still wins.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn a_key_setting_naming_no_registered_contender_selects_none() {
    let (_dir, loader) = slotted_loader(&[("key:ctrl+k", "a")]);
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": an unparseable suffix or setting naming no contender selects none, with one notice naming the full setting.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "command_conflict");
    assert_eq!(
        notices[0].1,
        "Invalid key binding setting: tui.slots.\"key:ctrl+k\"; no registered contender matches the selected extension; no extension wins."
    );
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+k"),
        SlotSelection::Absent
    );
}

#[test]
fn a_key_setting_naming_a_non_contender_never_falls_back() {
    let (_dir, loader) = slotted_loader(&[("key:ctrl+o", "b")]);
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": selects no winner with one notice; never falls back to the contender.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "command_conflict");
    assert_eq!(
        notices[0].1,
        "Invalid key binding setting: tui.slots.\"key:ctrl+o\"; no registered contender matches the selected extension; no extension wins."
    );
    // One eligible contender, but the setting names another extension:
    // no winner, and no second notice.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Suppressed
    );
    assert!(renderer.take_pending().is_empty());
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::NotHandled
    );
}

#[test]
fn an_extension_replacing_a_default_wins_silently() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    assert!(renderer.take_pending().is_empty());
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::Handled
    );
}

#[test]
fn key_contenders_follow_session_compatibility() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "ranged",
        Some(json!({"min":"v1.0.0"})),
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
    );
    package(
        &loader,
        "client",
        None,
        Some("fiber.key('ctrl+p', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // A client-only extension stays compatible before the first
    // `extensions_loaded`, while a range-bound half stays inert.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+p"),
        SlotSelection::Draw {
            extension: "client".into()
        }
    );
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Absent
    );
    assert!(renderer.take_pending().is_empty());
    let loaded = ctx(Some(vec![("ranged", "v1.0.0")]));
    assert_eq!(
        renderer.fills_for(&loaded, "key:ctrl+o"),
        SlotSelection::Draw {
            extension: "ranged".into()
        }
    );
    let old = ctx(Some(vec![("ranged", "v0.1.0")]));
    for _ in 0..2 {
        assert_eq!(
            renderer.fills_for(&old, "key:ctrl+o"),
            SlotSelection::Absent
        );
    }
    let pending = renderer.take_pending();
    // `docs/tui.md`, "How a TUI extension runs": one extension_incompatible per extension and session-half version until /reload.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_incompatible");
}

#[test]
fn ctrl_c_cannot_be_bound_but_ctrl_shift_c_registers() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+c', { action = 'send' })"),
    );
    package(
        &loader,
        "b",
        None,
        Some("fiber.key('Ctrl+C', { action = 'send' })"),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": plain ctrl+c never binds; Ctrl+C reads as ctrl+shift+c and stays bindable.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    assert!(notices[0].1.contains("ctrl+c"), "{notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+c"),
        SlotSelection::Absent
    );
    // `Ctrl+C` parses as ctrl+shift+c, which stays bindable.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+shift+c"),
        SlotSelection::Draw {
            extension: "b".into()
        }
    );
}

#[test]
fn a_person_plus_two_extension_collision_suppresses() {
    let (_dir, loader) = keyed_loader(&[("line_break", json!("ctrl+k"))]);
    for name in ["a", "b"] {
        package(
            &loader,
            name,
            None,
            Some("fiber.key('ctrl+k', { timeout = 100, run = function() return true end })"),
        );
    }
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When two extensions want one slot": each dormant person-owned binding reports one notice.
    assert_eq!(notices.len(), 2, "{notices:?}");
    for notice in &notices {
        assert_eq!(notice.0, "extension_failed");
    }
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+k"),
        SlotSelection::Suppressed
    );
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When two extensions want one slot": the conflict notice comes once per slot and set of contenders until /reload.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "command_conflict");
    // The live person binding deactivates both contenders at dispatch,
    // with no new notice: load already reported each dormant binding.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+k", true),
        KeyOutcome::NotHandled
    );
    assert_eq!(renderer.key_action(&ctx(None), "ctrl+k", true), None);
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn key_selection_notices_repeat_only_after_reload() {
    let (_dir, loader) = fixture();
    for name in ["a", "b"] {
        package(
            &loader,
            name,
            None,
            Some("fiber.key('ctrl+o', { timeout = 100, run = function() return true end })"),
        );
    }
    let (renderer, _) = loader.load();
    for _ in 0..2 {
        assert_eq!(
            renderer.fills_for(&ctx(None), "key:ctrl+o"),
            SlotSelection::Suppressed
        );
    }
    // `docs/tui.md`, "When two extensions want one slot": the conflict notice comes once per slot and set of contenders until /reload.
    assert_eq!(renderer.take_pending().len(), 1);
    assert!(renderer.take_pending().is_empty());
    // A reload rebuilds the composite, so the cadence starts over.
    let (rebuilt, _) = loader.load();
    assert_eq!(
        rebuilt.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Suppressed
    );
    // `docs/tui.md`, "When two extensions want one slot": the conflict notice comes once per slot and set of contenders until /reload.
    assert_eq!(rebuilt.take_pending().len(), 1);
}

#[test]
fn a_live_person_binding_deactivates_with_one_notice() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+k', { timeout = 100, run = function() return true end })"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // A `/keys` edit person-binds the key after load: the dormant binding
    // skips with the load-time person notice, once per key and extension.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+k", true),
        KeyOutcome::NotHandled
    );
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When two extensions want one slot": a live person binding deactivates with one notice per key and extension until /reload.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_failed");
    assert!(pending[0].1.contains("extension a"), "{pending:?}");
    // Repeated strokes never repeat the notice.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+k", true),
        KeyOutcome::NotHandled
    );
    assert_eq!(renderer.key_action(&ctx(None), "ctrl+k", true), None);
    assert!(renderer.take_pending().is_empty());
    // Removing the person binding hands the key back at once.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+k", false),
        KeyOutcome::Handled
    );
}

#[test]
fn a_run_error_and_a_wrong_shape_fall_through_with_one_notice_each() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('ctrl+o', { timeout = 100, run = function() error('boom') end })"),
    );
    package(
        &loader,
        "b",
        None,
        Some("fiber.key('ctrl+p', { timeout = 100, run = function() return 5 end })"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    for _ in 0..2 {
        assert_eq!(
            renderer.run_key(&ctx(None), "ctrl+o", false),
            KeyOutcome::NotHandled
        );
        assert_eq!(
            renderer.run_key(&ctx(None), "ctrl+p", false),
            KeyOutcome::NotHandled
        );
    }
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When an extension fails": one hook_failed notice for each extension and key slot until /reload.
    assert_eq!(pending.len(), 2, "{pending:?}");
    for notice in &pending {
        assert_eq!(notice.0, "hook_failed");
    }
    assert!(
        pending
            .iter()
            .any(|notice| notice.1.contains("extension a"))
    );
    assert!(
        pending
            .iter()
            .any(|notice| notice.1.contains("extension b"))
    );
    // A hook failure leaves the VM on and deduplicated: a later erroring
    // call still falls through with no new notice.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn an_action_winner_resolves_without_calling_the_vm() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.key('alt+h', { action = 'move_word', variant = 'left' })"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:alt+h"),
        SlotSelection::Draw {
            extension: "a".into()
        }
    );
    assert_eq!(
        renderer.key_action(&ctx(None), "alt+h", false),
        Some(("move_word".to_owned(), Some("left".to_owned())))
    );
    // An action-only key never runs: no notice, no handling.
    assert_eq!(
        renderer.run_key(&ctx(None), "alt+h", false),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

/// A clock whose worker-side reads jump 200 ms after `advance`, while
/// terminal reads stay at the origin. This makes the VM answer its timeout
/// before the terminal's own deadline.
struct WorkerDeadlineClock {
    origin: std::time::Instant,
    caller: std::thread::ThreadId,
    advanced: std::sync::atomic::AtomicBool,
    worker_reads: std::sync::atomic::AtomicU64,
}

impl WorkerDeadlineClock {
    fn new(origin: std::time::Instant) -> Self {
        Self {
            origin,
            caller: std::thread::current().id(),
            advanced: std::sync::atomic::AtomicBool::new(false),
            worker_reads: std::sync::atomic::AtomicU64::new(0),
        }
    }

    fn advance(&self) {
        self.advanced
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }
}

impl contract::clock::Clock for WorkerDeadlineClock {
    fn now(&self) -> std::time::Instant {
        if std::thread::current().id() == self.caller
            || !self.advanced.load(std::sync::atomic::Ordering::SeqCst)
        {
            return self.origin;
        }
        let step = self
            .worker_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            .saturating_add(1);
        self.origin + std::time::Duration::from_millis(200_u64.saturating_mul(step))
    }

    fn wall(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH
    }

    fn sleep(&self, _duration: std::time::Duration) {}

    fn wait_until(
        &self,
        until: Option<std::time::Instant>,
        wait: &mut dyn FnMut(Option<std::time::Duration>),
    ) {
        wait(until.map(|at| at.saturating_duration_since(self.now())));
    }

    fn subscribe(&self, _waker: std::sync::Weak<dyn contract::clock::Wake>) {}
}

/// Keeps the VM worker at its origin while every terminal read sees a time
/// past its deadline, so a C-bound callback stays silent until abandoned.
struct FrozenWorkerDeadlineClock {
    origin: std::time::Instant,
    terminal: std::thread::ThreadId,
    terminal_offset: std::time::Duration,
}

impl FrozenWorkerDeadlineClock {
    fn new(origin: std::time::Instant, terminal_offset: std::time::Duration) -> Self {
        Self {
            origin,
            terminal: std::thread::current().id(),
            terminal_offset,
        }
    }
}

impl contract::clock::Clock for FrozenWorkerDeadlineClock {
    fn now(&self) -> std::time::Instant {
        if std::thread::current().id() == self.terminal {
            self.origin + self.terminal_offset
        } else {
            self.origin
        }
    }

    fn wall(&self) -> std::time::SystemTime {
        std::time::SystemTime::UNIX_EPOCH
    }

    fn sleep(&self, _duration: std::time::Duration) {}

    fn wait_until(
        &self,
        until: Option<std::time::Instant>,
        wait: &mut dyn FnMut(Option<std::time::Duration>),
    ) {
        wait(until.map(|at| at.saturating_duration_since(self.now())));
    }

    fn subscribe(&self, _waker: std::sync::Weak<dyn contract::clock::Wake>) {}
}

#[test]
fn a_run_timeout_abandons_the_unresponsive_worker() {
    let dir = fakes::TempDir::new("fiber-tui-key-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let origin = FakeClock::new().now();
    let clock = std::sync::Arc::new(FrozenWorkerDeadlineClock::new(
        origin,
        std::time::Duration::from_millis(200),
    ));
    let loader = Loader::new(sources, clock);
    package(
        &loader,
        "slow",
        None,
        Some(concat!(
            "fiber.key('ctrl+o', { timeout = 100, run = function() ",
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); ",
            "return true end })",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // The terminal-side clock is past the deadline while the worker remains
    // frozen in the C-bound match, so it cannot answer before abandonment.
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::NotHandled
    );
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_abandoned");
    assert!(
        pending[0].1.contains("`key` could not be stopped"),
        "{pending:?}"
    );
    // Off until reload: selection drops the VM, and a later call stays
    // silent with no second notice.
    assert_eq!(
        renderer.fills_for(&ctx(None), "key:ctrl+o"),
        SlotSelection::Absent
    );
    assert_eq!(
        renderer.run_key(&ctx(None), "ctrl+o", false),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

/// Chrome projection fixtures (Part 5a): the tables reach Lua with the
/// doc's keys, oldest-first, and omit absent keys instead of nulling
/// them.
fn working_input(started: Option<u64>, retry: bool) -> Input<'static> {
    Input::WorkingLine(tui::ext::WorkingLine {
        started,
        retry: retry.then_some(tui::ext::WorkingRetry {
            code: contract::ErrorCode::RateLimited,
            attempt: 2,
            last_attempt: 4,
            delay_ms: 4000,
            ts: 9,
        }),
        flat: false,
    })
}

fn steering_message(
    text: &'static str,
    selected: bool,
    image: bool,
) -> tui::ext::SteeringMessage<'static> {
    tui::ext::SteeringMessage {
        text,
        images: if image {
            vec![tui::ext::PromptImage {
                path: "artifacts/a.png",
                width: 8,
                height: 8,
            }]
        } else {
            Vec::new()
        },
        droppable: true,
        selectable: !image,
        selected,
    }
}

fn usage(cost: Option<f64>) -> contract::shapes::Usage {
    contract::shapes::Usage {
        tokens: contract::shapes::Tokens {
            input: 100,
            output: 20,
            cache_read: 300,
            cache_write: [("ephemeral_1h".to_owned(), 400)].into_iter().collect(),
        },
        cost,
        subscription_cost: 1.5,
    }
}

/// A session card with the doc's keys: the variable fields ride the
/// arguments, and the fixed ones pin the shared shapes.
#[allow(
    clippy::too_many_arguments,
    reason = "one fixture covers every optional session key"
)]
fn session_card<'a>(
    workspace: Option<&'a str>,
    branch: Option<tui::ext::BranchName<'a>>,
    model: Option<&'a str>,
    spend: Option<tui::ext::Spend<'a>>,
    budget: Option<f64>,
    waiting: Option<usize>,
    tools_down: &'a std::collections::BTreeSet<String>,
) -> tui::ext::SessionCard<'a> {
    tui::ext::SessionCard {
        workspace,
        branch,
        model,
        thinking: Some("high"),
        thinking_now: false,
        context: Some(tui::ext::SessionContext {
            tokens: 268000,
            window: 1000000,
            trigger_at: Some(400000),
        }),
        spend,
        budget,
        cache_expires: None,
        speed: Some(64),
        turns: 12,
        tools_down,
        waiting,
        flat: false,
    }
}

fn quota_info(provider: &str) -> contract::events::QuotaInfo {
    contract::events::QuotaInfo {
        provider: provider.to_owned(),
        credential: "work".to_owned(),
        windows: Some(vec![contract::events::QuotaWindow {
            name: "weekly".to_owned(),
            percent_used: Some(35.0),
            reset: None,
            resets_at: None,
            window_ms: None,
        }]),
        credit: None,
        unreachable: None,
        reason: None,
    }
}

#[test]
fn a_working_line_renderer_reads_started_and_retry() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('working_line',{timeout=100,render=function(input) return {{{text=tostring(input.started) .. ':' .. input.retry.code .. ':' .. input.retry.attempt .. ':' .. input.retry.last_attempt .. ':' .. input.retry.delay_ms .. ':' .. input.retry.ts .. ':' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "working_line",
        &working_input(Some(7), true),
    ) else {
        panic!("a working line draws")
    };
    assert_eq!(lines[0][0].text, "7:rate_limited:2:4:4000:9:false");
}

#[test]
fn a_working_line_renderer_sees_absent_keys_as_nil() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('working_line',{timeout=100,render=function(input) return {{{text=tostring(input.started) .. ':' .. tostring(input.retry) .. ':' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "working_line",
        &working_input(None, false),
    ) else {
        panic!("a working line draws")
    };
    // `docs/tui.md`, "The slots": absent keys are nil, never null.
    assert_eq!(lines[0][0].text, "nil:nil:false"); // `docs/tui.md`, "The slots".
}

#[test]
fn a_steering_queue_renderer_reads_messages_oldest_first() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('steering_queue',{timeout=100,render=function(input) local first = input.messages[1] return {{{text=first.text .. '|' .. #input.messages .. '|' .. first.images[1].path .. '|' .. first.images[1].width .. '|' .. first.images[1].height .. '|' .. tostring(first.droppable) .. '|' .. tostring(first.selectable) .. '|' .. tostring(first.selected) .. '|' .. input.messages[2].text .. '|' .. tostring(input.messages[2].selectable) .. '|' .. tostring(input.messages[2].selected)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let queue = Input::SteeringQueue(tui::ext::SteeringQueue {
        messages: vec![
            steering_message("first", false, true),
            steering_message("second", true, false),
        ],
        flat: false,
    });
    let Decision::Draw { lines, .. } =
        render_slot(&*renderer, &ctx(None), "steering_queue", &queue)
    else {
        panic!("a steering queue draws")
    };
    // `docs/tui.md`, "The slots": messages oldest-first with text, images and flags.
    assert_eq!(
        lines[0][0].text,
        "first|2|artifacts/a.png|8|8|true|false|false|second|true|true"
    ); // `docs/tui.md`, "The slots".
}

/// A status row renderer reads the narrow layout's cards with what each
/// one reads: the session, the ranked changed files, the counts, the
/// widgets, the waiting sessions and the quota answer.
#[test]
fn a_status_rows_renderer_reads_the_docs_keys() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('status_rows',{timeout=100,render=function(input) return {{{text=input.cards[1] .. '|' .. input.cards[2] .. '|' .. input.session.model .. '|' .. input.session.branch .. '|' .. input.session.context.tokens .. '|' .. input.session.spend.cost .. '|' .. input.session.spend.tokens.cache_write.ephemeral_1h .. '|' .. input.session.spend.subscription_cost .. '|' .. input.session.budget .. '|' .. input.session.speed .. '|' .. input.session.turns .. '|' .. input.session.tools_down[1] .. '|' .. input.session.waiting .. '|' .. input.changed_files.files[1].path .. '|' .. input.changed_files.files[2].added .. '|' .. input.delegates_running .. '|' .. input.jobs_running .. '|' .. input.widgets[1].extension .. '/' .. input.widgets[1].widget .. '|' .. input.widgets[1].lines[1] .. '|' .. input.waiting .. '|' .. input.quota.quota[1].provider .. '|' .. input.quota.quota[1].windows[1].name .. '|' .. input.quota.notice_at .. '|' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::from(["tailscale".to_owned()]);
    let spend = usage(Some(4.12));
    let quotas = [quota_info("codex")];
    let files = [
        tui::ext::ChangedFile {
            path: "b.rs",
            added: 1,
            removed: 2,
        },
        tui::ext::ChangedFile {
            path: "a.rs",
            added: 3,
            removed: 4,
        },
    ];
    let wlines = ["one".to_owned()];
    let rows = Input::StatusRows(tui::ext::StatusRows {
        cards: vec!["session".to_owned(), "changed_files".to_owned()],
        session: session_card(
            Some("/w"),
            Some(tui::ext::BranchName::Named("main")),
            Some("m"),
            Some(tui::ext::Spend::Status(&spend)),
            Some(20.0),
            Some(3),
            &tools_down,
        ),
        changed_files: tui::ext::ChangedFiles {
            files: &files,
            flat: false,
        },
        delegates_running: 1,
        jobs_running: 2,
        widgets: vec![tui::ext::WidgetCard {
            extension: "e",
            widget: "w",
            lines: &wlines,
            open: true,
            flat: false,
        }],
        waiting: Some(2),
        quota: Some(tui::ext::Quota {
            rows: &quotas,
            notice_at: 80.0,
        }),
        flat: false,
    });
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "status_rows", &rows)
    else {
        panic!("status rows draw")
    };
    // `docs/tui.md`, "The slots": cards in order, ranked files, waiting and quota.
    assert_eq!(
        lines[0][0].text,
        "session|changed_files|m|main|268000|4.12|400|1.5|20.0|64|12|tailscale|3|b.rs|3|1|2|e/w|one|2|codex|weekly|80.0|false"
    ); // `docs/tui.md`, "The slots".
}

#[test]
fn status_rows_omits_absent_waiting_quota_and_spend() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('status_rows',{timeout=100,render=function(input) return {{{text=tostring(input.waiting) .. ':' .. tostring(input.quota) .. ':' .. tostring(input.session.spend) .. ':' .. tostring(input.session.waiting)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::new();
    let files: [tui::ext::ChangedFile<'_>; 0] = [];
    let rows = Input::StatusRows(tui::ext::StatusRows {
        cards: Vec::new(),
        session: session_card(None, None, None, None, None, None, &tools_down),
        changed_files: tui::ext::ChangedFiles {
            files: &files,
            flat: false,
        },
        delegates_running: 0,
        jobs_running: 0,
        widgets: Vec::new(),
        waiting: None,
        quota: None,
        flat: false,
    });
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "status_rows", &rows)
    else {
        panic!("status rows draw")
    };
    // `docs/tui.md`, "The slots": waiting, quota and spend absent at zero.
    assert_eq!(lines[0][0].text, "nil:nil:nil:nil"); // `docs/tui.md`, "The slots".
}

fn session_input<'a>(
    spend: Option<tui::ext::Spend<'a>>,
    branch: Option<tui::ext::BranchName<'a>>,
    waiting: Option<usize>,
    tools_down: &'a std::collections::BTreeSet<String>,
) -> Input<'a> {
    Input::Card(tui::ext::Card::Session(session_card(
        Some("/w"),
        branch,
        Some("m"),
        spend,
        None,
        waiting,
        tools_down,
    )))
}

#[test]
fn a_session_card_renderer_reads_the_full_spend() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:session',{timeout=100,render=function(input) return {{{text=input.spend.cost .. '|' .. input.spend.tokens.input .. '|' .. input.spend.tokens.output .. '|' .. input.spend.tokens.cache_read .. '|' .. input.spend.tokens.cache_write.ephemeral_1h .. '|' .. input.spend.subscription_cost .. '|' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::new();
    let spend = usage(Some(4.12));
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "card:session",
        &session_input(
            Some(tui::ext::Spend::Status(&spend)),
            Some(tui::ext::BranchName::Named("main")),
            Some(2),
            &tools_down,
        ),
    ) else {
        panic!("a session card draws")
    };
    // `docs/tui.md`, "The slots": cost with tokens and subscription_cost.
    assert_eq!(lines[0][0].text, "4.12|100|20|300|400|1.5|false"); // `docs/tui.md`, "The slots".
}

#[test]
fn a_session_card_renderer_reads_the_attached_fallback_cost_alone() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:session',{timeout=100,render=function(input) return {{{text=input.spend.cost .. ':' .. tostring(input.spend.tokens)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::new();
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "card:session",
        &session_input(
            Some(tui::ext::Spend::Attached { cost: 4.12 }),
            Some(tui::ext::BranchName::Detached),
            None,
            &tools_down,
        ),
    ) else {
        panic!("a session card draws")
    };
    // `docs/tui.md`, "The slots": attached spend falls back to cost alone.
    assert_eq!(lines[0][0].text, "4.12:nil"); // `docs/tui.md`, "The slots".
}

#[test]
fn a_session_card_renderer_sees_absent_spend_branch_and_keys_as_nil() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:session',{timeout=100,render=function(input) return {{{text=tostring(input.spend) .. ':' .. tostring(input.branch) .. ':' .. tostring(input.budget) .. ':' .. tostring(input.waiting)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::new();
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "card:session",
        &session_input(None, None, None, &tools_down),
    ) else {
        panic!("a session card draws")
    };
    // `docs/tui.md`, "The slots": absent keys are nil, never null.
    assert_eq!(lines[0][0].text, "nil:nil:nil:nil"); // `docs/tui.md`, "The slots".
}

#[test]
fn a_session_card_renderer_reads_a_costless_status_spend() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:session',{timeout=100,render=function(input) return {{{text=tostring(input.spend.cost) .. ':' .. input.spend.tokens.input .. ':' .. input.spend.subscription_cost}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let tools_down = std::collections::BTreeSet::new();
    let spend = usage(None);
    let Decision::Draw { lines, .. } = render_slot(
        &*renderer,
        &ctx(None),
        "card:session",
        &session_input(
            Some(tui::ext::Spend::Status(&spend)),
            Some(tui::ext::BranchName::Named("main")),
            None,
            &tools_down,
        ),
    ) else {
        panic!("a session card draws")
    };
    // `docs/tui.md`, "The slots": a costless status spend still carries tokens.
    assert_eq!(lines[0][0].text, "nil:100:1.5"); // `docs/tui.md`, "The slots".
}

/// `session_value` carries whether the model is thinking now, always
/// present and never null, so a replacement sees what the built-in
/// draws (`docs/tui.md`, `card:session`).
#[test]
fn session_value_emits_thinking_now() {
    let tools_down = std::collections::BTreeSet::new();
    let spend = usage(Some(4.12));
    let mut card = session_card(
        Some("/w"),
        Some(tui::ext::BranchName::Named("main")),
        Some("m"),
        Some(tui::ext::Spend::Status(&spend)),
        None,
        None,
        &tools_down,
    );
    card.thinking_now = true;
    assert_eq!(session_value(&card)["thinking_now"], json!(true));
    card.thinking_now = false;
    assert_eq!(session_value(&card)["thinking_now"], json!(false));
}

/// `session_value` carries the prompt cache expiry when set and omits
/// the key when unset, so a replacement sees what the built-in draws
/// (`docs/tui.md`, `card:session`).
#[test]
fn session_value_round_trips_cache_expires_and_omits_it_when_absent() {
    let tools_down = std::collections::BTreeSet::new();
    let mut card = session_card(
        Some("/w"),
        Some(tui::ext::BranchName::Named("main")),
        Some("m"),
        None,
        None,
        None,
        &tools_down,
    );
    card.cache_expires = Some(1754000000000);
    assert_eq!(
        session_value(&card)["cache_expires"],
        json!(1754000000000u64)
    );
    card.cache_expires = None;
    assert!(session_value(&card).get("cache_expires").is_none());
}

#[test]
fn a_changed_files_card_renderer_reads_files_in_ranked_order() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:changed_files',{timeout=100,render=function(input) return {{{text=input.files[1].path .. '|' .. input.files[1].added .. '|' .. input.files[1].removed .. '|' .. input.files[2].path .. '|' .. tostring(input.flat)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let files = [
        tui::ext::ChangedFile {
            path: "b.rs",
            added: 1,
            removed: 2,
        },
        tui::ext::ChangedFile {
            path: "a.rs",
            added: 3,
            removed: 4,
        },
    ];
    let card = Input::Card(tui::ext::Card::ChangedFiles(tui::ext::ChangedFiles {
        files: &files,
        flat: false,
    }));
    let Decision::Draw { lines, .. } =
        render_slot(&*renderer, &ctx(None), "card:changed_files", &card)
    else {
        panic!("a changed-files card draws")
    };
    // `docs/tui.md`, "The slots": files in the built-in ranked order.
    assert_eq!(lines[0][0].text, "b.rs|1|2|a.rs|false"); // `docs/tui.md`, "The slots".
}

fn delegate(
    job_id: &'static str,
    outcome: Option<contract::events::Outcome>,
    ended: Option<u64>,
) -> tui::ext::Delegate<'static> {
    tui::ext::Delegate {
        job_id,
        description: "review the diff",
        model: "m",
        calls: 14,
        step: Some("read app.rs"),
        started: Some(1720000000000),
        outcome,
        ended,
        cost: None,
    }
}

#[test]
fn delegates_widget_cost_preserves_absent_null_and_both_totals() {
    let absent = delegate("1", None, None);
    let mut unknown_billed = delegate("2", Some(contract::events::Outcome::Completed), Some(2));
    unknown_billed.cost = Some((None, 0.42));
    let mut both = delegate("3", Some(contract::events::Outcome::Failed), Some(3));
    both.cost = Some((Some(0.42), 1.10));
    let card = tui::ext::DelegatesCard {
        delegates: vec![absent, unknown_billed, both],
        flat: false,
    };
    let value = super::delegates_value(&card);
    let delegates = value["delegates"]
        .as_array()
        .unwrap_or_else(|| panic!("delegate array"));
    assert!(delegates[0].get("cost").is_none());
    assert_eq!(
        delegates[1]["cost"],
        serde_json::json!({"billed": null, "subscription": 0.42})
    );
    assert_eq!(
        delegates[2]["cost"],
        serde_json::json!({"billed": 0.42, "subscription": 1.10})
    );
}

#[test]
fn delegates_slot_omits_harness() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:delegates',{timeout=100,render=function(input) local delegate = input.delegates[1] return {{{text=tostring(delegate.harness == nil) .. '|' .. delegate.model}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let card = Input::Card(tui::ext::Card::Delegates(tui::ext::DelegatesCard {
        delegates: vec![delegate("1", None, None)],
        flat: false,
    }));
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "card:delegates", &card)
    else {
        panic!("a delegates card draws")
    };
    assert_eq!(lines[0][0].text, "true|m");
}

#[test]
fn a_delegates_card_renderer_reads_running_then_finished() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:delegates',{timeout=100,render=function(input) local running = input.delegates[1] local done = input.delegates[2] return {{{text=running.job_id .. '|' .. tostring(running.cost.billed) .. '|' .. running.cost.subscription .. '|' .. done.job_id .. '|' .. done.cost.billed .. '|' .. done.cost.subscription}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let card = Input::Card(tui::ext::Card::Delegates(tui::ext::DelegatesCard {
        delegates: vec![
            {
                let mut value = delegate("3", None, None);
                value.cost = Some((None, 0.42));
                value
            },
            {
                let mut value = delegate(
                    "4",
                    Some(contract::events::Outcome::Completed),
                    Some(1720000001000),
                );
                value.cost = Some((Some(0.42), 1.10));
                value
            },
        ],
        flat: false,
    }));
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "card:delegates", &card)
    else {
        panic!("a delegates card draws")
    };
    // `docs/tui.md`, "The slots": running in start order first, then finished in start order.
    assert_eq!(lines[0][0].text, "3|nil|0.42|4|0.42|1.1"); // `docs/tui.md`, "The slots".
}

#[test]
fn a_jobs_card_renderer_reads_jobs_and_open() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:jobs',{timeout=100,render=function(input) return {{{text=input.jobs[1].job_id .. '|' .. input.jobs[1].description .. '|' .. tostring(input.open)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let jobs = [tui::ext::Job {
        job_id: "7",
        description: "bench",
    }];
    for open in [false, true] {
        let card = Input::Card(tui::ext::Card::Jobs(tui::ext::JobsCard {
            jobs: &jobs,
            open,
            flat: false,
        }));
        let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "card:jobs", &card)
        else {
            panic!("a jobs card draws")
        };
        // `docs/tui.md`, "The slots": jobs with job_id and description, plus open.
        assert_eq!(lines[0][0].text, format!("7|bench|{open}")); // `docs/tui.md`, "The slots".
    }
}

#[test]
fn a_widget_card_renderer_reads_all_lines_and_open() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('card:e/w',{timeout=100,render=function(input) return {{{text=input.extension .. '|' .. input.widget .. '|' .. input.lines[1] .. '|' .. input.lines[2] .. '|' .. tostring(input.open)}}} end})",
        ),
    );
    let (renderer, _) = loader.load();
    let lines = ["one".to_owned(), "two".to_owned()];
    let card = Input::Card(tui::ext::Card::Widget(tui::ext::WidgetCard {
        extension: "e",
        widget: "w",
        lines: &lines,
        open: true,
        flat: false,
    }));
    let Decision::Draw { lines, .. } = render_slot(&*renderer, &ctx(None), "card:e/w", &card)
    else {
        panic!("a widget card draws")
    };
    // `docs/tui.md`, "The slots": extension, widget, lines and open.
    assert_eq!(lines[0][0].text, "e|w|one|two|true"); // `docs/tui.md`, "The slots".
}

#[test]
fn an_animated_part4_call_carries_frame_and_now() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('ledger_row',{timeout=100,animate={interval_ms=500},render=function(input) return {{{text=input.frame .. ':' .. input.now}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let (decision, continues) = render_frame(&*renderer, &ctx(None), 3, NOW);
    let Decision::Draw { lines, .. } = decision else {
        panic!("frame 3 draws")
    };
    // `docs/tui.md`, "Animation": an animated call carries frame and now.
    assert_eq!(lines[0][0].text, format!("3:{NOW}")); // `docs/tui.md`, "Animation".
    assert!(continues);
}

#[test]
fn an_animated_chrome_call_carries_frame_and_now() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.slot('working_line',{timeout=100,animate={interval_ms=500},render=function(input) return {{{text=input.frame .. ':' .. input.now .. ':' .. tostring(input.started)}}} end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty());
    let (decision, continues) = renderer.render_animated(
        &ctx(None),
        "working_line",
        &working_input(Some(7), false),
        80,
        3,
        NOW,
        &|_, _| vec![],
    );
    let Decision::Draw { lines, .. } = decision else {
        panic!("an animated working line draws")
    };
    // `docs/tui.md`, "Animation": a chrome animated call carries frame and now.
    assert_eq!(lines[0][0].text, format!("3:{NOW}:7")); // `docs/tui.md`, "Animation".
    assert!(continues);
}

/// The input_status table carries the doc's fields: the workspace, the
/// mode, the model and thinking level, and the context's tokens with
/// the window they fill (`docs/tui.md`, "Extension seams").
#[test]
fn the_input_status_table_holds_the_docs_fields() {
    let input = Input::InputStatus(tui::ext::InputStatus {
        workspace: Some("/w/fiber"),
        model: Some("test/model"),
        thinking: Some("high"),
        context: Some(tui::ext::Context {
            tokens: 268_000,
            window: 1_000_000,
        }),
        flat: false,
    });
    assert_eq!(
        input_value(&input),
        json!({
            "workspace": "/w/fiber",
            "mode": "auto",
            "model": "test/model",
            "thinking": "high",
            "context": {"tokens": 268_000, "window": 1_000_000},
            "flat": false,
        }),
    );
    // Absent optionals stay absent, never null.
    let bare = Input::InputStatus(tui::ext::InputStatus {
        workspace: None,
        model: None,
        thinking: None,
        context: None,
        flat: true,
    });
    assert_eq!(input_value(&bare), json!({"mode": "auto", "flat": true}));
}

/// A ledger row's table, over a running `shell` call rewritten by
/// `changed_by`.
fn hook_rewrite_ledger(changed_by: Option<&[String]>) -> Value {
    let args = json!({"command": "cargo test --quiet"});
    input_value(&Input::LedgerRow(tui::ext::LedgerRow {
        changed_by,
        name: "shell",
        arguments: &args,
        state: tui::ext::CallState::Running,
        answer: None,
        recipient: None,
        flat: false,
    }))
}

/// A turn card's one call table, over a running `shell` call rewritten by
/// `changed_by`.
fn hook_rewrite_card_call(changed_by: Option<&[String]>) -> Value {
    let args = json!({"command": "cargo test --quiet"});
    let table = input_value(&Input::TurnCard(tui::ext::TurnCard {
        prompts: Vec::new(),
        entries: vec![tui::ext::TurnEntry::Group(tui::ext::TurnGroup {
            first: 1,
            last: 2,
            state: TurnGroupState::Finished,
            open: false,
            sections: vec![tui::ext::TurnSection {
                step: 1,
                thoughts: Vec::new(),
                calls: vec![tui::ext::TurnCall {
                    changed_by,
                    name: "shell",
                    arguments: &args,
                    state: tui::ext::CallState::Running,
                    answer: None,
                    recipient: None,
                    open: false,
                    asking: false,
                }],
                failed: Vec::new(),
            }],
            streaming: Vec::new(),
        })],
        started: 0,
        calls: 1,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: Default::default(),
                output: 0,
            },
            cost: None,
            subscription_cost: 0.0,
        },
        state: TurnCardState::Running,
        flat: false,
    }));
    table["entries"][0]["sections"][0]["calls"][0].clone()
}

#[test]
fn hook_rewrite_key_ledger_row_holds_changed_by_only_when_a_hook_rewrote() {
    let names = ["guard".to_owned(), "audit".to_owned()];
    let table = hook_rewrite_ledger(Some(&names));
    assert_eq!(table["changed_by"], json!(["guard", "audit"]));
    let table = hook_rewrite_ledger(None);
    assert!(
        table
            .as_object()
            .is_some_and(|keys| !keys.contains_key("changed_by")),
        "an absent key, never null: {table}"
    );
}

#[test]
fn hook_rewrite_key_turn_card_call_holds_changed_by_only_when_a_hook_rewrote() {
    let names = ["guard".to_owned()];
    let table = hook_rewrite_card_call(Some(&names));
    assert_eq!(table["changed_by"], json!(["guard"]));
    let table = hook_rewrite_card_call(None);
    assert!(
        table
            .as_object()
            .is_some_and(|keys| !keys.contains_key("changed_by")),
        "an absent key, never null: {table}"
    );
}

/// A command source registering `name` with `body` as `run`.
fn cmd_named(name: &str, body: &str) -> String {
    format!("fiber.command('{name}', {{ timeout = 100, run = function(input) {body} end }})")
}

/// A `ledger-diff` command source whose `run` is `body`.
fn cmd_source(body: &str) -> String {
    cmd_named("ledger-diff", body)
}

/// Home: no session on screen and no halves observed.
fn home_ctx() -> SessionCtx {
    SessionCtx {
        session_id: None,
        halves: None,
    }
}

/// An attached session with no halves observed yet.
fn unseen_ctx() -> SessionCtx {
    SessionCtx {
        session_id: Some(contract::SessionId("s".into())),
        halves: None,
    }
}

#[test]
fn key_and_slot_results_cross_the_terminal_adapter_unchanged() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(concat!(
            "fiber.slot('view:inspector',{timeout=100,render=function() return {} end,",
            "on_key={timeout=100,run=function() return {open='overlay:prompt',value={via='focused key'}} end},",
            "on_click={timeout=100,run=function() return {open='overlay:prompt',value={via='click'}} end}})\n",
            "fiber.slot('overlay:prompt',{timeout=100,render=function() return {} end})\n",
            "fiber.key('ctrl+o',{timeout=100,run=function() ",
            "return {open='view:inspector',value={via='global key'}} end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");

    assert_eq!(
        renderer.run_key_result(&ctx(None), "ctrl+o", false),
        HandlerResult::Open {
            extension: "a".to_owned(),
            slot: "view:inspector".to_owned(),
            value: json!({"via": "global key"}),
        }
    );
    assert_eq!(
        renderer.on_key_result(&ctx(None), "view:inspector", FocusedInput::Key("enter"),),
        HandlerResult::Open {
            extension: "a".to_owned(),
            slot: "overlay:prompt".to_owned(),
            value: json!({"via": "focused key"}),
        }
    );
    assert_eq!(
        renderer.on_click_result(&ctx(None), "view:inspector", "confirm"),
        HandlerResult::Open {
            extension: "a".to_owned(),
            slot: "overlay:prompt".to_owned(),
            value: json!({"via": "click"}),
        }
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_open_result_crosses_the_terminal_adapter_unchanged() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(concat!(
            "fiber.slot('view:inspector',{timeout=100,render=function() return {} end})\n",
            "fiber.command('inspect',{timeout=100,run=function() ",
            "return {open='view:inspector',value={title='Run',steps={'build','test'}}} ",
            "end})",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");

    let result = renderer.run_tui_command_result(&home_ctx(), "inspect", "");

    assert_eq!(
        result,
        HandlerResult::Open {
            extension: "a".to_owned(),
            slot: "view:inspector".to_owned(),
            value: json!({"title": "Run", "steps": ["build", "test"]}),
        }
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_surfaces_with_description() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.command('ledger-diff', { timeout = 100, description = 'Diff the ledger row', \
             run = function() end })",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/extensions.md`, "Commands and screens": the terminal shows one `/` list holding the TUI command with its description.
    assert_eq!(
        renderer.tui_commands(&home_ctx()),
        vec![TuiCommand {
            name: "ledger-diff".into(),
            description: "Diff the ledger row".into(),
            extension: "a".into(),
        }]
    );
}

#[test]
fn command_lists_both_final_names() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.command('zulu', { timeout = 100, run = function() end })\n\
             fiber.command('alpha', { timeout = 100, run = function() end })",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/extensions.md`, "Commands and screens": both registered names list.
    let names: std::collections::BTreeSet<String> = renderer
        .tui_commands(&home_ctx())
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(
        names,
        std::collections::BTreeSet::from(["alpha".to_owned(), "zulu".to_owned()])
    );
}

#[test]
fn command_malformed_registrations_become_load_notices() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.command('ledger-diff', { run = function() end })\n\
             fiber.command('a/b', { timeout = 100, run = function() end })",
        ),
    );
    let (renderer, notices) = loader.load();
    // `docs/tui.md`, "When an extension fails": each malformed registration reports one notice; nothing lists.
    assert_eq!(notices.len(), 2, "{notices:?}");
    for notice in &notices {
        assert_eq!(notice.0, "extension_failed", "{notices:?}");
    }
    assert!(renderer.tui_commands(&home_ctx()).is_empty());
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_builtin_names_are_skipped() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(
            "fiber.command('quit', { timeout = 100, run = function() end })\n\
             fiber.command('reload', { timeout = 100, run = function() end })\n\
             fiber.command('ledger-diff', { timeout = 100, run = function() end })",
        ),
    );
    let (renderer, notices) = loader.load();
    // `docs/extensions.md`, "Commands and screens": a TUI command never takes a built-in name, so `/quit` and `/reload` stay reachable; naming one records one rejection and skips that registration.
    assert_eq!(notices.len(), 2, "{notices:?}");
    for notice in &notices {
        assert_eq!(notice.0, "extension_failed", "{notices:?}");
    }
    assert_eq!(
        renderer.tui_commands(&home_ctx()),
        vec![TuiCommand {
            name: "ledger-diff".into(),
            description: String::new(),
            extension: "a".into(),
        }]
    );
}

#[test]
fn command_rename_applies() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return true")));
    std::fs::write(
        loader.sources.home.join("config.json"),
        json!({"extensions":{"a":{"commands":{"ledger-diff":"ledger-new"}}}}).to_string(),
    )
    .unwrap();
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/configuration.md`, "Extension settings": a new name for one of the extension's commands, when two extensions clash.
    assert_eq!(
        renderer.tui_commands(&home_ctx()),
        vec![TuiCommand {
            name: "ledger-new".into(),
            description: String::new(),
            extension: "a".into(),
        }]
    );
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-new", ""),
        KeyOutcome::Handled
    );
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", ""),
        KeyOutcome::NotHandled
    );
}

#[test]
fn command_rename_resolves_a_clash() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return true")));
    package(&loader, "b", None, Some(&cmd_source("return true")));
    std::fs::write(
        loader.sources.home.join("config.json"),
        json!({"extensions":{"a":{"commands":{"ledger-diff":"ledger-a"}}}}).to_string(),
    )
    .unwrap();
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/extensions.md`, "Commands and screens": configuration can rename one, so both list under distinct names.
    let listed: std::collections::BTreeSet<(String, String)> = renderer
        .tui_commands(&home_ctx())
        .into_iter()
        .map(|command| (command.name, command.extension))
        .collect();
    assert_eq!(
        listed,
        std::collections::BTreeSet::from([
            ("ledger-a".to_owned(), "a".to_owned()),
            ("ledger-diff".to_owned(), "b".to_owned())
        ])
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_non_plain_rename_is_ignored() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return true")));
    for rename in ["", "a b", "a/b", "a:b"] {
        std::fs::write(
            loader.sources.home.join("config.json"),
            json!({"extensions":{"a":{"commands":{"ledger-diff":rename}}}}).to_string(),
        )
        .unwrap();
        let (renderer, notices) = loader.load();
        // `docs/extensions.md`, "Commands and screens": names are plain, so a non-plain rename is ignored with one notice and the registered name stands.
        assert_eq!(notices.len(), 1, "{rename}: {notices:?}");
        assert_eq!(notices[0].0, "extension_failed", "{rename}: {notices:?}");
        assert_eq!(
            renderer
                .tui_commands(&home_ctx())
                .iter()
                .map(|command| command.name.as_str())
                .collect::<Vec<_>>(),
            vec!["ledger-diff"],
            "{rename}"
        );
    }
}

#[test]
fn command_same_final_name_neither_wins() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return true")));
    package(&loader, "b", None, Some(&cmd_source("return true")));
    package(
        &loader,
        "c",
        Some(json!({"min":"v1.0.0"})),
        Some(&cmd_source("return true")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // Unseen halves gate the ranged contender out, so the contender set
    // differs from home's: each state notices once with its own set.
    for (state, owners) in [(unseen_ctx(), "a and b"), (home_ctx(), "a and b and c")] {
        for _ in 0..2 {
            assert!(renderer.tui_commands(&state).is_empty());
        }
        let pending = renderer.take_pending();
        // `docs/extensions.md`, "Commands and screens": when two extensions register the same name, neither gets it, and a `notice` names both.
        assert_eq!(pending.len(), 1, "{pending:?}");
        assert_eq!(pending[0].0, "command_conflict", "{pending:?}");
        assert!(pending[0].1.contains(owners), "{pending:?}");
    }
    // A conflicted name runs nowhere, silently after its one notice.
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", "fast"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_incompatible_halves_are_excluded() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "ranged",
        Some(json!({"min":"v1.0.0"})),
        Some(&cmd_named("ledger-ranged", "return true")),
    );
    package(
        &loader,
        "open",
        None,
        Some(&cmd_named("ledger-open", "return true")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // Unseen: no halves observed yet, so the ranged command lists nowhere and no notice follows; the open one never gates.
    assert_eq!(
        renderer
            .tui_commands(&unseen_ctx())
            .iter()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        vec!["ledger-open"]
    );
    assert!(renderer.take_pending().is_empty());
    // NotLoaded: the session half omits the extension, with one notice naming the extension.
    let not_loaded = ctx(Some(vec![]));
    assert_eq!(
        renderer
            .tui_commands(&not_loaded)
            .iter()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        vec!["ledger-open"]
    );
    let pending = renderer.take_pending();
    // `docs/tui.md`, "How a TUI extension runs": for any other session it draws nothing, with one notice naming the extension and both versions.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_incompatible", "{pending:?}");
    // Out of range: the half is too old, with one notice naming both versions.
    let old = ctx(Some(vec![("ranged", "v0.9.0")]));
    assert_eq!(
        renderer
            .tui_commands(&old)
            .iter()
            .map(|command| command.name.as_str())
            .collect::<Vec<_>>(),
        vec!["ledger-open"]
    );
    let pending = renderer.take_pending();
    // `docs/tui.md`, "How a TUI extension runs": for any other session it draws nothing, with one notice naming the extension and both versions.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_incompatible", "{pending:?}");
    assert!(pending[0].1.contains("v0.9.0"), "{pending:?}");
    // Compatible: the ranged command lists beside the open one.
    let loaded = ctx(Some(vec![("ranged", "v1.0.0")]));
    let listed: std::collections::BTreeSet<String> = renderer
        .tui_commands(&loaded)
        .into_iter()
        .map(|command| command.name)
        .collect();
    assert_eq!(
        listed,
        std::collections::BTreeSet::from(["ledger-open".to_owned(), "ledger-ranged".to_owned()])
    );
    // Home lists every loaded winner with no half gate.
    assert_eq!(renderer.tui_commands(&home_ctx()).len(), 2);
}

#[test]
fn command_timeout_abandons_worker_with_one_notice() {
    let dir = fakes::TempDir::new("fiber-tui-command-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    let origin = FakeClock::new().now();
    let clock = std::sync::Arc::new(FrozenWorkerDeadlineClock::new(
        origin,
        std::time::Duration::from_millis(200),
    ));
    let loader = Loader::new(sources, clock);
    package(
        &loader,
        "slow",
        None,
        Some(concat!(
            "fiber.command('ledger-diff', { timeout = 100, run = function() ",
            "local text=string.rep(' ',10000)..'x'..string.rep(' ',10000)..'x'; ",
            "string.match(text,'^%s*(.-)%s*$'); ",
            "return true end })",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // The worker's clock stays at its origin inside the C-bound match, while
    // the terminal sees a past-deadline read and abandons the silent worker.
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", ""),
        KeyOutcome::NotHandled
    );
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_abandoned", "{pending:?}");
    assert!(
        pending[0].1.contains("`command` could not be stopped"),
        "{pending:?}"
    );
    // Off until reload: the command lists nowhere, and a later call
    // stays silent with no second notice.
    assert!(renderer.tui_commands(&home_ctx()).is_empty());
    assert!(renderer.tui_commands(&ctx(None)).is_empty());
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", ""),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_error_is_one_hook_failed_then_silent() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return 5")));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    for _ in 0..2 {
        assert_eq!(
            renderer.run_tui_command(&ctx(None), "ledger-diff", "fast"),
            KeyOutcome::NotHandled
        );
    }
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When an extension fails": one `hook_failed` notice for each extension and command until `/reload`.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed", "{pending:?}");
    assert!(
        pending[0].1.contains('a')
            && pending[0].1.contains("ledger-diff")
            && pending[0].1.contains("wrong shape")
            && pending[0].1.contains("fast"),
        "{pending:?}"
    );
    // A wrong shape leaves the extension on: the failure repeats silently.
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", "fast"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn command_run_receives_session_and_args() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&cmd_source(
            "if input.session_id ~= 's' then error('session_id was ' .. tostring(input.session_id)) end\n\
             if input.args ~= 'fast' then error('args was ' .. tostring(input.args)) end",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/extensions.md`, "Commands and screens": `run` receives the session on screen and the text after the name.
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "ledger-diff", "fast"),
        KeyOutcome::Handled
    );
}

#[test]
fn command_home_run_omits_session_id() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&cmd_source(
            "if input.session_id ~= nil then error('session_id was present') end\n\
             if input.args ~= '' then error('args was not empty') end",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // `docs/extensions.md`, "Commands and screens": with no `session_id` key on home.
    assert_eq!(
        renderer.run_tui_command(&home_ctx(), "ledger-diff", ""),
        KeyOutcome::Handled
    );
}

#[test]
fn command_unknown_name_is_not_handled() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&cmd_source("return true")));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        renderer.run_tui_command(&ctx(None), "nope", "fast"),
        KeyOutcome::NotHandled
    );
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn kitty_binding_and_fallback_dispatch_through_composite() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "keys",
        None,
        Some(
            "fiber.key('shift+enter', {timeout=100, run=function() seen='kitty' return true end})\n\
             fiber.key('enter', {timeout=100, run=function() seen='fallback' return true end})",
        ),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    assert_eq!(
        renderer.run_key(&ctx(None), "shift+enter", false),
        KeyOutcome::Handled
    );
    assert_eq!(
        renderer.run_key(&ctx(None), "enter", false),
        KeyOutcome::Handled
    );
    assert!(renderer.take_pending().is_empty());
}

/// A focus handler that is `body`, timeout 100 ms.
fn focus_source(body: &str) -> String {
    format!("fiber.on_focus({{ timeout = 100, run = function(input) {body} end }})")
}

#[test]
fn focus_rejection_notices_once_at_load() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some("fiber.on_focus(5)"));
    let (_, notices) = loader.load();
    // `docs/extensions.md`, "Commands and screens": one rejection per malformed registration; loading skips it.
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, "extension_failed");
    assert!(notices[0].1.contains("fiber.on_focus"), "{notices:?}");
}

#[test]
fn focus_dispatch_runs_winners_in_name_order() {
    let (_dir, loader) = fixture();
    for name in ["a", "b"] {
        package(
            &loader,
            name,
            None,
            Some(&focus_source(&format!("error('{name}-boom')"))),
        );
    }
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    renderer.on_focus(&ctx(None));
    let pending = renderer.take_pending();
    // Load order is name order, and every winner runs in turn.
    assert_eq!(pending.len(), 2, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("extension a"), "{pending:?}");
    assert!(pending[0].1.contains("a-boom"), "{pending:?}");
    assert_eq!(pending[1].0, "hook_failed");
    assert!(pending[1].1.contains("extension b"), "{pending:?}");
    assert!(pending[1].1.contains("b-boom"), "{pending:?}");
    // A second failure is silent until `/reload`.
    renderer.on_focus(&ctx(None));
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn focus_error_hook_failed_once_until_reload() {
    let (_dir, loader) = fixture();
    package(&loader, "a", None, Some(&focus_source("error('boom')")));
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    renderer.on_focus(&ctx(None));
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When an extension fails": one `hook_failed` notice per extension until `/reload`.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("extension a"), "{pending:?}");
    assert!(pending[0].1.contains("boom"), "{pending:?}");
    renderer.on_focus(&ctx(None));
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn focus_home_omits_and_session_carries_session_id() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some(&focus_source(
            "if input.session_id ~= nil then error('saw-id') end",
        )),
    );
    package(
        &loader,
        "b",
        None,
        Some(&focus_source(
            "if input.session_id == nil then error('saw-nil') end",
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // Home sends no `session_id` key and Lua reads nil.
    renderer.on_focus(&home_ctx());
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("extension b"), "{pending:?}");
    assert!(pending[0].1.contains("saw-nil"), "{pending:?}");
    // A session screen carries the session on screen.
    renderer.on_focus(&ctx(None));
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("extension a"), "{pending:?}");
    assert!(pending[0].1.contains("saw-id"), "{pending:?}");
}

#[test]
fn focus_inert_half_skipped_silently() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "ranged",
        Some(json!({"min":"v2.0.0"})),
        Some(&focus_source("error('ran')")),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // An inert half never reaches the VM: an erroring handler stays silent.
    renderer.on_focus(&ctx(Some(vec![("ranged", "v1.0.0")])));
    assert!(renderer.take_pending().is_empty());
    // A compatible half runs the handler.
    renderer.on_focus(&ctx(Some(vec![("ranged", "v2.0.0")])));
    let pending = renderer.take_pending();
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "hook_failed");
    assert!(pending[0].1.contains("extension ranged"), "{pending:?}");
}

#[test]
fn focus_without_registration_is_silent() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        None,
        Some("fiber.slot('error_line', {timeout=100, render=function() return {} end})"),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    renderer.on_focus(&ctx(None));
    renderer.on_focus(&home_ctx());
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn focus_timeout_switches_off_with_one_notice() {
    let dir = fakes::TempDir::new("fiber-tui-focus-timeout");
    let sources = config::Sources {
        home: dir.path().join("home"),
        workspace: dir.path().join("workspace"),
        project: config::ProjectKey::new("p").unwrap(),
        overrides: Vec::new(),
    };
    ::support::private_fs::create_private_dir(&sources.home).unwrap();
    std::fs::create_dir_all(&sources.workspace).unwrap();
    // The worker-side clock jumps past the focus deadline while the
    // terminal stays at the origin, so the VM queues its timeout answer
    // before the terminal's own deadline fires: the notice is
    // deterministic under load.
    let clock = std::sync::Arc::new(WorkerDeadlineClock::new(FakeClock::new().now()));
    let server = fakes::ProviderServer::start_responding(|_| fakes::Response::status(200, "x"))
        .expect("the server starts");
    let url = server.url();
    let loader = Loader::new(sources, clock.clone());
    package(
        &loader,
        "slow",
        None,
        Some(&format!(
            "fiber.on_focus({{ timeout = 100, run = function(input) host.http({{url = '{url}'}}) end }})"
        )),
    );
    let (renderer, notices) = loader.load();
    assert!(notices.is_empty(), "{notices:?}");
    // Arm the worker-side jump after load, as in
    // `focused_key_timeout_switches_off_the_extension`: the worker is past
    // its load reads, so the next worker read already runs past the focus
    // deadline while the terminal still waits at the origin.
    clock.advance();
    renderer.on_focus(&ctx(None));
    let pending = renderer.take_pending();
    // `docs/tui.md`, "When an extension fails": a timeout switches the extension off until `/reload`, with one notice.
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0].0, "extension_failed");
    assert!(pending[0].1.contains("extension slow"), "{pending:?}");
    assert!(pending[0].1.contains("switched off"), "{pending:?}");
    // Switched off: a later focus run answers silently.
    renderer.on_focus(&ctx(None));
    assert!(renderer.take_pending().is_empty());
}

#[test]
fn a_candidate_session_half_is_compared_with_the_range() {
    let (_dir, loader) = fixture();
    package(
        &loader,
        "a",
        Some(json!({"min": "v1.0.0", "before": "v1.2.0"})),
        Some(SCRIPT),
    );
    let (renderer, _) = loader.load();
    for (half, drawn) in [
        ("v1.0.0-rc.9", false),
        ("v1.1.0-rc.1", true),
        ("v1.2.0-rc.1", true),
        ("v1.2.0", false),
    ] {
        let selection = renderer.fills_for(&ctx(Some(vec![("a", half)])), "ledger_row");
        assert_eq!(
            selection != SlotSelection::Absent,
            drawn,
            "{half}: {selection:?}"
        );
    }
}
