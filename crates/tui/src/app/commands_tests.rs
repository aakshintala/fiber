//! Tests for the built-in commands: dispatch through the table and
//! the lines Enter and Esc send.

use super::commands_testkit::{
    SESSION, answer_commands, answer_rows, attached, connected, enter, hub_line, image_part, now,
    paste_image, sent, session_line, shown, start_accepted, turn_starts, turn_starts_with,
    type_text,
};
use crate::app::{App, Effect, SessionView};
use crate::ext::{
    Decision, HandlerResult, Input as RendererInput, RawSpan, Renderer, SessionCtx, SessionVersion,
    TuiCommand,
};
use crate::keys::{Edit, Key};
use crate::link::Line;
use contract::ErrorCode;
use serde_json::{Value, json};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

#[test]
fn first_run_enter_without_model_opens_login_and_preserves_the_draft() {
    first_run_enter_login(None);
}

#[test]
fn first_run_enter_with_model_opens_login_and_preserves_the_draft() {
    first_run_enter_login(Some("acme/m1".to_owned()));
}

fn first_run_enter_login(model: Option<String>) {
    // `docs/tui.md`, "First run": Enter on home with no credential keeps
    // the draft and opens `/login`, with or without a configured model.
    use std::sync::Arc;
    let seam = Arc::new(crate::configure_fake::Fake::new(Vec::new()));
    *seam.targets.lock().unwrap() = Ok(vec![crate::configure::LoginTarget {
        name: "acme".to_owned(),
        kind: crate::configure::LoginKind::Key,
        label: None,
    }]);
    let mut app = connected();
    app.set_configure(seam.clone());
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value.model = model.clone();
        test_value
    });
    app.defer_first_run();
    let mut catalogue = crate::catalogue::Catalogue::default();
    catalogue
        .logged_out
        .push(crate::catalogue::LoggedOutProvider {
            provider: "codex".to_owned(),
            login: true,
            hint: String::new(),
        });
    app.on_models(Ok(catalogue));
    app.on_key(Key::Esc, now());
    type_text(&mut app, "send after login");
    assert_eq!(app.on_enter(), Effect::None);
    assert!(app.config_view_open());
    assert_eq!(app.draft(), "send after login");
    assert!(!app.model_picker_open());
    assert!(!matches!(app.phase, crate::app::Phase::Pending { .. }));
    assert!(
        super::commands_testkit::painted(&mut app, 80, 24)
            .0
            .contains("Log in")
    );
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    for ch in "test-key".chars() {
        app.on_key(Key::Char(ch), now());
    }
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    let start = app
        .take_login_start()
        .expect("reviewer read after saving key");
    app.on_login(
        start.ticket,
        crate::login_worker::LoginStep::Reviewer(Ok(crate::configure::ReviewerModels {
            models: vec!["m1".to_owned()],
            selected: Some("m1".to_owned()),
            saved: false,
            notices: Vec::new(),
        })),
    );
    assert!(app.config_view_open());
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(!app.config_view_open());
    assert!(!app.first_run_no_credential);
    assert_eq!(app.draft(), "send after login");
    assert_eq!(app.model_picker_open(), model.is_none());
    if model.is_none() {
        assert!(app.model_picker.choice(false).is_none());
    } else {
        let lines = sent(app.on_enter());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["command"], "start");
    }
}

#[test]
fn first_run_usable_credential_keeps_normal_enter_behavior() {
    for model in [None, Some("acme/m1".to_owned())] {
        let mut app = connected();
        app.set_home({
            let mut test_value = crate::app::testkit::launch();
            test_value.hover = false;
            test_value.version = String::new();
            test_value.model = None;
            test_value.logo_glyph = String::new();
            test_value.rail_share = 0.0;
            test_value.panel_share = 0.0;
            test_value.location = crate::LaunchLocation::Local {
                workspace: PathBuf::from("/w"),
                project: "-w".to_owned(),
                git: false,
            };
            test_value.model = model.clone();
            test_value
        });
        app.defer_first_run();
        app.on_models(Ok(crate::catalogue::Catalogue::default()));
        app.on_key(Key::Esc, now());
        type_text(&mut app, "normal draft");
        let lines = sent(app.on_enter());
        assert!(!app.config_view_open());
        if model.is_some() {
            assert_eq!(lines.len(), 1);
            assert_eq!(lines[0]["command"], "start");
        } else {
            assert!(lines.is_empty());
            assert_eq!(app.draft(), "normal draft");
            assert!(app.model_picker_open());
        }
    }
}

#[test]
fn remote_enter_needs_a_workspace_before_a_model_and_keeps_the_prompt() {
    for model in [None, Some("test/model".to_owned())] {
        let mut app = connected();
        type_text(&mut app, "keep this draft");
        let mut launch = crate::app::testkit::launch_remote("box");
        launch.model = model;
        app.set_home(launch);
        // Enter sends only the open picker's home listing, never a start.
        let asks = sent(app.on_enter());
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0]["command"], "directories");
        assert_eq!(asks[0]["args"]["path"], "~/");
        assert_eq!(app.draft(), "keep this draft");
        assert!(app.home_screen().unwrap().picker.is_some());
        assert!(!app.model_picker_open());
        app.disconnected();
        assert_eq!(app.on_enter(), Effect::None);
        assert_eq!(app.draft(), "keep this draft");
        assert!(app.home_screen().unwrap().picker.is_some());
        app.on_line(Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::HubHello,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::Map::new(),
        }));
        app.on_line(session_line("session_status", json!({
            "name":"chosen", "workspace":"/remote/chosen", "project":"p", "state":"idle", "since":0,
            "started":0, "calls":0, "delegates":0, "jobs":0, "clients":0,
            "model":"test/model", "spend":{"tokens":{"input":0,"output":0,"cache_read":0,"cache_write":{}},"cost":0.0,"subscription_cost":0.0}
        })));
        app.home_click(crate::home::Spot::Pick(0));
        // A model is now present, so the selected workspace can start.
        app.home.launch.model = Some("test/model".to_owned());
        let lines = sent(app.on_enter());
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["command"], "start");
        assert_eq!(lines[0]["args"]["workspace"], "/remote/chosen");
    }
}

#[test]
fn compact_sends_its_instructions() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/compact  do x "));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "compact");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"instructions": "do x"}));
    assert_eq!(app.draft(), "");
    let lines = sent(enter(&mut app, "/compact"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "compact");
    assert_eq!(lines[0]["args"], json!({}));
}

#[test]
fn add_dir_sends_add_directory_with_the_path() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/add-dir shared"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "add_directory");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"path": "shared"}));
    assert_eq!(app.draft(), "");
}

#[test]
fn add_dir_without_a_path_shows_its_usage() {
    let mut app = attached();
    assert_eq!(enter(&mut app, "/add-dir"), Effect::None);
    assert_eq!(app.draft(), "/add-dir ");
    assert_eq!(
        app.notice(),
        Some("Add a folder after /add-dir, then press Enter.")
    );
}

#[test]
fn reload_rebuilds_renderer_and_installs_an_empty_replacement() {
    use std::sync::atomic::Ordering;
    let mut app = attached();
    let loader = crate::ext::tests::TestLoad::new("replacement");
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.extensions = Some(loader.clone());
        test_value
    });
    enter(&mut app, "/reload");
    assert_eq!(loader.calls.load(Ordering::SeqCst), 1); // One rebuild per /reload.
    assert!(matches!(
        app.handle.get().unwrap().fills_for(
            &crate::ext::SessionCtx {
                session_id: Some(contract::SessionId(SESSION.into())),
                halves: None
            },
            "ledger_row"
        ),
        crate::ext::SlotSelection::Draw { .. }
    ));
    assert!(app.notices().iter().any(|line|matches!(line,crate::app::NoticeLine::Notice{code,text,..} if *code == ErrorCode::ExtensionFailed && text.contains("load fixture notice"))));
    loader.enabled.store(false, Ordering::SeqCst);
    enter(&mut app, "/reload");
    assert_eq!(loader.calls.load(Ordering::SeqCst), 2);
    assert!(
        !app.handle.get().unwrap().fills("ledger_row"),
        "empty result replaces the old renderer"
    );
}

#[test]
fn each_reload_shows_the_input_box_notice_again_after_it_faded() {
    struct NotBuilt;
    impl crate::ext::Load for NotBuilt {
        fn load(&self) -> (std::rc::Rc<dyn crate::ext::Renderer>, Vec<(String, String)>) {
            let (renderer, _) = crate::ext::tests::TestLoad::new("box").load();
            let notice = crate::ext::INPUT_BOX_NOT_BUILT.to_owned();
            (renderer, vec![("extension_failed".into(), notice)])
        }
    }
    let shows = |app: &App| {
        app.notices().iter().any(|line| {
            matches!(line, crate::app::NoticeLine::Notice { text, .. }
                if text == crate::ext::INPUT_BOX_NOT_BUILT)
        })
    };
    let mut app = attached();
    let mut launch = crate::app::testkit::launch();
    launch.extensions = Some(std::sync::Arc::new(NotBuilt));
    app.set_home(launch);
    let now = contract::clock::Clock::now(&*fakes::clock::FakeClock::new());
    for reload in 0..2u64 {
        enter(&mut app, "/reload");
        assert!(shows(&app), "reload {reload}");
        let born = now + std::time::Duration::from_secs(reload * 60);
        app.sweep_notices(born);
        app.sweep_notices(born + crate::app::FADE);
        assert!(!shows(&app), "faded after reload {reload}");
    }
}

/// `/hooks` sends the no-argument session command and opens its swapped
/// view (`docs/invocation.md`, "What each command does").
#[test]
fn hooks_opens_its_view_and_queries_with_no_args() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/hooks"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "hooks");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0].get("args"), None);
    assert!(app.session_view_open(), "/hooks opens its swapped view");
}

#[test]
fn reload_sends_reload_without_args() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/reload"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "reload");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0].get("args"), None);
}

#[test]
fn a_successful_reload_shows_a_notice() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/reload"));
    let id = lines[0]["id"].clone();
    app.on_line(session_line(
        "reloaded",
        json!({"servers": {"kept": [], "restarted": [], "started": [], "stopped": []}, "extensions": []}),
    ));
    app.on_line(session_line("command_accepted", json!({"command_id": id})));
    assert_eq!(app.notices().len(), 1, "a successful /reload says nothing");
}

#[test]
fn a_rejected_reload_shows_only_its_refusal_notice() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/reload"));
    let id = lines[0]["id"].clone();
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id": id, "code": "busy", "message": "Busy."}),
    ));
    assert_eq!(app.notices().len(), 1);
    assert_eq!(app.notice(), Some("Busy."));
}

#[test]
fn sandbox_sends_its_enabled_bool() {
    for (text, enabled) in [
        ("/sandbox on", true),
        ("/sandbox ON", true),
        ("/sandbox  on ", true),
        ("/sandbox off", false),
        ("/sandbox Off", false),
    ] {
        let mut app = attached();
        let lines = sent(enter(&mut app, text));
        assert_eq!(lines.len(), 1, "{text}");
        assert_eq!(lines[0]["command"], "sandbox");
        assert_eq!(lines[0]["session_id"], SESSION);
        assert_eq!(lines[0]["args"], json!({"enabled": enabled}), "{text}");
        assert_eq!(app.draft(), "");
    }
}

#[test]
fn sandbox_without_on_or_off_shows_its_usage() {
    for text in ["/sandbox", "/sandbox ", "/sandbox maybe"] {
        let mut app = attached();
        let lines = sent(enter(&mut app, text));
        assert!(lines.is_empty(), "{text}");
        assert_eq!(app.draft(), "/sandbox ");
        assert_eq!(app.notice(), Some("/sandbox needs on or off."));
    }
}

#[test]
fn import_sends_import_without_args_when_bare() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "import");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({}));
}

#[test]
fn import_sends_its_source_when_named() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex "));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "import");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"source": "codex"}));
}

/// The open import report's title and item counts.
fn report_summary(app: &App) -> (String, usize, usize) {
    let report = app
        .import_report()
        .expect("an accepted import opens the report");
    (
        report.title().to_owned(),
        report.copied_count(),
        report.left_count(),
    )
}

#[test]
fn an_accepted_import_opens_one_report_and_adds_no_notices() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": ["alpha"],
                    "skills": ["lint"],
                    "commands": ["plan"],
                    "instructions": ["AGENTS.md"],
                },
                "left_behind": [{"item": "auth.json", "reason": "credentials are never imported"}],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 4, 1)
    );
    assert!(app.notices().is_empty());
    // Esc closes the report and leaves no notices behind.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(app.notices().is_empty());
}

#[test]
fn a_bare_accepted_import_reports_the_generic_title() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import"));
    let id = lines[0]["id"].clone();
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": ["alpha", "beta"],
                    "skills": ["lint"],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    // A bare `/import` covers both sources, so the title names neither.
    assert_eq!(report_summary(&app), ("Imported".to_owned(), 3, 0));
    assert!(app.notices().is_empty());
}

#[test]
fn an_empty_accepted_import_still_opens_the_report() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": [],
                    "skills": [],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 0, 0)
    );
    assert!(app.notices().is_empty());
}

#[test]
fn a_second_accept_for_the_same_import_changes_nothing() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let accepted = || {
        session_line(
            "command_accepted",
            json!({
                "command_id": id,
                "result": {
                    "imported": {
                        "mcp_servers": ["alpha"],
                        "skills": [],
                        "commands": [],
                        "instructions": [],
                    },
                    "left_behind": [],
                },
            }),
        )
    };
    assert!(app.on_line(accepted()).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    // The pending entry is consumed by the first answer, so a late or
    // duplicate answer finds nothing: the report stays as it was, even
    // when the late answer carries a different report.
    let late = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": [],
                    "skills": ["other", "another"],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(late).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.notices().is_empty());
    // An answer arriving after Esc changes nothing either.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(app.on_line(accepted()).is_empty());
    assert!(app.import_report().is_none());
    assert!(app.notices().is_empty());
}

/// One session envelope from a session other than [`SESSION`]: most
/// answers settle silently, never touching the screen, while an
/// accepted import opens its report.
fn other_session_line(kind: &str, payload: Value) -> Line {
    let mut line = session_line(kind, payload);
    if let Line::Session(envelope) = &mut line {
        envelope.session_id = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    }
    line
}

/// Results carrying no import report: a missing result, a null
/// A valid import `result`: one copied server, nothing left behind.
fn import_result() -> Value {
    json!({
        "imported": {
            "mcp_servers": ["alpha"],
            "skills": [],
            "commands": [],
            "instructions": [],
        },
        "left_behind": [],
    })
}

/// Results carrying no import report: a missing result, a null
/// one, a valid other command's result, and a shape no command
/// answers with (which fails the typed accept parse).
fn malformed_results() -> [Value; 4] {
    [
        json!({}),
        json!({"result": null}),
        json!({"result": {"tools": []}}),
        json!({"result": {"unrelated": true}}),
    ]
}

#[test]
fn an_accept_for_another_session_opens_the_report() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let report = || {
        json!({
            "command_id": id,
            "result": import_result(),
        })
    };
    // An accept arriving on another session opens the report there:
    // the answer settles the pending entry whatever surface shows.
    assert!(
        app.on_line(other_session_line("command_accepted", report()))
            .is_empty()
    );
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.notices().is_empty());
    // Esc closes the report; a duplicate accept back in the session
    // finds no pending entry, so it opens nothing and adds no notice.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(
        app.on_line(session_line("command_accepted", report()))
            .is_empty()
    );
    assert!(app.import_report().is_none());
    assert!(app.notices().is_empty());
}

#[test]
fn a_malformed_accepted_import_adds_one_notice_and_opens_no_report() {
    // Each stub carries no import report (see `malformed_results`).
    let stubs = malformed_results();
    for stub in &stubs {
        let mut app = attached();
        let lines = sent(enter(&mut app, "/import codex"));
        let id = lines[0]["id"].clone();
        let mut payload = stub.clone();
        payload["command_id"] = id.clone();
        if payload["result"] == json!({"unrelated": true}) {
            // The foreign shape fails the typed accept parse, so the
            // settle reads the raw payload.
            assert!(
                serde_json::from_value::<contract::events::CommandAccepted>(payload.clone())
                    .is_err()
            );
        }
        assert!(
            app.on_line(session_line("command_accepted", payload))
                .is_empty()
        );
        // One notice naming the refusal, no report, and the pending
        // entry closes: a later valid accept for the id changes
        // nothing and adds nothing.
        assert_eq!(app.notices().len(), 1);
        assert_eq!(app.notice(), Some("rejected"));
        assert!(app.import_report().is_none());
        assert!(app.outbox.pending.is_empty());
        let late = session_line(
            "command_accepted",
            json!({"command_id": id, "result": import_result()}),
        );
        assert!(app.on_line(late).is_empty());
        assert!(app.import_report().is_none());
        assert_eq!(app.notices().len(), 1);
    }
}

#[test]
fn a_malformed_accept_for_another_session_adds_one_notice() {
    let stubs = malformed_results();
    for stub in &stubs {
        let mut app = attached();
        let lines = sent(enter(&mut app, "/import codex"));
        let id = lines[0]["id"].clone();
        let mut payload = stub.clone();
        payload["command_id"] = id.clone();
        assert!(
            app.on_line(other_session_line("command_accepted", payload))
                .is_empty()
        );
        assert_eq!(app.notices().len(), 1);
        assert_eq!(app.notice(), Some("rejected"));
        assert!(app.import_report().is_none());
        assert!(app.outbox.pending.is_empty());
    }
}

#[test]
fn an_accept_after_going_home_opens_the_report() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    app.go_home();
    let accepted = session_line(
        "command_accepted",
        json!({"command_id": id, "result": import_result()}),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.notices().is_empty());
    assert!(app.outbox.pending.is_empty());
}

#[test]
fn opening_the_report_closes_the_slash_panel() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    type_text(&mut app, "/");
    assert!(app.completions().is_some());
    let accepted = session_line(
        "command_accepted",
        json!({"command_id": id, "result": import_result()}),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    // Esc closes the report and leaves no panel behind; the draft
    // is untouched.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    assert_eq!(app.draft(), "/");
}

#[test]
fn opening_the_report_closes_the_at_panel() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    assert_eq!(app.on_key(Key::Char('@'), now()), Effect::ListFiles);
    app.on_files(app.generation(), Ok(vec!["a.rs".to_owned()]));
    assert!(app.completions().is_some());
    assert!(app.files_open());
    let accepted = session_line(
        "command_accepted",
        json!({"command_id": id, "result": import_result()}),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    assert_eq!(app.draft(), "@");
}

#[test]
fn opening_the_report_closes_the_theme_panel() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    type_text(&mut app, "/theme ");
    assert!(app.completions().is_some());
    let accepted = session_line(
        "command_accepted",
        json!({"command_id": id, "result": import_result()}),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(
        report_summary(&app),
        ("Imported from Codex".to_owned(), 1, 0)
    );
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.import_report().is_none());
    assert!(app.completions().is_none());
    assert!(!app.files_open());
    assert_eq!(app.draft(), "/theme ");
}

#[test]
fn a_rejected_import_adds_one_notice_and_opens_no_report() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": id, "code": "invalid_arguments", "message": "No."}),
    );
    assert!(app.on_line(rejected).is_empty());
    // A failed import is one notice, as any failed command is.
    assert!(app.import_report().is_none());
    assert_eq!(app.notice(), Some("No."));
    // The rejection drops the pending entry, so a late accept for the
    // id changes nothing.
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": ["alpha"],
                    "skills": [],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    assert!(app.import_report().is_none());
}

#[test]
fn a_reject_for_another_session_drops_the_import_source() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    // A reject arriving after leaving the session opens no report.
    // Its pending entry goes through the unchanged refused path, so
    // a later accept back in the session opens no stale report.
    let rejected = other_session_line(
        "command_rejected",
        json!({"command_id": id, "code": "invalid_arguments", "message": "No."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert!(app.import_report().is_none());
    assert_eq!(app.notice(), Some("No."));
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": ["alpha"],
                    "skills": [],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    assert!(app.import_report().is_none());
    // The late accept adds nothing to the refusal's one notice.
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn report_keys_keep_the_held_conversation_position() {
    let mut app = attached();
    app.set_size(80, 24);
    // One durable row for the held anchor to name.
    let held = Line::Session({
        crate::app::testkit::envelope_with_metadata(
            contract::events::EventKind::TurnStarted,
            contract::SessionId(SESSION.to_owned()),
            0,
            None,
            None,
            Some(contract::Seq(0)),
            json!({"input": [{"type": "message", "source": "driver",
                        "content": [{"type": "text", "text": "hi"}]}]})
            .as_object()
            .cloned()
            .unwrap_or_default(),
        )
    });
    // The replayed start asks `commands` again; answering with no rows
    // leaves the held row to the anchor below.
    let asked = app.on_line(held);
    // `docs/tui.md`, "Slash commands": one `commands` request per `turn_started` (`docs/testing.md`, "Event streams").
    assert_eq!(asked.len(), 1);
    let asked: Value = serde_json::from_str(&asked[0]).unwrap_or_default();
    assert_eq!(asked["command"], "commands");
    let answer = session_line(
        "command_accepted",
        json!({"command_id": asked["id"], "result": {"commands": []}}),
    );
    assert!(app.on_line(answer).is_empty());
    app.screen.pages_mut().hold_anchor(
        &contract::SessionId(SESSION.to_owned()),
        contract::Seq(0),
        0,
    );
    // The open report's keys scroll it without discarding the held
    // position: the anchor reset runs only past the report's keys.
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let accepted = session_line(
        "command_accepted",
        json!({
            "command_id": id,
            "result": {
                "imported": {
                    "mcp_servers": ["alpha"],
                    "skills": [],
                    "commands": [],
                    "instructions": [],
                },
                "left_behind": [],
            },
        }),
    );
    assert!(app.on_line(accepted).is_empty());
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert!(
        app.screen.pages_mut().anchored_row().is_some(),
        "report keys keep the held position"
    );
}

#[test]
fn a_rejected_import_keeps_the_existing_notice_path() {
    // An unknown source is refused locally with the hub's message:
    // nothing goes out, the draft stays, and one notice shows.
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import vim"));
    assert!(lines.is_empty());
    assert!(app.outbox.pending.is_empty());
    assert_eq!(app.draft(), "/import vim");
    assert_eq!(
        app.notice(),
        Some("`source` must be `claude-code` or `codex`.")
    );
    assert!(
        notice_with(
            &app,
            ErrorCode::InvalidArguments,
            "`source` must be `claude-code` or `codex`."
        ),
        "the refusal carries the hub's code and message"
    );
}

#[test]
fn a_rejected_compaction_returns_its_draft_with_the_notice() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/compact do x"));
    let id = lines[0]["id"].clone();
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": id, "code": "busy", "message": "Busy."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.draft(), "/compact do x");
    assert_eq!(app.notice(), Some("Busy."));
}

#[test]
fn a_command_with_no_session_says_so() {
    for command in [
        "/compact x",
        "/name x",
        "/reload",
        "/import",
        "/import codex",
        "/close",
    ] {
        let mut app = connected();
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.notice(), Some("No session on screen."), "{command}");
        assert_eq!(app.draft(), "", "{command}");
    }
}

/// Whether the notices hold `text` under `code`.
fn notice_with(app: &App, code: ErrorCode, text: &str) -> bool {
    app.notices().iter().any(|notice| {
        matches!(notice, crate::app::NoticeLine::Notice { code: got, text: message, .. } if *got == code && message == text)
    })
}

/// A `session_started` recording `workspace` as its root, with no
/// worktree: the fold `run_pwd` reads.
fn started_with_workspace(workspace: &str) -> crate::link::Line {
    session_line(
        "session_started",
        json!({
            "workspace": workspace,
            "variables": {"path": "", "names": [], "source": "inherited"},
        }),
    )
}

/// `/pwd` shows the attached session's recorded workspace root, and
/// `/cwd` shows the same: the absolute root from `session_started`,
/// which differs here from the launch path. The draft clears, the
/// notice carries the `workspace` code, and nothing is sent
/// (`docs/tui.md`, "Slash commands").
#[test]
fn pwd_shows_the_recorded_session_workspace() {
    for command in ["/pwd", "/cwd"] {
        let mut app = attached();
        app.on_line(started_with_workspace("/worktree"));
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        assert!(
            notice_with(&app, ErrorCode::Workspace, "/worktree"),
            "{command}"
        );
        assert!(app.outbox.pending.is_empty(), "{command}");
    }
}

/// `/pwd` on home shows the no-session notice, and clears the draft
/// (`docs/tui.md`, "Slash commands").
#[test]
fn pwd_on_home_shows_no_session() {
    for command in ["/pwd", "/cwd"] {
        let mut app = connected();
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        assert!(
            notice_with(&app, ErrorCode::SessionNotFound, "No session on screen."),
            "{command}"
        );
    }
}

/// `/pwd` with the link down still shows the recorded workspace: the
/// root is already folded, so nothing needs sending
/// (`docs/tui.md`, "Slash commands").
#[test]
fn pwd_with_the_link_down_shows_the_recorded_workspace() {
    for command in ["/pwd", "/cwd"] {
        let mut app = attached();
        app.on_line(started_with_workspace("/worktree"));
        app.disconnected();
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        assert!(
            notice_with(&app, ErrorCode::Workspace, "/worktree"),
            "{command}"
        );
        assert!(app.outbox.pending.is_empty(), "{command}");
    }
}

/// `/pwd` typed before the attached session's `session_started` folds
/// waits for that fold: no notice yet, then the recorded root, never
/// the no-session notice (`docs/tui.md`, "Slash commands").
#[test]
fn pwd_before_the_first_fold_shows_on_session_started() {
    for command in ["/pwd", "/cwd"] {
        let mut app = attached();
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        assert!(app.notices().is_empty(), "{command}");
        assert!(app.pwd_pending, "{command}");
        // A later line of another kind leaves the notice waiting.
        app.on_line(session_line(
            "session_status",
            json!({
                "name": "work", "workspace": "/worktree", "project": "p",
                "state": "idle", "started": 0, "calls": 0, "since": 0,
                "spend": {"tokens": {"input": 0, "cache_read": 0,
                    "cache_write": {}, "output": 0},
                    "cost": 0.0, "subscription_cost": 0.0},
                "model": "test/model", "delegates": 0, "jobs": 0, "clients": 0,
            }),
        ));
        assert!(app.notices().is_empty(), "{command}");
        assert!(app.pwd_pending, "{command}");
        app.on_line(started_with_workspace("/worktree"));
        assert!(!app.pwd_pending, "{command}");
        assert!(
            notice_with(&app, ErrorCode::Workspace, "/worktree"),
            "{command}"
        );
        assert!(
            !notice_with(&app, ErrorCode::SessionNotFound, "No session on screen."),
            "{command}"
        );
    }
}

/// Folding `session_started` with no `/pwd` waiting shows no workspace
/// notice: the fold alone is silent, and the root is still recorded
/// (`docs/tui.md`, "Slash commands").
#[test]
fn session_started_without_a_waiting_pwd_stays_silent() {
    let mut app = attached();
    app.on_line(started_with_workspace("/worktree"));
    assert!(!app.pwd_pending);
    assert!(app.notices().is_empty());
    assert_eq!(app.panel_state().workspace(), Some("/worktree"));
}

/// Switching sessions drops the old session's recorded root: `/pwd`
/// waits for the new session's `session_started` instead of showing
/// the old root, then shows the new one (`docs/tui.md`,
/// "Slash commands").
#[test]
fn pwd_after_a_switch_waits_for_the_new_sessions_root() {
    for command in ["/pwd", "/cwd"] {
        let mut app = attached();
        app.on_line(started_with_workspace("/old"));
        app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
        assert_eq!(app.panel_state().workspace(), None);
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        assert!(app.notices().is_empty(), "{command}");
        assert!(app.pwd_pending, "{command}");
        app.on_line(other_session_line(
            "session_started",
            json!({
                "workspace": "/new",
                "variables": {"path": "", "names": [], "source": "inherited"},
            }),
        ));
        assert!(!app.pwd_pending, "{command}");
        assert!(notice_with(&app, ErrorCode::Workspace, "/new"), "{command}");
        assert!(
            !notice_with(&app, ErrorCode::Workspace, "/old"),
            "{command}"
        );
    }
}

/// Detaching or switching the session cancels a waiting `/pwd`: the
/// old session's later fold shows nothing
/// (`docs/tui.md`, "Slash commands").
#[test]
fn pwd_pending_cancels_on_detach_or_switch() {
    let mut app = attached();
    assert_eq!(enter(&mut app, "/pwd"), Effect::None);
    assert!(app.pwd_pending);
    app.go_home();
    assert!(!app.pwd_pending);

    let mut app = attached();
    assert_eq!(enter(&mut app, "/pwd"), Effect::None);
    assert!(app.pwd_pending);
    app.attach(contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned()));
    assert!(!app.pwd_pending);
    app.on_line(other_session_line(
        "session_started",
        json!({
            "workspace": "/elsewhere",
            "variables": {"path": "", "names": [], "source": "inherited"},
        }),
    ));
    assert!(app.notices().is_empty());
}

#[test]
fn a_command_with_the_link_down_keeps_its_draft() {
    for command in [
        "/compact x",
        "/name x",
        "/reload",
        "/import",
        "/import codex",
        "/close",
    ] {
        let mut app = attached();
        app.disconnected();
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.draft(), command, "{command}");
        assert!(app.session().is_some(), "{command}");
    }
}

#[test]
fn close_while_idle_sends_close_and_goes_home() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/close"));
    let commands: Vec<&Value> = lines.iter().map(|line| &line["command"]).collect();
    assert_eq!(commands, [&json!("close")]);
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"now": true}));
    assert_eq!(app.session(), None);
}

#[test]
fn a_rejected_close_gives_only_its_notice_on_the_home_draft() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/close"));
    let rejected = contract::HubLine {
        kind: contract::HubEventKind::CommandRejected,
        ts: 0,
        schema_version: contract::SCHEMA_VERSION,
        payload: json!({"command_id": lines[0]["id"], "code": "busy", "message": "Busy."})
            .as_object()
            .cloned()
            .unwrap_or_default(),
    };
    assert!(app.on_line(Line::Hub(rejected)).is_empty());
    assert_eq!(app.draft(), "");
    assert_eq!(app.notice(), Some("Busy."));
}

#[test]
fn close_during_a_turn_sends_only_close_with_now() {
    let mut app = attached();
    turn_starts(&mut app);
    let lines = sent(enter(&mut app, "/close"));
    let commands: Vec<&Value> = lines.iter().map(|line| &line["command"]).collect();
    assert_eq!(commands, [&json!("close")]);
    assert!(lines.iter().all(|line| line["session_id"] == SESSION));
    assert_eq!(lines[0]["args"], json!({"now": true}));
    assert_eq!(app.session(), None);
    assert!(app.lines().is_empty());
}

#[test]
fn quit_quits() {
    let mut app = connected();
    assert_eq!(enter(&mut app, "/quit"), Effect::Quit);
}

#[test]
fn home_and_new_return_to_the_screen_before_a_session() {
    for command in ["/home", "/new"] {
        let mut app = attached();
        answer_commands(&mut app, &["tdd"]);
        turn_starts(&mut app);
        app.set_size(80, 3);
        app.on_key(Key::PageUp, now());
        assert_eq!(enter(&mut app, command), Effect::None, "{command}");
        assert_eq!(app.session(), None, "{command}");
        assert!(app.lines().is_empty(), "{command}");
        assert_eq!(app.top(), None, "{command}");
        assert_eq!(app.draft(), "", "{command}");
        // The old session's skills are gone with it: `/td` finds
        // nothing, so the panel holds only its dim row.
        type_text(&mut app, "/td");
        let completions = app.completions().expect("the dim row shows");
        assert_eq!(completions.lines(), ["no matches"], "{command}");
        assert_eq!(completions.selected, None, "{command}");
        app.on_key(Key::Esc, now());
        app.on_key(Key::CtrlC, now());
        // The next Enter starts a new session.
        let lines = sent(enter(&mut app, "hi"));
        assert_eq!(lines.len(), 1, "{command}");
        assert_eq!(lines[0]["command"], "start", "{command}");
    }
}

#[test]
fn home_while_start_is_pending_only_clears_the_draft() {
    let mut app = connected();
    let lines = sent(enter(&mut app, "hi"));
    assert_eq!(lines[0]["command"], "start");
    assert_eq!(enter(&mut app, "/home"), Effect::None);
    assert_eq!(app.draft(), "");
    // Still waiting on that `start`: Enter sends nothing and keeps the
    // draft, where the screen before a session would send `start`.
    assert_eq!(enter(&mut app, "again"), Effect::None);
    assert_eq!(app.draft(), "again");
}

#[test]
fn an_unknown_command_is_refused_with_its_draft_kept() {
    let mut app = attached();
    assert_eq!(enter(&mut app, "/foo bar"), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /foo. Type / for the list.")
    );
    assert_eq!(app.draft(), "/foo bar");
    // During a turn the same refusal holds: nothing is steered.
    turn_starts(&mut app);
    app.on_key(Key::CtrlC, now());
    assert_eq!(enter(&mut app, "/foo"), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /foo. Type / for the list.")
    );
    assert_eq!(app.draft(), "/foo");
}

#[test]
fn a_first_word_with_another_slash_is_a_message() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/usr/bin/env"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(lines[0]["args"]["content"][0]["text"], "/usr/bin/env");
    assert_eq!(app.draft(), "");
    // During a turn it steers, like any other message.
    turn_starts(&mut app);
    let lines = sent(enter(&mut app, "/usr/bin/env --help"));
    assert_eq!(lines[0]["command"], "steer");
    assert_eq!(
        lines[0]["args"]["content"][0]["text"],
        "/usr/bin/env --help"
    );
    assert_eq!(app.draft(), "");
}

#[test]
fn an_unknown_slash_with_an_image_is_refused_with_both_kept() {
    let mut app = attached();
    type_text(&mut app, "/foo bar");
    paste_image(&mut app);
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /foo. Type / for the list.")
    );
    // The kept text carries the pasted image's label, as expanded drafts do.
    assert_eq!(app.draft(), "/foo bar[Image #1]");
    assert!(app.draft.has_image());
}

#[test]
fn an_unknown_slash_with_a_mid_word_image_names_the_typed_word() {
    // The image sits inside the first word: the refusal names the
    // typed word, not the word the image label splits.
    let mut app = attached();
    type_text(&mut app, "/fo");
    // Esc closes the open `/` panel, so the paste reaches the draft.
    app.on_key(Key::Esc, now());
    paste_image(&mut app);
    type_text(&mut app, "o bar");
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /foo. Type / for the list.")
    );
    assert_eq!(app.draft(), "/fo[Image #1]o bar");
    assert!(app.draft.has_image());
}

#[test]
fn home_refuses_an_unknown_slash_and_keeps_its_built_ins() {
    let mut app = connected();
    assert_eq!(enter(&mut app, "/nosuch"), Effect::None);
    assert_eq!(
        app.notice(),
        Some("Unknown command /nosuch. Type / for the list.")
    );
    assert_eq!(app.draft(), "/nosuch");
    // A built-in still runs on home.
    app.on_key(Key::CtrlC, now());
    assert_eq!(enter(&mut app, "/quit"), Effect::Quit);
}

#[test]
fn an_unrelated_direct_key_does_not_arm_ctrl_c() {
    let mut app = connected();
    assert_eq!(app.on_key(Key::Char('x'), now()), Effect::None);
    assert_eq!(app.draft(), "x");
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(app.draft(), "");
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::Quit);
}

#[test]
fn clearing_a_draft_does_not_arm_the_next_direct_ctrl_c() {
    let mut app = connected();
    type_text(&mut app, "draft");

    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(app.draft(), "");
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::Quit);
}

#[test]
fn ctrl_c_twice_quits_through_the_clear_question() {
    let mut app = attached();
    app.open_clear(
        contract::SessionId(SESSION.to_owned()),
        "session".to_owned(),
        "start".to_owned(),
    );
    let at = now();

    assert_eq!(app.on_key(Key::CtrlC, at), Effect::None);
    assert_eq!(app.on_key(Key::CtrlC, at), Effect::Quit);
}

#[test]
fn start_carries_no_content() {
    let mut app = App::new(PathBuf::from("/w"));
    // A home with a model chosen, so Enter sends a `start` instead of
    // opening the model picker.
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: String::new(),
            git: false,
        };
        test_value.model = Some("test/model".to_owned());
        test_value
    });
    // Held before `hub_hello`, sent after it.
    assert_eq!(enter(&mut app, "hi"), Effect::None);
    let hello = hub_line("hub_hello", json!({}));
    let lines: Vec<Value> = app
        .on_line(hello)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // The held `start` goes first, then home's startup reads.
    assert_eq!(
        lines
            .iter()
            .map(|line| line["command"].clone())
            .collect::<Vec<_>>(),
        [json!("start"), json!("feed"), json!("recent")]
    );
    assert_eq!(
        lines[0]["args"],
        json!({"overrides": ["reviewer.enabled=true"], "workspace": "/w"})
    );
}

#[test]
fn an_accepted_start_subscribes_then_prompts() {
    let mut app = connected();
    let lines = start_accepted(&mut app);
    let commands: Vec<&Value> = lines.iter().map(|line| &line["command"]).collect();
    assert_eq!(
        commands,
        [&json!("subscribe"), &json!("commands"), &json!("prompt")]
    );
    assert_eq!(lines[0]["args"]["level"], "full");
    assert_eq!(lines[2]["session_id"], SESSION);
    assert_eq!(
        lines[2]["args"],
        json!({"content": [{"type": "text", "text": "hi"}]})
    );
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn a_rejected_first_prompt_returns_its_text() {
    let mut app = connected();
    let lines = start_accepted(&mut app);
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": lines[2]["id"], "code": "busy", "message": "Busy."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.notice(), Some("Busy."));
    assert_eq!(app.draft(), "hi");
}

#[test]
fn a_rejected_start_still_returns_its_text() {
    let mut app = connected();
    let lines = sent(enter(&mut app, "hi"));
    let rejected = hub_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "invalid_arguments", "message": "No."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.notice(), Some("No."));
    assert_eq!(app.draft(), "hi");
    assert_eq!(app.session(), None);
}

#[test]
fn a_slash_draft_with_an_image_is_a_prompt() {
    // E1: "/name x" would name the session, but an image makes it a prompt.
    let mut app = attached();
    type_text(&mut app, "/name x");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(
        lines[0]["args"],
        json!({"content": [{"type": "text", "text": "/name x"}, image_part()]})
    );
}

#[test]
fn a_bang_draft_with_an_image_is_a_prompt() {
    // E2: "!echo hi" would run a shell command, but an image makes it a
    // prompt.
    let mut app = attached();
    type_text(&mut app, "!echo hi");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(
        lines[0]["args"],
        json!({"content": [{"type": "text", "text": "!echo hi"}, image_part()]})
    );
}

#[test]
fn an_image_only_draft_sends_one_image_part() {
    // E3.
    let mut app = attached();
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(lines[0]["args"], json!({"content": [image_part()]}));
}

#[test]
fn a_first_prompt_carries_the_image() {
    // E4: the draft sent before a session starts rides the first prompt.
    let mut app = connected();
    type_text(&mut app, "look");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "start");
    let accepted = hub_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": {"session_id": SESSION}}),
    );
    let out: Vec<Value> = app
        .on_line(accepted)
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert_eq!(out.len(), 3);
    assert_eq!(out[2]["command"], "prompt");
    assert_eq!(
        out[2]["args"],
        json!({"content": [{"type": "text", "text": "look"}, image_part()]})
    );
}

#[test]
fn a_busy_session_gets_the_image_as_steer() {
    // E5.
    let mut app = attached();
    turn_starts(&mut app);
    type_text(&mut app, "look");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "steer");
    assert_eq!(
        lines[0]["args"],
        json!({"content": [{"type": "text", "text": "look"}, image_part()]})
    );
}

#[test]
fn a_rejected_prompt_returns_its_image() {
    // E6: the draft comes back with its image, the cursor at its end.
    let mut app = attached();
    type_text(&mut app, "look");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "busy", "message": "Busy."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.draft(), "look[Image #1]");
    assert_eq!(app.on_key(Key::Char('!'), now()), Effect::None);
    assert_eq!(app.draft(), "look[Image #1]!");
}

#[test]
fn an_unwritten_prompt_returns_its_image() {
    // E7: a prompt never written returns its image too.
    let mut app = attached();
    type_text(&mut app, "look");
    paste_image(&mut app);
    let Effect::Send(lines) = app.on_key(Key::Enter, now()) else {
        panic!("Enter sends the prompt");
    };
    app.write_failed(&lines);
    assert_eq!(app.draft(), "look[Image #1]");
}

#[test]
fn close_with_a_running_job_and_delegate_sends_one_close_with_now() {
    let mut app = attached();
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_1", "description": "build", "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "job_started",
        json!({"job_id": "j_2", "description": "review", "output_path": "/tmp/out"}),
    ));
    app.on_line(session_line(
        "delegate_started",
        json!({"job_id": "j_2",
            "delegate_session_id": "s_dddddddddddddddd",
            "harness": "fiber", "model": "test/model", "workspace": "/w"}),
    ));
    // The delegate's view is open: `/close` closes it with the parent.
    let _ = app.open_item(&contract::JobId("j_2".to_owned()));
    assert!(app.item_open());
    let lines = sent(enter(&mut app, "/close"));
    let commands: Vec<&Value> = lines.iter().map(|line| &line["command"]).collect();
    assert_eq!(commands, [&json!("close")]);
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"now": true}));
    assert_eq!(app.session(), None);
    assert!(!app.item_open());
    assert!(app.lines().is_empty());
}

#[test]
fn an_extension_command_sends_command_with_text() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "deploy", "description": "Deploys.", "argument_hint": "[env]",
            "tag": "acme", "extension": true}]),
    );
    let lines = sent(enter(&mut app, "/deploy now"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "command");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"name": "deploy", "text": "now"}));
    let lines = sent(enter(&mut app, "/deploy"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "command");
    assert_eq!(lines[0]["args"], json!({"name": "deploy"}));
    assert!(lines[0]["args"].get("text").is_none());
}

#[test]
fn an_extension_command_sends_command_during_a_turn() {
    let mut app = attached();
    let rows =
        json!([{"name": "deploy", "description": "Deploys.", "tag": "acme", "extension": true}]);
    answer_rows(&mut app, rows.clone());
    // The turn's answer keeps the rows: `/deploy` still dispatches.
    turn_starts_with(&mut app, rows);
    let lines = sent(enter(&mut app, "/deploy now"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "command");
    assert_eq!(lines[0]["args"], json!({"name": "deploy", "text": "now"}));
}

#[test]
fn an_extension_model_takes_the_built_in_slot_and_dispatch() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "model", "description": "Picks a fast model.", "argument_hint": "[speed]",
            "tag": "acme", "extension": true}]),
    );
    type_text(&mut app, "/model");
    let rows = shown(&app);
    assert_eq!(
        rows.first().cloned(),
        Some("/model [speed]  Picks a fast model.  acme".to_owned()),
        "{rows:?}"
    );
    assert!(
        rows.iter()
            .all(|row| *row != "/model  Opens the model picker.  command"),
        "{rows:?}"
    );
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "command");
    assert_eq!(lines[0]["args"], json!({"name": "model"}));
    assert!(app.keymap().is_none());
}

#[test]
fn a_skill_named_like_a_built_in_keeps_the_built_in() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "model", "description": "The model skill.", "tag": "skill"}]),
    );
    let lines = sent(enter(&mut app, "/model"));
    assert_eq!(lines.len(), 0);
    assert!(app.model_picker_open());
}

#[test]
fn rewind_opens_the_rewind_view_and_asks_history() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/rewind"));
    assert_eq!(app.draft(), "");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "history");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({}));
    let frame = app.session_view_screen(80).expect("the view is open");
    assert_eq!(frame.title, "Rewind");
    assert_eq!(frame.command, "/rewind");
}

/// A message entered while `/fork` waits for its answer never goes to
/// the original session: it is held for the new one (`docs/tui.md`,
/// "Rewind").
#[test]
fn a_message_sent_while_fork_is_pending_never_reaches_the_original() {
    let mut app = attached();
    assert_eq!(sent(enter(&mut app, "/fork")).len(), 1);
    let lines = sent(enter(&mut app, "after the fork"));
    assert!(
        lines.iter().all(|line| line["session_id"] != SESSION),
        "{lines:?}"
    );
}

/// `/fork` sends `rewind` with `at_end`, opening no view: the terminal
/// switches to the new session on its answer (`docs/tui.md`, "Rewind").
#[test]
fn fork_sends_rewind_with_at_end_and_opens_no_view() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    assert_eq!(app.draft(), "");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "rewind");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"at_end": true}));
    assert!(app.session_view_screen(80).is_none());
}

#[test]
fn fork_ignores_trailing_text_and_clears_the_draft() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork later words"));
    assert_eq!(app.draft(), "");
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "rewind");
    assert_eq!(lines[0]["args"], json!({"at_end": true}));
}

#[test]
fn fork_on_home_sends_nothing_with_the_no_session_notice() {
    let mut app = connected();
    assert_eq!(enter(&mut app, "/fork"), Effect::None);
    assert_eq!(app.draft(), "");
    assert_eq!(app.notice(), Some("No session on screen."));
}

#[test]
fn fork_accept_attaches_to_the_new_session() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let answered = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    let answered: Vec<Value> = answered
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // The new session is subscribed full and asked its commands: each
    // required line is present, with no pinned total.
    // (`docs/invocation.md`, "Driver commands": `subscribe` is the first
    // command on every connection to a session; `docs/tui.md`, "Slash
    // commands": the terminal sends `commands` when it attaches to a
    // session.)
    assert!(answered.iter().any(|line| line["command"] == "subscribe"
        && line["session_id"] == NEW
        && line["args"] == json!({"level": "full"})));
    assert!(
        answered
            .iter()
            .any(|line| line["command"] == "commands" && line["session_id"] == NEW)
    );
    // The terminal attaches to the new session; no view opens.
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(NEW));
    assert!(app.session_view_screen(80).is_none());
}

/// The exact `/fork` refusal for an end-of-log point that is not a step
/// boundary: the session ends in a tool call with no recorded result.
const FORK_NOT_STEP_BOUNDARY: &str = "The session ends in a tool call with no recorded result, so it cannot be forked. Rewind to an earlier point instead.";

#[test]
fn fork_refused_not_step_boundary_shows_the_ruled_notice() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let answered = app.on_line(session_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "not_step_boundary", "message": "Line 4 is not a step boundary."}),
    ));
    assert!(answered.is_empty());
    assert_eq!(app.notice(), Some(FORK_NOT_STEP_BOUNDARY));
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    // The refusal clears the fork: retrying sends again.
    let retry = sent(enter(&mut app, "/fork"));
    assert_eq!(retry.len(), 1);
    assert_eq!(retry[0]["args"], json!({"at_end": true}));
    assert_ne!(retry[0]["id"], lines[0]["id"]);
}

#[test]
fn fork_refused_otherwise_shows_the_rejection_message() {
    for (code, message) in [
        ("busy", "busy happened"),
        ("session_held", "session_held happened"),
        ("delegate_session", "delegate_session happened"),
    ] {
        let mut app = attached();
        let lines = sent(enter(&mut app, "/fork"));
        let answered = app.on_line(session_line(
            "command_rejected",
            json!({"command_id": lines[0]["id"], "code": code, "message": message}),
        ));
        assert!(answered.is_empty(), "{code}");
        assert_eq!(app.notice(), Some(message), "{code}");
        assert_eq!(
            app.session().map(|session| session.0.as_str()),
            Some(SESSION),
            "{code}"
        );
    }
}

#[test]
fn fork_accept_and_refusal_survive_opening_another_view() {
    // Acceptance attaches after another view opened and reset the
    // rewind view.
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let history = sent(app.open_session_view(SessionView::Rewind));
    assert_eq!(history.len(), 1);
    assert_eq!(history[0]["command"], "history");
    let answered = app.on_line(session_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": {"new_session_id": NEW}}),
    ));
    // Acceptance still attaches after another view opened: the required
    // attach lines are present, with no pinned total.
    // (`docs/invocation.md`, "Driver commands": `subscribe` is the first
    // command on every connection; `docs/tui.md`, "Slash commands": the
    // terminal sends `commands` when it attaches.)
    let answered: Vec<Value> = answered
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(
        answered
            .iter()
            .any(|line| line["command"] == "subscribe" && line["session_id"] == NEW)
    );
    assert!(
        answered
            .iter()
            .any(|line| line["command"] == "commands" && line["session_id"] == NEW)
    );
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(NEW));
    // Refusal shows its notice after another view opened: the rewind
    // view's button never stands in for the fork.
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let history = sent(app.open_session_view(SessionView::Rewind));
    assert_eq!(history.len(), 1);
    let answered = app.on_line(session_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "not_step_boundary", "message": "Line 4 is not a step boundary."}),
    ));
    assert!(answered.is_empty());
    assert_eq!(app.notice(), Some(FORK_NOT_STEP_BOUNDARY));
    // The fork cleared: closing the view and retrying sends again.
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(app.session_view_screen(80).is_none());
    let retry = sent(enter(&mut app, "/fork"));
    assert_eq!(retry.len(), 1);
}

#[test]
fn read_only_fork_picker_sends_hub_fork_for_the_selected_workspace() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    assert_eq!(
        app.read_only_picker_screen().map(|screen| screen.recents),
        Some(vec!["/w".to_owned()]),
        "the read-only picker offers the launch workspace",
    );
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "fork");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(lines[0]["args"], json!({"workspace": "/w"}));
}

#[test]
fn read_only_fork_accept_attaches_to_the_child() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    let answered = app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": {"session_id": NEW}}),
    ));
    let answered: Vec<Value> = answered
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    assert!(answered.iter().any(|line| line["command"] == "subscribe"
        && line["session_id"] == NEW
        && line["args"] == json!({"level": "full"})));
    assert!(
        answered
            .iter()
            .any(|line| line["command"] == "commands" && line["session_id"] == NEW)
    );
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(NEW));
}

#[test]
fn read_only_fork_opens_the_child_the_hub_names() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    // The hub answers `fork` with `CommandResult::Start`.
    let result = serde_json::to_value(contract::events::CommandResult::Start {
        session_id: contract::SessionId(NEW.to_owned()),
    })
    .unwrap_or_default();
    app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"], "result": result}),
    ));
    assert_eq!(app.session().map(|session| session.0.as_str()), Some(NEW));
}

#[test]
fn read_only_fork_sends_one_fork_while_one_waits() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    assert_eq!(lines.len(), 1);
    let _listing = app.home_click(crate::home::Spot::Workspace);
    assert_eq!(app.home_click(crate::home::Spot::Pick(0)), Effect::None);
}

#[test]
fn read_only_fork_never_written_can_be_picked_again() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let Effect::SendTracked(unsent) = app.home_click(crate::home::Spot::Pick(0)) else {
        panic!("the pick sends a tracked fork");
    };
    app.write_failed_tracked(&unsent);
    app.on_line(hub_line(
        "hub_hello",
        json!({"schema_version": contract::SCHEMA_VERSION}),
    ));
    // The reconnect replays the source read only.
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    assert_eq!(sent(app.home_click(crate::home::Spot::Pick(0))).len(), 1);
}

#[test]
fn read_only_fork_answer_is_not_sent_again_on_reconnect() {
    for (kind, fields) in [
        ("command_accepted", json!({"result": {"session_id": NEW}})),
        (
            "command_rejected",
            json!({"code": "busy", "message": "start failed"}),
        ),
    ] {
        let mut app = attached();
        app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
        let _listing = app.home_click(crate::home::Spot::Workspace);
        let Effect::SendTracked(forks) = app.home_click(crate::home::Spot::Pick(0)) else {
            panic!("the pick sends a tracked fork");
        };
        app.outbox.wrote(&forks[0].line);
        assert!(app.outbox.is_kept(&forks[0].id.0));
        let mut payload = fields;
        payload["command_id"] = json!(forks[0].id.0);
        app.on_line(hub_line(kind, payload));
        assert!(!app.outbox.is_kept(&forks[0].id.0), "{kind}");
    }
}

#[test]
fn read_only_fork_accept_naming_no_session_shows_a_notice() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": lines[0]["id"]}),
    ));
    assert_eq!(
        app.notice(),
        Some("The fork was accepted, but the answer names no session. Look for it on Home.")
    );
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    // The fork settled, so the next pick sends.
    let _listing = app.home_click(crate::home::Spot::Workspace);
    assert_eq!(sent(app.home_click(crate::home::Spot::Pick(0))).len(), 1);
}

#[test]
fn read_only_fork_refusal_keeps_the_source_and_shows_code_and_message() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let lines = sent(app.home_click(crate::home::Spot::Pick(0)));
    assert!(
        app.on_line(hub_line(
            "command_rejected",
            json!({"command_id": lines[0]["id"], "code": "busy", "message": "start failed"}),
        ))
        .is_empty()
    );
    assert!(matches!(
        app.notices().first(),
        Some(crate::app::NoticeLine::Notice {
            code: ErrorCode::Busy,
            text,
            ..
        }) if text == "start failed"
    ));
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    assert_eq!(app.unwritable(), Some("/gone"));
    assert!(!app.fork_picker_open());
}

#[test]
fn read_only_enter_while_disconnected_does_not_send_or_leave_the_picker() {
    let mut app = attached();
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    app.outbox.link = crate::app::Link::Down;
    assert_eq!(app.on_enter(), Effect::None);
    assert!(app.home_picker_open());
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
}

#[test]
fn fork_hub_refusal_shows_the_ruled_notice_or_the_start_code() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let answered = app.on_line(hub_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "not_step_boundary", "message": "Line 4 is not a step boundary."}),
    ));
    assert!(answered.is_empty());
    assert_eq!(app.notice(), Some(FORK_NOT_STEP_BOUNDARY));
    assert_eq!(
        app.session().map(|session| session.0.as_str()),
        Some(SESSION)
    );
    let mut app = attached();
    let lines = sent(enter(&mut app, "/fork"));
    let answered = app.on_line(hub_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "busy", "message": "start failed"}),
    ));
    assert!(answered.is_empty());
    assert_eq!(app.notice(), Some("start failed"));
}

#[test]
fn every_table_row_dispatches_and_undrawn_built_ins_fall_through() {
    for entry in crate::app::commands::TABLE {
        let mut app = attached();
        type_text(&mut app, &format!("/{}", entry.name));
        assert!(app.built_in().is_some(), "/{}", entry.name);
    }
    let mut app = attached();
    type_text(&mut app, "/foo");
    assert!(app.built_in().is_none());
}

#[test]
fn a_rejected_extension_command_returns_its_draft_with_the_notice() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "deploy", "description": "Deploys.", "tag": "acme", "extension": true}]),
    );
    let lines = sent(enter(&mut app, "/deploy now"));
    assert_eq!(lines.len(), 1);
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": lines[0]["id"], "code": "denied", "message": "No."}),
    );
    assert!(app.on_line(rejected).is_empty());
    assert_eq!(app.draft(), "/deploy now");
    assert_eq!(app.notice(), Some("No."));
}

/// A writer answering `done` for every description.
fn feedback_writer(done: crate::FeedbackDone) -> crate::WriteFeedback {
    std::sync::Arc::new(
        move |_: &str,
              _: Option<&std::path::Path>,
              _: Option<&contract::SessionId>,
              _: &[contract::feedback::FrameShape]| { Ok(done.clone()) },
    )
}

fn feedback_done() -> crate::FeedbackDone {
    crate::FeedbackDone {
        path: PathBuf::from("/w/fiber-feedback-7.md"),
        link: "https://example.test/new?title=x".to_owned(),
        attach: false,
    }
}

/// The conversation screen's text at 80 by 24.
fn screen_text(app: &App) -> String {
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    crate::view::render(app, area, &mut buf, None);
    crate::view::text(&buf)
}

#[test]
fn feedback_without_a_description_asks_for_one() {
    let mut app = attached();
    assert_eq!(enter(&mut app, "/feedback"), Effect::None);
    assert_eq!(app.draft(), "/feedback ");
    assert_eq!(
        app.notice(),
        Some("Describe the feedback after /feedback, then press Enter.")
    );
}

#[test]
fn feedback_without_a_writer_lands_the_notice_through_the_loop() {
    use std::sync::mpsc;
    let mut app = attached();
    let Effect::Feedback {
        description,
        workspace,
    } = enter(&mut app, "/feedback the sound")
    else {
        panic!("feedback effect");
    };
    assert_eq!(description, "the sound");
    // No writer, so nothing starts: the loop lands the same notice.
    let (tx, _rx) = mpsc::channel();
    assert_eq!(
        crate::feedback::start(
            app.feedback_writer(),
            Some(&tx),
            description,
            workspace,
            None,
            Vec::new()
        ),
        Some(crate::feedback::NO_WRITER.to_owned())
    );
    app.on_feedback(Err(crate::feedback::NO_WRITER.to_owned()));
    assert_eq!(app.draft(), "/feedback the sound");
    assert_eq!(app.notice(), Some(crate::feedback::NO_WRITER));
}

#[test]
fn feedback_sends_the_description_and_lands_path_plus_link() {
    let mut app = connected();
    app.choose_workspace("/submitted".to_owned());
    app.attach(contract::SessionId(
        super::commands_testkit::SESSION.to_owned(),
    ));
    app.set_feedback(Some(feedback_writer(feedback_done())));
    let effect = enter(&mut app, "/feedback the sound");
    assert_eq!(
        effect,
        Effect::Feedback {
            description: "the sound".to_owned(),
            workspace: Some(PathBuf::from("/submitted")),
        }
    );
    // The draft stays until the worker's answer lands.
    assert_eq!(app.draft(), "/feedback the sound");
    let screen = screen_text(&app);
    assert!(screen.contains("/feedback the sound"), "{screen}");
    app.on_feedback(Ok(feedback_done()));
    assert!(app.draft().is_empty());
    assert!(app.notice().is_none());
    let screen = screen_text(&app);
    assert!(screen.contains("Wrote /w/fiber-feedback-7.md"), "{screen}");
    assert!(
        screen.contains("Open this link to file the issue:"),
        "{screen}"
    );
    assert!(
        screen.contains("https://example.test/new?title=x"),
        "{screen}"
    );
}

#[test]
fn feedback_without_a_workspace_passes_none() {
    let mut app = App::new(None);
    app.set_home(crate::app::testkit::launch_remote("box"));
    app.attach(contract::SessionId(SESSION.to_owned()));
    assert_eq!(app.workspace(), None);
    assert_eq!(
        enter(&mut app, "/feedback the sound"),
        Effect::Feedback {
            description: "the sound".to_owned(),
            workspace: None,
        }
    );
}

#[test]
fn feedback_on_remote_home_ignores_attached_row_workspace() {
    let mut app = App::new(None);
    app.set_home(crate::app::testkit::launch_remote("box"));
    app.attach(contract::SessionId(SESSION.to_owned()));
    let mut row = crate::app::testkit::status(SESSION);
    let Line::Session(envelope) = &mut row else {
        panic!("session status");
    };
    envelope
        .payload
        .insert("workspace".to_owned(), json!("/remote/session"));
    app.on_line(row);

    assert_eq!(app.home_workspace(), Some(PathBuf::from("/remote/session")));
    assert_eq!(
        enter(&mut app, "/feedback the sound"),
        Effect::Feedback {
            description: "the sound".to_owned(),
            workspace: None,
        }
    );
}

#[test]
fn feedback_success_opens_feedback_overlay() {
    let mut app = attached();
    app.set_feedback(Some(feedback_writer(feedback_done())));
    app.on_feedback(Ok(feedback_done()));
    let screen = screen_text(&app);
    assert!(screen.contains("Feedback"), "{screen}");
    assert!(screen.contains("Wrote /w/fiber-feedback-7.md"), "{screen}");
    assert!(
        screen.contains("Open this link to file the issue:"),
        "{screen}"
    );
    assert!(screen.contains("y copy link · Esc close"), "{screen}");
    insta::assert_snapshot!(
        screen,
        @r###"






                    ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄

                      Feedback                           ✕

                      Wrote /w/fiber-feedback-7.md.
⋮                     Open this link to file the issue:
⋮                     https://example.test/new?title=x
⋮
                      y copy link · Esc close

                    ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀


 ▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄▄
 ▌ ›
 ▌─────────────────────────────────────────────────────────────────────────────
 ▌auto                                                       ctx ▆▆▆▆▆▆▆▆ — · —
 ▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀▀
"###
    );
}

#[test]
fn feedback_failure_keeps_the_draft_with_the_error() {
    let mut app = attached();
    app.set_feedback(Some(feedback_writer(feedback_done())));
    assert!(matches!(
        enter(&mut app, "/feedback the sound"),
        Effect::Feedback { .. }
    ));
    app.on_feedback(Err("the write failed".to_owned()));
    assert_eq!(app.draft(), "/feedback the sound");
    assert_eq!(app.notice(), Some("the write failed"));
    let screen = screen_text(&app);
    assert!(screen.contains("the write failed"), "{screen}");
}

#[test]
fn feedback_success_keeps_a_draft_edited_while_the_write_ran() {
    // Text typed while the report writes replaces the submitted draft:
    // the late success must not clear it.
    let mut app = attached();
    app.set_feedback(Some(feedback_writer(feedback_done())));
    assert!(matches!(
        enter(&mut app, "/feedback the sound"),
        Effect::Feedback { .. }
    ));
    app.draft.clear();
    app.draft.paste("a new thought");
    app.on_feedback(Ok(feedback_done()));
    assert_eq!(app.draft(), "a new thought");
    let screen = screen_text(&app);
    assert!(screen.contains("a new thought"), "{screen}");
}

#[test]
fn feedback_second_submission_wins_over_the_first() {
    // A second `/feedback` before the first completes replaces the
    // pending text: restoring the first leaves the draft in place.
    let mut app = attached();
    app.set_feedback(Some(feedback_writer(feedback_done())));
    assert!(matches!(
        enter(&mut app, "/feedback one"),
        Effect::Feedback { .. }
    ));
    app.draft.clear();
    assert!(matches!(
        enter(&mut app, "/feedback two"),
        Effect::Feedback { .. }
    ));
    app.draft.clear();
    app.draft.paste("/feedback one");
    app.on_feedback(Ok(feedback_done()));
    assert_eq!(app.draft(), "/feedback one");
    let screen = screen_text(&app);
    assert!(screen.contains("/feedback one"), "{screen}");
}

#[test]
fn feedback_fallback_notice_tells_the_person_to_attach_the_file() {
    let mut app = attached();
    let mut done = feedback_done();
    done.attach = true;
    app.set_feedback(Some(feedback_writer(done.clone())));
    assert!(matches!(
        enter(&mut app, "/feedback the sound"),
        Effect::Feedback { .. }
    ));
    app.on_feedback(Ok(done));
    assert!(app.draft().is_empty());
    let screen = screen_text(&app);
    let visible = screen.split_whitespace().collect::<Vec<_>>().join(" ");
    // `docs/tui.md`, "Feedback report": the attach instruction is on its own line under the link.
    assert!(
        visible.contains("Wrote /w/fiber-feedback-7.md."),
        "{screen}"
    );
    assert!(
        visible.contains("https://example.test/new?title=x"),
        "{screen}"
    );
    assert!(
        visible.contains(contract::feedback::ATTACH_INSTRUCTION),
        "{screen}"
    );
    assert!(
        screen
            .lines()
            .any(|line| line.contains(contract::feedback::ATTACH_INSTRUCTION)),
        "{screen}"
    );
    assert!(
        visible.find(contract::feedback::ATTACH_INSTRUCTION)
            > visible.find("https://example.test/new?title=x"),
        "{screen}"
    );
}

#[test]
fn feedback_wraps_full_path_and_link_and_copies_the_complete_link() {
    // `docs/tui.md`, "Feedback report": the path precedes the prompt and full link, each on subsequent rows.
    let mut app = attached();
    let mut done = feedback_done();
    let path = format!("/w/{}", "report-component-".repeat(6));
    done.path = PathBuf::from(&path);
    done.link = format!("https://example.test/{}?title=x", "link-segment-".repeat(7));
    let link = done.link.clone();
    app.on_feedback(Ok(done));
    let screen = screen_text(&app);
    let rows = screen
        .lines()
        .map(|line| line.trim().trim_start_matches('⋮').trim())
        .collect::<Vec<_>>();
    let path_start = rows
        .iter()
        .position(|row| row.contains("Wrote "))
        .expect("path row");
    let prompt = rows
        .iter()
        .position(|row| row.contains("Open this link to file the issue:"))
        .expect("link prompt row");
    let shown_path = rows[path_start..prompt].join("");
    assert!(shown_path.contains(&path), "{screen}");
    let path_rows = &rows[path_start..prompt];
    assert!(
        path_rows.last().is_some_and(|row| row.ends_with(".")),
        "{screen}"
    );
    assert!(
        path_rows[..path_rows.len() - 1]
            .iter()
            .all(|row| !row.ends_with('.')),
        "{screen}"
    );
    let link_start = rows
        .iter()
        .position(|row| row.contains("https://"))
        .expect("link row");
    let link_end = rows[link_start..]
        .iter()
        .position(|row| row.is_empty())
        .map_or(rows.len(), |end| link_start + end);
    let shown_link = rows[link_start..link_end].join("");
    assert_eq!(shown_link, link);
    assert_eq!(app.on_key(Key::Char('y'), now()), Effect::Copy(link));
}

#[test]
fn feedback_success_refreshes_the_open_overlay() {
    let mut app = attached();
    let mut first = feedback_done();
    first.path = PathBuf::from("/w/first-report.md");
    app.on_feedback(Ok(first));
    let mut latest = feedback_done();
    latest.path = PathBuf::from("/w/latest-report.md");
    latest.link = "https://example.test/latest".to_owned();
    app.on_feedback(Ok(latest));
    // `docs/tui.md`, "Feedback report": a second success refreshes the existing overlay.
    assert_eq!(
        app.top_surfaces()
            .iter()
            .filter(|surface| **surface == crate::app::Surface::Feedback)
            .count(),
        1
    );
    let screen = screen_text(&app);
    assert!(screen.contains("/w/latest-report.md"), "{screen}");
    assert!(screen.contains("https://example.test/latest"), "{screen}");
    assert!(!screen.contains("/w/first-report.md"), "{screen}");
}

#[test]
fn feedback_esc_closes_only_the_overlay() {
    // `docs/tui.md`, "Feedback report": Esc closes only the overlay.
    let mut app = attached();
    app.notices
        .push(ErrorCode::ExtensionFailed, "Existing notice".to_owned());
    app.open_more_notices();
    app.on_feedback(Ok(feedback_done()));
    assert_eq!(app.top_surface(), crate::app::Surface::Feedback);
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert!(!app.feedback_overlay_open());
    assert_eq!(app.top_surface(), crate::app::Surface::Notice);
    assert_eq!(app.notice(), Some("Existing notice"));
}

#[test]
fn feedback_other_keys_leave_the_draft_untouched() {
    let mut app = attached();
    type_text(&mut app, "keep this draft");
    app.on_feedback(Ok(feedback_done()));
    assert_eq!(app.on_key(Key::Char('x'), now()), Effect::None);
    assert_eq!(app.draft(), "keep this draft");
    assert!(app.feedback_overlay_open());
}

#[test]
fn feedback_clicking_close_dismisses_it() {
    let mut app = attached();
    app.on_feedback(Ok(feedback_done()));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    assert!(
        targets
            .iter()
            .any(|target| target.id == crate::mouse::TargetId::CloseOverlay)
    );
    assert_eq!(
        app.on_click(crate::mouse::TargetId::CloseOverlay),
        Effect::None
    );
    assert!(!app.feedback_overlay_open());
}

#[test]
fn feedback_outside_click_dismisses_it() {
    let mut app = attached();
    app.on_feedback(Ok(feedback_done()));
    let area = ratatui::layout::Rect::new(0, 0, 80, 24);
    let mut buf = ratatui::buffer::Buffer::empty(area);
    let targets = crate::view::render(&app, area, &mut buf, None);
    let mut pointer = crate::mouse::Pointer::default();
    let effect = app.on_mouse(
        &crate::keys::Mouse {
            kind: crate::keys::MouseKind::Press(crate::keys::Button::Left),
            col: 0,
            row: 0,
        },
        &targets,
        &mut pointer,
        false,
        now(),
    );
    assert_eq!(effect, Effect::None);
    assert!(!app.feedback_overlay_open());
}

#[test]
fn feedback_renders_the_prompt_then_the_written_report() {
    use std::sync::mpsc;
    let mut app = attached();
    app.set_size(80, 24);
    app.set_feedback(Some(feedback_writer(feedback_done())));
    assert_eq!(enter(&mut app, "/feedback"), Effect::None);
    let prompt = screen_text(&app);
    assert!(
        prompt.contains("Describe the feedback after /feedback"),
        "{prompt}"
    );
    assert!(prompt.contains("/feedback"), "{prompt}");
    type_text(&mut app, "the sound");
    let Effect::Feedback {
        description,
        workspace,
    } = app.on_key(Key::Enter, now())
    else {
        panic!("feedback effect");
    };
    let (tx, rx) = mpsc::channel();
    assert_eq!(
        crate::feedback::start(
            app.feedback_writer(),
            Some(&tx),
            description,
            workspace,
            None,
            Vec::new()
        ),
        None
    );
    let crate::Input::Feedback(result) = fakes::Deadline::after(std::time::Duration::from_secs(10))
        .recv_or_fail(&rx, "feedback answer")
    else {
        panic!("feedback answer");
    };
    app.on_feedback(result);
    let written = screen_text(&app);
    assert!(written.contains("/w/fiber-feedback-7.md"), "{written}");
    assert!(
        written.contains("https://example.test/new?title=x"),
        "{written}"
    );
}

fn credential_app() -> (App, std::sync::Arc<crate::configure_fake::Fake>) {
    let seam = std::sync::Arc::new(crate::configure_fake::Fake::new(vec![]));
    let mut app = attached();
    app.set_configure(seam.clone());
    app.set_size(80, 24);
    (app, seam)
}

fn credential_answer(app: &mut App, id: &Value, current: Option<&str>) -> Vec<String> {
    let mut result = json!({"provider":"fake", "credentials":["default","home","work"]});
    if let Some(current) = current {
        result["credential"] = json!(current);
    }
    app.on_line(session_line(
        "command_accepted",
        json!({"command_id":id, "result":result}),
    ))
}

fn credential_open(app: &mut App) {
    let queries = sent(enter(app, "/credential"));
    assert_eq!(queries.len(), 1);
    assert_eq!(queries[0]["command"], "credentials");
    assert!(queries[0].get("args").is_none());
    assert!(credential_answer(app, &queries[0]["id"], Some("home")).is_empty());
    assert_eq!(app.key_context(), crate::keyset::Context::Picker);
}

fn credential_accept(app: &mut App, id: &Value, provider: Option<&str>) {
    let mut payload = json!({"command_id":id});
    if let Some(provider) = provider {
        payload["result"] = json!({"provider":provider});
    }
    assert!(
        app.on_line(session_line("command_accepted", payload))
            .is_empty()
    );
}

fn credential_usage(app: &mut App) {
    app.on_line(session_line("usage_recorded", json!({
        "generation_id":"g_1", "model":"fake/m", "tokens":{"input":80000,"cache_read":3000,"cache_write":{"5m":1000},"output":5},
        "input_bytes":1,"cost":null
    })));
}

fn credential_notice(app: &App, code: ErrorCode, text: &str) -> bool {
    app.notices().iter().any(|notice| matches!(notice, crate::app::NoticeLine::Notice { code: got, text: message, .. } if *got == code && message == text))
}

#[test]
fn credential_picker_switches_saves_on_acceptance_and_names_the_admitted_provider() {
    for provider in ["fake", "other"] {
        let (mut app, seam) = credential_app();
        credential_usage(&mut app);
        credential_open(&mut app);
        app.on_key(Key::Down, now());
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0]["command"], "credential");
        assert_eq!(lines[0]["args"], json!({"label":"work"}));
        assert!(credential_notice(
            &app,
            ErrorCode::CacheRebuild,
            &format!(
                "switching rebuilds the cache: about {} tokens",
                crate::swapped::about(84_000)
            )
        ));
        assert!(!app.config_view_open());
        assert!(seam.writes().is_empty());
        credential_accept(&mut app, &lines[0]["id"], Some(provider));
        assert_eq!(
            seam.writes(),
            vec![(
                PathBuf::from("/w"),
                crate::configure::Layer::Global,
                format!("providers.\"{provider}\".credential"),
                "work".to_owned()
            )]
        );
    }
}

#[test]
fn a_failed_calls_empty_usage_never_says_a_rebuild_of_no_tokens() {
    for (earlier, expected) in [(false, None), (true, Some(84_000))] {
        let (mut app, _seam) = credential_app();
        if earlier {
            credential_usage(&mut app);
        }
        app.on_line(session_line(
            "usage_recorded",
            json!({
                "generation_id":"g_2", "model":"fake/m",
                "tokens":{"input":0,"cache_read":0,"cache_write":{},"output":0},
                "input_bytes":1,"cost":null
            }),
        ));
        credential_open(&mut app);
        app.on_key(Key::Down, now());
        app.on_key(Key::Enter, now());
        let said: Vec<String> = app
            .notices()
            .iter()
            .filter_map(|notice| match notice {
                crate::app::NoticeLine::Notice { code, text, .. }
                    if *code == ErrorCode::CacheRebuild =>
                {
                    Some(text.clone())
                }
                crate::app::NoticeLine::Notice { .. } | crate::app::NoticeLine::More(_) => None,
            })
            .collect();
        let expected: Vec<String> = expected
            .map(|tokens| {
                format!(
                    "switching rebuilds the cache: about {} tokens",
                    crate::swapped::about(tokens)
                )
            })
            .into_iter()
            .collect();
        assert_eq!(said, expected, "earlier call: {earlier}");
    }
}

#[test]
fn credential_current_label_or_missing_usage_skips_rebuild_but_still_saves() {
    for (usage, down) in [(true, false), (false, true)] {
        let (mut app, seam) = credential_app();
        if usage {
            credential_usage(&mut app);
        }
        credential_open(&mut app);
        if down {
            app.on_key(Key::Down, now());
        }
        let lines = sent(app.on_key(Key::Enter, now()));
        assert_eq!(lines.len(), 1);
        assert!(!app.notices().iter().any(
            |n| matches!(n, crate::app::NoticeLine::Notice { code, .. } if *code == ErrorCode::CacheRebuild)
        ));
        credential_accept(&mut app, &lines[0]["id"], Some("fake"));
        assert_eq!(seam.writes()[0].3, if down { "work" } else { "home" });
    }
}

#[test]
fn credential_ctrl_s_sends_without_saving() {
    let (mut app, seam) = credential_app();
    credential_open(&mut app);
    app.on_key(Key::Down, now());
    let lines = sent(app.on_press(crate::stroke::Stroke::parse("ctrl+s").unwrap(), now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["args"], json!({"label":"work"}));
    credential_accept(&mut app, &lines[0]["id"], Some("fake"));
    assert!(seam.writes().is_empty());
}

#[test]
fn credential_refusals_clear_the_waiting_save() {
    for code in ["credential_missing", "duplicate_command"] {
        let (mut app, seam) = credential_app();
        credential_open(&mut app);
        let lines = sent(app.on_key(Key::Enter, now()));
        app.on_line(session_line(
            "command_rejected",
            json!({"command_id":lines[0]["id"],"code":code,"message":"refused"}),
        ));
        if code == "credential_missing" {
            assert!(credential_notice(
                &app,
                ErrorCode::from_name(code),
                "refused"
            ));
        }
        credential_accept(&mut app, &lines[0]["id"], Some("fake"));
        assert!(seam.writes().is_empty());
    }
}

#[test]
fn credential_latest_save_wins_and_a_late_acceptance_after_home_saves_once() {
    let (mut app, seam) = credential_app();
    credential_open(&mut app);
    let first = sent(app.on_key(Key::Enter, now()));
    credential_open(&mut app);
    app.on_key(Key::Down, now());
    let second = sent(app.on_key(Key::Enter, now()));
    app.go_home();
    credential_accept(&mut app, &second[0]["id"], Some("other"));
    credential_accept(&mut app, &first[0]["id"], Some("fake"));
    credential_accept(&mut app, &second[0]["id"], Some("other"));
    assert_eq!(
        seam.writes(),
        vec![(
            PathBuf::from("/w"),
            crate::configure::Layer::Global,
            "providers.\"other\".credential".to_owned(),
            "work".to_owned()
        )]
    );
}

#[test]
fn credential_missing_seam_and_missing_provider_warn_without_saving() {
    let (mut app, seam) = credential_app();
    credential_open(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    credential_accept(&mut app, &lines[0]["id"], None);
    assert!(credential_notice(
        &app,
        ErrorCode::IoFailed,
        "Saving is not available; the switch is for this session only."
    ));
    assert!(seam.writes().is_empty());
}

#[test]
fn credential_disconnected_pick_stays_open_and_shortcut_keeps_draft() {
    let (mut app, seam) = credential_app();
    credential_open(&mut app);
    app.disconnected();
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert!(app.config_view_open());
    assert!(credential_notice(
        &app,
        ErrorCode::ConnectionFailed,
        "The hub is not connected; nothing changed."
    ));
    assert!(seam.writes().is_empty());
    app.close_config_view();
    assert_eq!(enter(&mut app, "/credential work"), Effect::None);
    assert_eq!(app.draft(), "/credential work");
    let mut home = connected();
    home.set_configure(std::sync::Arc::new(crate::configure_fake::Fake::new(
        vec![],
    )));
    assert_eq!(enter(&mut home, "/credential"), Effect::None);
    assert!(credential_notice(
        &home,
        ErrorCode::SessionNotFound,
        "No session on screen."
    ));
    assert!(home.draft().is_empty());
    assert_eq!(enter(&mut home, "/credential work"), Effect::None);
    assert!(home.draft().is_empty());
}

#[test]
fn credential_shortcuts_replace_queries_and_save_the_trimmed_label() {
    let (mut app, seam) = credential_app();
    credential_usage(&mut app);
    let first = sent(enter(&mut app, "/credential work"));
    let second = sent(enter(&mut app, "/credential  home  "));
    assert_eq!(first[0]["command"], "credentials");
    assert!(credential_answer(&mut app, &first[0]["id"], Some("home")).is_empty());
    let lines = credential_answer(&mut app, &second[0]["id"], Some("work"));
    assert_eq!(lines.len(), 1);
    let switch: Value = serde_json::from_str(&lines[0]).unwrap();
    assert_eq!(switch["command"], "credential");
    assert_eq!(switch["args"], json!({"label":"home"}));
    assert!(credential_notice(
        &app,
        ErrorCode::CacheRebuild,
        &format!(
            "switching rebuilds the cache: about {} tokens",
            crate::swapped::about(84_000)
        )
    ));
    credential_accept(&mut app, &switch["id"], Some("fake"));
    assert_eq!(seam.writes()[0].3, "home");
}

#[test]
fn credential_bare_replaces_shortcut_and_unattached_answer_sends_nothing() {
    let (mut app, seam) = credential_app();
    let first = sent(enter(&mut app, "/credential work"));
    let second = sent(enter(&mut app, "/credential"));
    assert!(credential_answer(&mut app, &first[0]["id"], Some("home")).is_empty());
    assert_eq!(
        app.config_view_screen().unwrap().below,
        ["Reading the labels…"]
    );
    assert!(credential_answer(&mut app, &second[0]["id"], Some("home")).is_empty());
    app.close_config_view();
    let third = sent(enter(&mut app, "/credential work"));
    app.go_home();
    assert!(credential_answer(&mut app, &third[0]["id"], Some("home")).is_empty());
    assert!(seam.writes().is_empty());
}

#[test]
fn credential_rejected_query_restores_draft_and_picker_rejection_shows_message() {
    let (mut app, seam) = credential_app();
    let query = sent(enter(&mut app, "/credential work"));
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id":query[0]["id"],"code":ErrorCode::Closing,"message":"ending"}),
    ));
    assert_eq!(app.draft(), "/credential work");
    assert!(credential_notice(&app, ErrorCode::Closing, "ending"));
    app.draft.clear();
    let query = sent(enter(&mut app, "/credential"));
    app.on_line(session_line(
        "command_rejected",
        json!({"command_id":query[0]["id"],"code":ErrorCode::Closing,"message":"ended"}),
    ));
    assert_eq!(app.config_view_screen().unwrap().below, ["ended"]);
    assert!(seam.writes().is_empty());
}

#[test]
fn credential_shortcut_without_seam_and_failed_write_show_notices() {
    let (mut app, seam) = credential_app();
    *seam.refuse.lock().unwrap() = Some("disk full".to_owned());
    let query = sent(enter(&mut app, "/credential work"));
    let lines = credential_answer(&mut app, &query[0]["id"], Some("home"));
    assert_eq!(lines.len(), 1);
    let switch: Value = serde_json::from_str(&lines[0]).unwrap();
    credential_accept(&mut app, &switch["id"], Some("fake"));
    assert!(credential_notice(
        &app,
        ErrorCode::IoFailed,
        "Saving providers.\"fake\".credential failed: disk full"
    ));
}

#[test]
fn credential_overlays_and_rebound_session_only_route_to_the_picker() {
    let (mut app, seam) = credential_app();
    credential_open(&mut app);
    app.open_keymap();
    assert_eq!(app.key_context(), crate::keyset::Context::Overlay);
    assert_eq!(app.on_action("session_only"), Effect::None);
    assert_eq!(
        app.on_press(crate::stroke::Stroke::parse("ctrl+s").unwrap(), now()),
        Effect::None
    );
    assert!(app.config_view_open());
    app.close_keymap();
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: "-w".to_owned(),
            git: false,
        };
        test_value
    });
    // The introducing status queues its project's scoped ask, drained
    // on the same outgoing pass as the fresh feed and recent.
    let queued: Vec<Value> = app
        .on_line(session_line("session_status", json!({"name":"working","workspace":"/w","project":"-w","state":"streaming","since":0,"started":0,"calls":0,"delegates":0,"jobs":0,"clients":1,"model":"fake/m","spend":{"tokens":{"input":0,"output":0,"cache_read":0,"cache_write":{}},"cost":0.0,"subscription_cost":0.0}})))
        .iter()
        .map(|line| serde_json::from_str(line).unwrap_or_default())
        .collect();
    // The introducing status queues its project's scoped ask (`docs/tui.md`, "The session list"):
    // assert only its presence, not the outgoing order or count.
    assert!(
        queued
            .iter()
            .any(|line| line["command"] == "recent" && line["args"]["project"] == "-w")
    );
    app.quit();
    assert!(app.quit_open());
    assert_eq!(app.key_context(), crate::keyset::Context::Overlay);
    assert_eq!(app.on_action("session_only"), Effect::None);
    assert!(app.config_view_open());
    app.on_key(Key::Esc, now());
    assert!(!app.quit_open());
    assert_eq!(app.key_context(), crate::keyset::Context::Picker);
    let mut user = serde_json::Map::new();
    user.insert("session_only".to_owned(), json!("ctrl+x"));
    app.set_keys(crate::KeysSetup { user });
    let lines = sent(app.on_press(crate::stroke::Stroke::parse("ctrl+x").unwrap(), now()));
    assert_eq!(lines.len(), 1);
    credential_accept(&mut app, &lines[0]["id"], Some("fake"));
    assert!(seam.writes().is_empty());
}

#[test]
fn an_extension_draft_with_an_image_is_a_prompt() {
    let mut app = attached();
    answer_rows(
        &mut app,
        json!([{"name": "deploy", "description": "Deploys.", "tag": "acme", "extension": true}]),
    );
    type_text(&mut app, "/deploy now");
    paste_image(&mut app);
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["command"], "prompt");
}

#[test]
fn a_rejected_named_import_returns_its_draft_with_the_notice() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import codex"));
    let id = lines[0]["id"].clone();
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": id, "code": "invalid_arguments", "message": "No."}),
    );
    assert!(app.on_line(rejected).is_empty());
    // A failed import is one notice, as any failed command is, and the
    // draft comes back for a retry.
    assert!(app.import_report().is_none());
    assert_eq!(app.draft(), "/import codex");
    assert_eq!(app.notice(), Some("No."));
}

#[test]
fn an_unknown_import_source_sends_no_line_and_holds_no_entry() {
    // No string source can be dispatched after the retype, so unknown
    // input is refused before anything is sent: no line, no outbox
    // entry, no report, and the draft stays for a retry.
    let mut app = attached();
    let lines = sent(enter(&mut app, "/import vim"));
    assert!(lines.is_empty());
    assert!(app.outbox.pending.is_empty());
    assert!(app.import_report().is_none());
    assert_eq!(app.draft(), "/import vim");
    assert_eq!(app.notices().len(), 1);
}

/// A refused prompt keeps the draft and the working loop: the refusal
/// is one notice with its reason (`docs/tui.md`, "Notices": a failed
/// command is one notice), the draft returns to an empty box, and the
/// follow-up Enter sends the prompt again (#4192 failed resume).
#[test]
fn failed_resume_keeps_draft_and_loop() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "take up the resumed work"));
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(app.draft(), "");
    let id = lines[0]["id"].clone();
    let rejected = session_line(
        "command_rejected",
        json!({"command_id": id, "code": "session_not_found", "message": "No such session."}),
    );
    assert!(app.on_line(rejected).is_empty());
    // `docs/tui.md`, "Notices": a failed command is one notice.
    assert_eq!(app.notices().len(), 1);
    assert!(app.notices().iter().any(|line| matches!(line, crate::app::NoticeLine::Notice{code, text, ..} if *code == ErrorCode::SessionNotFound && text == "No such session.")));
    assert_eq!(app.draft(), "take up the resumed work");
    // The loop still works: the refusal settled the command — `rejected`
    // pops its entry and `answered` closes it, so no in-flight wait
    // remains — and this direct Enter matches the live loop: it sends
    // the prompt again and consumes the draft.
    let lines = sent(app.on_key(Key::Enter, now()));
    assert_eq!(lines[0]["command"], "prompt");
    assert_eq!(lines[0]["session_id"], SESSION);
    assert_eq!(app.draft(), "");
}

const NEW: &str = "s_nnnnnnnnnnnnnnnn";

#[test]
fn a_malformed_accept_leaves_a_non_import_entry_pending() {
    let mut app = attached();
    let lines = sent(enter(&mut app, "/reload"));
    let id = lines[0]["id"].clone();
    // An answer the terminal cannot read closes only a pending import:
    // any other kind keeps its silent drop, entry still pending.
    let accepted = session_line(
        "command_accepted",
        json!({"command_id": id, "result": {"unrelated": true}}),
    );
    assert!(app.on_line(accepted).is_empty());
    assert!(app.notices().is_empty());
    assert!(app.import_report().is_none());
    assert!(
        app.outbox
            .pending
            .contains_key(id.as_str().unwrap_or_default())
    );
}

/// A home app with the link down: Enter holds the start for `hub_hello`.
fn unlinked() -> App {
    let mut app = App::new(PathBuf::from("/w"));
    app.set_home({
        let mut test_value = crate::app::testkit::launch();
        test_value.hover = false;
        test_value.version = String::new();
        test_value.model = None;
        test_value.logo_glyph = String::new();
        test_value.rail_share = 0.0;
        test_value.panel_share = 0.0;
        test_value.location = crate::LaunchLocation::Local {
            workspace: PathBuf::from("/w"),
            project: String::new(),
            git: false,
        };
        test_value.model = Some("test/model".to_owned());
        test_value
    });
    app
}

#[test]
fn a_failed_hello_flush_settles_the_start_by_its_carried_id() {
    let mut app = unlinked();
    type_text(&mut app, "hi");
    assert_eq!(app.on_key(Key::Enter, now()), Effect::None);
    assert_eq!(app.outbox.held.len(), 1);
    let carried = app.outbox.held[0].id.0.clone();
    // Tamper with the held line's JSON id: the failure must settle by
    // the carried id, never by parsing the tampered line.
    let tampered = app.outbox.held[0].line.replacen(&carried, "c_tampered", 1);
    assert_ne!(tampered, app.outbox.held[0].line);
    app.outbox.held[0].line = tampered.clone();
    // Hello flushes the held start; failing the flush settles the
    // carried start: the draft is back, the phase is starting, and no
    // entry waits on either id.
    let flushed: Vec<String> = app.on_line(hub_line("hub_hello", json!({})));
    assert!(flushed.contains(&tampered));
    app.write_failed(&flushed);
    assert!(app.outbox.pending.is_empty());
    assert!(app.outbox.waiting("c_tampered").is_none());
    assert_eq!(app.draft(), "hi");
    assert!(matches!(app.phase, crate::app::Phase::Starting));
}

#[test]
fn a_failed_tracked_start_settles_by_its_carried_id() {
    let mut app = connected();
    type_text(&mut app, "hi");
    let Effect::SendTracked(sents) = app.on_key(Key::Enter, now()) else {
        panic!("Enter sends the start");
    };
    assert_eq!(sents.len(), 1);
    let carried = sents[0].id.0.clone();
    // Tamper with the start's JSON id: the failure must settle by the
    // carried id, never by parsing the tampered line.
    let tampered = sents[0].line.replacen(&carried, "c_tampered", 1);
    assert_ne!(tampered, sents[0].line);
    let sent = crate::app::Sent {
        id: contract::CommandId(carried),
        line: tampered,
    };
    app.write_failed_tracked(std::slice::from_ref(&sent));
    assert!(app.outbox.pending.is_empty());
    assert_eq!(app.draft(), "hi");
    assert!(matches!(app.phase, crate::app::Phase::Starting));
}

/// A renderer recording TUI command runs as `(name, session, args)`:
/// the adapter's dispatch as the terminal sees it.
#[derive(Debug)]
struct CommandRecording {
    served: Vec<TuiCommand>,
    runs: RefCell<Vec<(String, Option<String>, String)>>,
    handled: Cell<bool>,
}

impl CommandRecording {
    fn serving(served: Vec<TuiCommand>, handled: bool) -> Self {
        Self {
            served,
            runs: RefCell::new(Vec::new()),
            handled: Cell::new(handled),
        }
    }

    fn runs(&self) -> Vec<(String, Option<String>, String)> {
        self.runs.borrow().clone()
    }
}

/// A TUI command row for `name` from `extension`.
fn tui_cmd(name: &str, extension: &str) -> TuiCommand {
    TuiCommand {
        name: name.to_owned(),
        description: format!("Runs {name}."),
        extension: extension.to_owned(),
    }
}

impl Renderer for CommandRecording {
    fn name(&self) -> &str {
        "command-recording"
    }

    fn fills(&self, _slot: &str) -> bool {
        false
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        Decision::NotForSession {
            extension: String::new(),
            tui_version: String::new(),
            half: SessionVersion::Unseen,
        }
    }

    fn tui_commands(&self, _ctx: &SessionCtx) -> Vec<TuiCommand> {
        self.served.clone()
    }

    fn run_tui_command_result(&self, ctx: &SessionCtx, name: &str, args: &str) -> HandlerResult {
        self.runs.borrow_mut().push((
            name.to_owned(),
            ctx.session_id.clone().map(|id| id.0.clone()),
            args.to_owned(),
        ));
        if self.handled.get() {
            HandlerResult::Handled(true)
        } else {
            HandlerResult::Handled(false)
        }
    }
}

/// Whether any notice carries `code`.
fn has_code(app: &App, code: ErrorCode) -> bool {
    app.notices().iter().any(
        |notice| matches!(notice, crate::app::NoticeLine::Notice { code: found, .. } if *found == code),
    )
}

#[test]
fn command_tui_winner_runs_with_session_and_args_and_clears_draft() {
    let mut app = attached();
    let recording = Rc::new(CommandRecording::serving(
        vec![tui_cmd("ledger-diff", "acme")],
        true,
    ));
    app.install_renderer(recording.clone());
    let effect = enter(&mut app, "/ledger-diff fast");
    // A handled TUI command runs no built-in and no driver command for that stroke.
    assert!(sent(effect).is_empty());
    assert_eq!(app.draft(), "");
    // `docs/extensions.md`, "Commands and screens": `run` receives the session on screen and the text after the name.
    assert_eq!(
        recording.runs(),
        vec![(
            "ledger-diff".to_owned(),
            Some(SESSION.to_owned()),
            "fast".to_owned()
        )]
    );
}

#[test]
fn command_tui_winner_on_home_runs_without_session() {
    let mut app = connected();
    let recording = Rc::new(CommandRecording::serving(
        vec![tui_cmd("ledger-diff", "acme")],
        true,
    ));
    app.install_renderer(recording.clone());
    let effect = enter(&mut app, "/ledger-diff fast");
    assert!(sent(effect).is_empty());
    assert_eq!(app.draft(), "");
    // `docs/extensions.md`, "Commands and screens": with no `session_id` key on home.
    assert_eq!(
        recording.runs(),
        vec![("ledger-diff".to_owned(), None, "fast".to_owned())]
    );
}

#[test]
fn command_shadowed_skill_row_runs_the_tui_command() {
    let mut app = attached();
    let recording = Rc::new(CommandRecording::serving(
        vec![tui_cmd("review", "acme")],
        true,
    ));
    app.install_renderer(recording.clone());
    answer_rows(
        &mut app,
        json!([{"name": "review", "description": "Reviews.", "tag": "skill"}]),
    );
    // One row per name (`docs/extensions.md`, "Commands and screens"): typed Enter runs the TUI command, never the driver path.
    let effect = enter(&mut app, "/review now");
    assert!(sent(effect).is_empty());
    assert_eq!(app.draft(), "");
    assert_eq!(
        recording.runs(),
        vec![(
            "review".to_owned(),
            Some(SESSION.to_owned()),
            "now".to_owned()
        )]
    );
}

#[test]
fn command_conflicted_name_is_consumed_with_draft_intact() {
    let mut app = attached();
    let recording = Rc::new(CommandRecording::serving(
        vec![tui_cmd("deploy", "other")],
        true,
    ));
    app.install_renderer(recording.clone());
    answer_rows(
        &mut app,
        json!([{"name": "deploy", "description": "Deploys.", "tag": "acme", "extension": true}]),
    );
    let effect = enter(&mut app, "/deploy now");
    // A conflicted name runs nowhere: consumed, nothing sent, no second notice, draft preserved.
    assert_eq!(effect, Effect::None);
    assert!(sent(effect).is_empty());
    assert_eq!(app.draft(), "/deploy now");
    assert!(recording.runs().is_empty());
    assert!(!has_code(&app, ErrorCode::UnknownCommand));
}

#[test]
fn command_unknown_name_is_still_refused() {
    let mut app = attached();
    app.install_renderer(Rc::new(CommandRecording::serving(
        vec![tui_cmd("ledger-diff", "acme")],
        true,
    )));
    answer_commands(&mut app, &[]);
    let effect = enter(&mut app, "/nope now");
    assert!(sent(effect).is_empty());
    // An unrecognised `/name` is refused: the terminal keeps the text and shows its notice.
    assert_eq!(app.draft(), "/nope now");
    assert!(has_code(&app, ErrorCode::UnknownCommand));
}

#[test]
fn command_tui_run_not_handled_keeps_draft() {
    let mut app = attached();
    let recording = Rc::new(CommandRecording::serving(
        vec![tui_cmd("ledger-diff", "acme")],
        false,
    ));
    app.install_renderer(recording.clone());
    let effect = enter(&mut app, "/ledger-diff fast");
    // The run happened, but nothing handled it: consumed silently with the draft preserved.
    assert!(sent(effect).is_empty());
    assert_eq!(app.draft(), "/ledger-diff fast");
    assert_eq!(recording.runs().len(), 1);
}

#[test]
fn a_global_key_result_opens_its_extension_view() {
    let mut app = attached();
    let value = json!({"title": "Key opened"});
    let renderer = Rc::new(OpeningKey {
        value: value.clone(),
        rendered: RefCell::new(Vec::new()),
    });
    app.install_renderer(renderer.clone());

    let (effect, _) = app.on_press_inner(
        crate::stroke::Stroke {
            code: crate::stroke::Code::Char('z'),
            mods: crate::stroke::Mods::CTRL | crate::stroke::Mods::ALT,
        },
        now(),
    );
    assert_eq!(effect, Effect::None);
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
    let (screen, _) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        screen.contains("Key opened"),
        "key result did not open the view:\n{screen}"
    );
    assert!(
        renderer
            .rendered
            .borrow()
            .iter()
            .any(|input| { input == &json!({"value": value, "flat": false}) })
    );
}

#[test]
fn clicking_an_extension_overlay_calls_its_close_handler() {
    use crate::keys::{Button, Mouse, MouseKind};

    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    let target = targets
        .iter()
        .find(|target| matches!(target.id, crate::mouse::TargetId::Extension(_)))
        .expect("the overlay's renderer click span is a target");
    let (col, row) = (target.rect.x, target.rect.y);
    let mut pointer = crate::mouse::Pointer::default();
    let press = Mouse {
        kind: MouseKind::Press(Button::Left),
        col,
        row,
    };
    let release = Mouse {
        kind: MouseKind::Release,
        col,
        row,
    };
    app.on_mouse_inner(&press, &targets, &mut pointer, true, now());
    app.on_mouse_inner(&release, &targets, &mut pointer, true, now());

    assert_eq!(
        renderer.clicks.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "confirm".to_owned())]
    );
    assert!(!app.extension_overlay_open());
}

#[test]
fn an_extension_overlay_ignores_a_close_result_from_another_extension() {
    use crate::keys::{Button, Mouse, MouseKind};

    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    renderer.foreign_close.set(true);
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    let target = targets
        .iter()
        .find(|target| matches!(target.id, crate::mouse::TargetId::Extension(_)))
        .expect("the overlay's renderer click span is a target");
    let (col, row) = (target.rect.x, target.rect.y);
    let mut pointer = crate::mouse::Pointer::default();
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Press(Button::Left),
            col,
            row,
        },
        &targets,
        &mut pointer,
        true,
        now(),
    );
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Release,
            col,
            row,
        },
        &targets,
        &mut pointer,
        true,
        now(),
    );

    assert_eq!(
        renderer.clicks.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "confirm".to_owned())]
    );
    assert!(app.extension_overlay_open());
}

#[test]
fn an_extension_overlay_key_close_handler_closes_its_surface() {
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "esc".to_owned())]
    );
    assert!(!app.extension_overlay_open());
}

#[test]
fn an_extension_overlay_still_closes_when_its_key_handler_handles_esc() {
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    renderer.handled_esc.set(true);
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);

    // A handled Esc keeps the open surface; only an unhandled, erroring
    // or timed-out Esc falls through to the built-in close
    // (`docs/tui.md`, "Input and focus").
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "esc".to_owned())]
    );
    assert!(app.extension_overlay_open());
}

#[test]
fn an_extension_overlay_closes_when_its_renderer_fails_and_notices_once() {
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    renderer.fail.set(true);
    app.install_renderer(renderer);
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(app.drawn(&targets), "the failed frame asks for a redraw");
    assert!(!app.extension_overlay_open());
    assert_eq!(app.notices().len(), 1);
    assert!(has_code(&app, ErrorCode::HookFailed));

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    app.drawn(&targets);
    assert!(!app.extension_overlay_open());
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn an_extension_overlay_closes_when_its_extension_is_switched_off() {
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(json!({"message": "Confirm?"})));
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    renderer.enabled.set(false);

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        app.drawn(&targets),
        "closing the unavailable surface redraws"
    );

    assert!(!app.extension_overlay_open());
}

#[test]
fn an_extension_overlay_closes_when_the_session_on_screen_changes() {
    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        json!({"message": "Confirm?"}),
    ));
    let next = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());

    app.fire_focus_change(Some(next));

    assert!(!app.extension_overlay_open());
    assert_eq!(app.top_surface(), crate::app::Surface::Draft);
}

#[test]
fn focused_extension_input_requires_esc_and_an_extension_surface() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));
    app.open_keys();

    assert_eq!(
        app.offer_focused_input(crate::ext::FocusedInput::Key("esc")),
        (false, false)
    );
    assert_eq!(app.top_surface(), crate::app::Surface::KeysScreen);
    assert!(app.keys_screen_open());
    assert_eq!(app.extension_surface().unwrap().value, value);
    assert!(renderer.focused.borrow().is_empty());

    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));
    // A non-Esc key now routes to the open surface, which leaves it to
    // the terminal (`docs/tui.md`, "Input and focus").
    assert_eq!(
        app.offer_focused_input(crate::ext::FocusedInput::Key("enter")),
        (false, false)
    );
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
    assert!(app.extension_view_open());
    assert_eq!(app.extension_surface().unwrap().value, value);
    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[("view:inspector".to_owned(), "enter".to_owned())]
    );
}

#[test]
fn extension_surface_keys_esc_handled_stays_open_in_view() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    renderer.handled_esc.set(true);
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[("view:inspector".to_owned(), "esc".to_owned())]
    );
    assert!(app.extension_view_open());
}

#[test]
fn extension_surface_keys_esc_handled_stays_open_in_overlay() {
    let value = json!({"message": "Confirm?"});
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(value.clone()));
    renderer.handled_esc.set(true);
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        value.clone(),
    ));

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "esc".to_owned())]
    );
    assert!(app.extension_overlay_open());
}

#[test]
fn extension_surface_keys_esc_unhandled_closes_view() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[("view:inspector".to_owned(), "esc".to_owned())]
    );
    assert!(!app.extension_view_open());
    assert_eq!(app.top_surface(), crate::app::Surface::Draft);
}

#[test]
fn extension_surface_keys_esc_unhandled_closes_overlay() {
    let value = json!({"message": "Confirm?"});
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        value.clone(),
    ));

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);

    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "esc".to_owned())]
    );
    assert!(!app.extension_overlay_open());
    assert_eq!(app.top_surface(), crate::app::Surface::Draft);
}

#[test]
fn extension_surface_keys_focus_returns_to_draft_after_close() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));
    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(app.top_surface(), crate::app::Surface::Draft);

    // With the surface closed the slot below has focus again: typing
    // edits the draft (`docs/tui.md`, "Input and focus").
    type_text(&mut app, "hi");
    assert_eq!(app.draft(), "hi");
}

#[test]
fn extension_surface_keys_ctrlc_second_quits_in_view() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    renderer.swallow.set(true);
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));

    // The first Ctrl+C reaches the swallowing handler and arms the quit.
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[("view:inspector".to_owned(), "ctrl+c".to_owned())]
    );
    assert!(app.extension_view_open());

    // The second Ctrl+C within the quit window quits without reaching
    // the handler (`docs/tui.md`, "Input and focus").
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::Quit);
    assert_eq!(renderer.focused.borrow().len(), 1);
}

#[test]
fn extension_surface_keys_ctrlc_second_quits_in_overlay() {
    let value = json!({"message": "Confirm?"});
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(value.clone()));
    renderer.swallow.set(true);
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        value.clone(),
    ));

    // The first Ctrl+C reaches the swallowing handler and arms the quit.
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::None);
    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[("overlay:prompt".to_owned(), "ctrl+c".to_owned())]
    );
    assert!(app.extension_overlay_open());

    // The second Ctrl+C within the quit window quits without reaching
    // the handler (`docs/tui.md`, "Input and focus").
    assert_eq!(app.on_key(Key::CtrlC, now()), Effect::Quit);
    assert_eq!(renderer.keys.borrow().len(), 1);
}

#[test]
fn extension_surface_keys_receives_key_text_and_paste_in_view() {
    let value = json!({"title": "Inspector"});
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);

    // A key, typed text and a paste each reach the open view's `on_key`
    // (`docs/tui.md`, "Input and focus").
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Char('x'), now()), Effect::None);
    assert_eq!(app.on_edit(Edit::Paste("pasted".to_owned())), Effect::None);

    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[
            ("view:inspector".to_owned(), "down".to_owned()),
            ("view:inspector".to_owned(), "x".to_owned()),
            ("view:inspector".to_owned(), "pasted".to_owned()),
        ]
    );
    assert!(app.extension_view_open());
}

#[test]
fn extension_surface_keys_receives_key_text_and_paste_in_overlay() {
    let value = json!({"message": "Confirm?"});
    let mut app = attached();
    let renderer = Rc::new(OpeningOverlay::new(value.clone()));
    app.install_renderer(renderer.clone());
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        value.clone(),
    ));
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionOverlay);

    // A key, typed text and a paste each reach the open overlay's `on_key`
    // (`docs/tui.md`, "Input and focus").
    assert_eq!(app.on_key(Key::Down, now()), Effect::None);
    assert_eq!(app.on_key(Key::Char('x'), now()), Effect::None);
    assert_eq!(app.on_edit(Edit::Paste("pasted".to_owned())), Effect::None);

    assert_eq!(
        renderer.keys.borrow().as_slice(),
        &[
            ("overlay:prompt".to_owned(), "down".to_owned()),
            ("overlay:prompt".to_owned(), "x".to_owned()),
            ("overlay:prompt".to_owned(), "pasted".to_owned()),
        ]
    );
    assert!(app.extension_overlay_open());
}

#[test]
fn replacing_an_extension_surface_requires_both_identity_parts() {
    use crate::mouse::TargetId;

    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "first"}),
    ));
    app.focus = Some(TargetId::Badge);
    app.keyboard.open_keymap();
    assert!(app.open_extension_surface(
        "other".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "other extension"}),
    ));
    let active = app.extension_surface().expect("replacement remains open");
    assert_eq!(active.extension, "other");
    assert_eq!(active.slot, "view:inspector");
    assert_eq!(active.value, json!({"title": "other extension"}));
    assert_eq!(app.focused(), None);
    assert_eq!(app.keymap(), None);
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);

    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "first"}),
    ));
    app.focus = Some(TargetId::Badge);
    app.keyboard.open_keymap();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:details".to_owned(),
        json!({"title": "other slot"}),
    ));
    let active = app.extension_surface().expect("replacement remains open");
    assert_eq!(active.extension, "acme");
    assert_eq!(active.slot, "view:details");
    assert_eq!(active.value, json!({"title": "other slot"}));
    assert_eq!(app.focused(), None);
    assert_eq!(app.keymap(), None);
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);

    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "first"}),
    ));
    app.focus = Some(TargetId::Badge);
    app.keyboard.open_keymap();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "updated"}),
    ));
    let active = app.extension_surface().expect("the same view stays open");
    assert_eq!(active.extension, "acme");
    assert_eq!(active.slot, "view:inspector");
    assert_eq!(active.value, json!({"title": "updated"}));
    assert_eq!(app.focused(), Some(TargetId::Badge));
    assert!(app.keymap().is_some());
    assert_eq!(app.top_surface(), crate::app::Surface::Keymap);
}

#[test]
fn reopening_a_different_extension_does_not_replace_the_surface_value_in_place() {
    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "first"}),
    ));

    assert!(app.open_extension_surface(
        "other".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "other extension"}),
    ));

    let active = app.extension_surface().expect("the new view stays open");
    assert_eq!(active.extension, "other");
    assert_eq!(active.slot, "view:inspector");
    assert_eq!(active.value, json!({"title": "other extension"}));
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
}

#[test]
fn reopening_a_different_slot_does_not_replace_the_surface_value_in_place() {
    let mut app = attached();
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        json!({"title": "first"}),
    ));

    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:details".to_owned(),
        json!({"title": "other slot"}),
    ));

    let active = app.extension_surface().expect("the new view stays open");
    assert_eq!(active.extension, "acme");
    assert_eq!(active.slot, "view:details");
    assert_eq!(active.value, json!({"title": "other slot"}));
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
}

#[test]
fn extension_session_change_closes_only_a_changed_overlay() {
    let mut view = attached();
    let value = json!({"title": "Persistent view"});
    assert!(view.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));
    let next = contract::SessionId("s_bbbbbbbbbbbbbbbb".to_owned());
    assert!(!view.close_extension_overlay_on_session_change(Some(&next)));
    assert_eq!(view.top_surface(), crate::app::Surface::ExtensionView);
    assert_eq!(view.extension_surface().unwrap().value, value);

    let mut unchanged_overlay = attached();
    let value = json!({"message": "Same session"});
    assert!(unchanged_overlay.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        value.clone(),
    ));
    let same = contract::SessionId(SESSION.to_owned());
    assert!(!unchanged_overlay.close_extension_overlay_on_session_change(Some(&same)));
    assert_eq!(
        unchanged_overlay.top_surface(),
        crate::app::Surface::ExtensionOverlay
    );
    assert_eq!(unchanged_overlay.extension_surface().unwrap().value, value);

    let mut changed_overlay = attached();
    assert!(changed_overlay.open_extension_surface(
        "acme".to_owned(),
        "overlay:prompt".to_owned(),
        json!({"message": "Old session"}),
    ));
    assert!(changed_overlay.close_extension_overlay_on_session_change(Some(&next)));
    assert_eq!(changed_overlay.extension_surface(), None);
    assert_eq!(changed_overlay.top_surface(), crate::app::Surface::Draft);
}

#[test]
fn opening_an_extension_view_closes_the_keys_screen() {
    let mut app = attached();
    app.open_keys();
    assert!(app.keys_screen_open());

    let value = json!({"title": "Inspector"});
    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        value.clone(),
    ));

    assert!(!app.keys_screen_open());
    assert_eq!(app.keys_frame(24), None);
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
    assert_eq!(app.extension_surface().unwrap().value, value);
}

#[test]
fn reopening_the_same_extension_slot_updates_only_its_value() {
    let mut app = attached();
    let first = json!({"title": "first"});
    let second = json!({"title": "second"});
    assert!(app.open_extension_surface("acme".to_owned(), "view:inspector".to_owned(), first,));
    app.focus = Some(crate::mouse::TargetId::Badge);

    assert!(app.open_extension_surface(
        "acme".to_owned(),
        "view:inspector".to_owned(),
        second.clone(),
    ));

    let active = app.extension_surface().expect("the view stays open");
    assert_eq!(active.value, second);
    assert_eq!(
        active.session,
        Some(contract::SessionId(SESSION.to_owned()))
    );
    assert_eq!(app.focus, Some(crate::mouse::TargetId::Badge));
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionView);
}

#[test]
fn command_result_opens_an_overlay_with_its_value_and_focus() {
    let mut app = attached();
    let value = json!({"message": "Confirm?", "choice": "yes"});
    let renderer = Rc::new(OpeningOverlay::new(value.clone()));
    app.set_flat(true);
    app.install_renderer(renderer.clone());

    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    assert_eq!(app.top_surface(), crate::app::Surface::ExtensionOverlay);
    let (screen, _) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        screen.contains("Confirm?"),
        "custom overlay was not drawn:\n{screen}"
    );
    assert!(
        renderer
            .rendered
            .borrow()
            .iter()
            .any(|input| { input == &json!({"value": value, "flat": true}) }),
        "renderer did not receive the unchanged value and flat flag: {:?}",
        renderer.rendered.borrow()
    );
    assert!(
        renderer
            .sessions
            .borrow()
            .contains(&Some(SESSION.to_owned()))
    );
}

#[test]
fn an_extension_view_closes_when_renderer_fails_and_notices_once() {
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(json!({"title": "Run"})));
    renderer.fail.set(true);
    app.install_renderer(renderer);
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(app.drawn(&targets), "the failed frame asks for a redraw");
    assert!(!app.extension_view_open());
    assert_eq!(app.notices().len(), 1);
    assert!(has_code(&app, ErrorCode::HookFailed));

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    app.drawn(&targets);
    assert!(!app.extension_view_open());
    assert_eq!(app.notices().len(), 1);
}

#[test]
fn an_extension_view_closes_when_its_extension_is_switched_off() {
    let mut app = attached();
    let renderer = Rc::new(OpeningCommand::new(json!({"title": "Run"})));
    app.install_renderer(renderer.clone());
    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    renderer.enabled.set(false);

    let (_, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        app.drawn(&targets),
        "closing the unavailable surface redraws"
    );
    assert!(!app.extension_view_open());
}

#[test]
fn command_result_opens_a_view_with_its_value_and_focus_until_esc() {
    use crate::keys::{Button, Mouse, MouseKind};

    let mut app = attached();
    let value = json!({"title": "Run", "details": {"steps": ["build", "test"]}});
    let renderer = Rc::new(OpeningCommand::new(value.clone()));
    app.install_renderer(renderer.clone());

    assert_eq!(enter(&mut app, "/inspect"), Effect::None);
    let (screen, targets) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        !targets.iter().any(|target| matches!(
            target.id,
            crate::mouse::TargetId::View(crate::swapped::Spot::Row(_))
        )),
        "extension view rows must not publish built-in row actions"
    );
    assert!(
        screen.contains("Run"),
        "custom view was not drawn:\n{screen}"
    );
    let target = targets
        .iter()
        .find(|target| matches!(target.id, crate::mouse::TargetId::Extension(_)))
        .expect("the extension view's click span is a target");
    let (col, row) = (target.rect.x, target.rect.y);
    let mut pointer = crate::mouse::Pointer::default();
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Press(Button::Left),
            col,
            row,
        },
        &targets,
        &mut pointer,
        true,
        now(),
    );
    app.on_mouse_inner(
        &Mouse {
            kind: MouseKind::Release,
            col,
            row,
        },
        &targets,
        &mut pointer,
        true,
        now(),
    );
    assert_eq!(
        renderer.clicks.borrow().as_slice(),
        &[("view:inspector".to_owned(), "details".to_owned())]
    );
    assert!(app.extension_view_open());
    assert!(
        renderer
            .rendered
            .borrow()
            .iter()
            .any(|input| { input == &json!({"value": value, "flat": false}) }),
        "renderer did not receive the unchanged value and flat flag: {:?}",
        renderer.rendered.borrow()
    );

    assert_eq!(app.on_key(Key::Esc, now()), Effect::None);
    assert_eq!(
        renderer.focused.borrow().as_slice(),
        &[("view:inspector".to_owned(), "esc".to_owned())]
    );
    let (screen, _) = super::commands_testkit::painted(&mut app, 80, 24);
    assert!(
        !screen.contains("Run"),
        "Esc left the extension view open:\n{screen}"
    );
}

#[derive(Debug)]
struct OpeningKey {
    value: Value,
    rendered: RefCell<Vec<Value>>,
}

impl Renderer for OpeningKey {
    fn name(&self) -> &str {
        "acme"
    }

    fn fills(&self, slot: &str) -> bool {
        slot == "view:inspector"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        assert_eq!(slot, "view:inspector");
        let RendererInput::View(input) = input else {
            panic!("an extension view receives its view input")
        };
        self.rendered.borrow_mut().push(input.value.clone());
        Decision::Draw {
            extension: "acme".to_owned(),
            lines: vec![vec![RawSpan {
                text: self.value["title"].as_str().unwrap_or_default().to_owned(),
                ..RawSpan::default()
            }]],
        }
    }

    fn run_key_result(
        &self,
        _ctx: &SessionCtx,
        key: &str,
        person_bound: bool,
    ) -> crate::ext::HandlerResult {
        assert_eq!(key, "ctrl+alt+z");
        assert!(!person_bound);
        crate::ext::HandlerResult::Open {
            extension: "acme".to_owned(),
            slot: "view:inspector".to_owned(),
            value: self.value.clone(),
        }
    }
}

#[derive(Debug)]
struct OpeningOverlay {
    value: Value,
    rendered: RefCell<Vec<Value>>,
    enabled: Cell<bool>,
    fail: Cell<bool>,
    clicks: RefCell<Vec<(String, String)>>,
    keys: RefCell<Vec<(String, String)>>,
    sessions: RefCell<Vec<Option<String>>>,
    handled_esc: Cell<bool>,
    foreign_close: Cell<bool>,
    swallow: Cell<bool>,
}

impl OpeningOverlay {
    fn new(value: Value) -> Self {
        Self {
            value,
            rendered: RefCell::new(Vec::new()),
            enabled: Cell::new(true),
            fail: Cell::new(false),
            clicks: RefCell::new(Vec::new()),
            keys: RefCell::new(Vec::new()),
            sessions: RefCell::new(Vec::new()),
            handled_esc: Cell::new(false),
            foreign_close: Cell::new(false),
            swallow: Cell::new(false),
        }
    }
}

impl Renderer for OpeningOverlay {
    fn name(&self) -> &str {
        "acme"
    }

    fn fills(&self, slot: &str) -> bool {
        self.enabled.get() && slot == "overlay:prompt"
    }

    fn render(
        &self,
        ctx: &SessionCtx,
        slot: &str,
        input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        assert_eq!(slot, "overlay:prompt");
        if self.fail.get() {
            return Decision::Fail(crate::ext::Failure {
                kind: crate::ext::FailureKind::HookFailed,
                extension: "acme".to_owned(),
                message: "renderer failed".to_owned(),
            });
        }
        let RendererInput::View(input) = input else {
            panic!("an extension overlay receives its view input")
        };
        self.sessions
            .borrow_mut()
            .push(ctx.session_id.as_ref().map(|session| session.0.clone()));
        self.rendered.borrow_mut().push(input.value.clone());
        Decision::Draw {
            extension: "acme".to_owned(),
            lines: vec![vec![RawSpan {
                text: input.value["value"]["message"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                click: Some("confirm".to_owned()),
                ..RawSpan::default()
            }]],
        }
    }

    fn on_key_result(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        input: crate::ext::FocusedInput<'_>,
    ) -> crate::ext::HandlerResult {
        // The offer reaches every renderer for every slot, as the
        // terminal does: only the filled slot observes its input.
        if !self.fills(slot) {
            return crate::ext::HandlerResult::Handled(false);
        }
        let text = match input {
            crate::ext::FocusedInput::Key(key) => key,
            crate::ext::FocusedInput::Text(text) => text,
            crate::ext::FocusedInput::Paste(text) => text,
        };
        self.keys
            .borrow_mut()
            .push((slot.to_owned(), text.to_owned()));
        // A swallowing slot handles every input, arming the quit on the
        // first Ctrl+C (`docs/tui.md`, "Input and focus").
        if self.swallow.get() {
            return crate::ext::HandlerResult::Handled(true);
        }
        // Only Esc answers with a close: other keys, text and pastes
        // fall through to the surfaces below.
        if !matches!(input, crate::ext::FocusedInput::Key("esc")) {
            return crate::ext::HandlerResult::Handled(false);
        }
        if self.handled_esc.get() {
            crate::ext::HandlerResult::Handled(true)
        } else {
            crate::ext::HandlerResult::Close {
                extension: "acme".to_owned(),
            }
        }
    }

    fn on_click_result(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        id: &str,
    ) -> crate::ext::HandlerResult {
        self.clicks
            .borrow_mut()
            .push((slot.to_owned(), id.to_owned()));
        crate::ext::HandlerResult::Close {
            extension: if self.foreign_close.get() {
                "other".to_owned()
            } else {
                "acme".to_owned()
            },
        }
    }

    fn tui_commands(&self, _ctx: &SessionCtx) -> Vec<TuiCommand> {
        vec![tui_cmd("inspect", "acme")]
    }

    fn run_tui_command_result(
        &self,
        _ctx: &SessionCtx,
        name: &str,
        _args: &str,
    ) -> crate::ext::HandlerResult {
        assert_eq!(name, "inspect");
        crate::ext::HandlerResult::Open {
            extension: "acme".to_owned(),
            slot: "overlay:prompt".to_owned(),
            value: self.value.clone(),
        }
    }
}

#[derive(Debug)]
struct OpeningCommand {
    value: Value,
    rendered: RefCell<Vec<Value>>,
    focused: RefCell<Vec<(String, String)>>,
    clicks: RefCell<Vec<(String, String)>>,
    enabled: Cell<bool>,
    fail: Cell<bool>,
    handled_esc: Cell<bool>,
    swallow: Cell<bool>,
}

impl OpeningCommand {
    fn new(value: Value) -> Self {
        Self {
            value,
            rendered: RefCell::new(Vec::new()),
            focused: RefCell::new(Vec::new()),
            clicks: RefCell::new(Vec::new()),
            enabled: Cell::new(true),
            fail: Cell::new(false),
            handled_esc: Cell::new(false),
            swallow: Cell::new(false),
        }
    }
}

impl Renderer for OpeningCommand {
    fn name(&self) -> &str {
        "acme"
    }

    fn fills(&self, slot: &str) -> bool {
        self.enabled.get() && slot == "view:inspector"
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        input: &RendererInput<'_>,
        _width: u16,
        _builtin: &dyn Fn(&RendererInput<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        assert_eq!(slot, "view:inspector");
        if self.fail.get() {
            return Decision::Fail(crate::ext::Failure {
                kind: crate::ext::FailureKind::HookFailed,
                extension: "acme".to_owned(),
                message: "renderer failed".to_owned(),
            });
        }
        let RendererInput::View(input) = input else {
            panic!("an extension view receives its view input")
        };
        self.rendered.borrow_mut().push(input.value.clone());
        Decision::Draw {
            extension: "acme".to_owned(),
            lines: vec![vec![RawSpan {
                text: input.value["value"]["title"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned(),
                click: Some("details".to_owned()),
                ..RawSpan::default()
            }]],
        }
    }

    fn tui_commands(&self, _ctx: &SessionCtx) -> Vec<TuiCommand> {
        vec![tui_cmd("inspect", "acme")]
    }

    fn run_tui_command_result(
        &self,
        _ctx: &SessionCtx,
        name: &str,
        _args: &str,
    ) -> crate::ext::HandlerResult {
        assert_eq!(name, "inspect");
        crate::ext::HandlerResult::Open {
            extension: "acme".to_owned(),
            slot: "view:inspector".to_owned(),
            value: self.value.clone(),
        }
    }

    fn on_click_result(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        id: &str,
    ) -> crate::ext::HandlerResult {
        self.clicks
            .borrow_mut()
            .push((slot.to_owned(), id.to_owned()));
        crate::ext::HandlerResult::Handled(true)
    }

    fn on_key_result(
        &self,
        _ctx: &SessionCtx,
        slot: &str,
        input: crate::ext::FocusedInput<'_>,
    ) -> crate::ext::HandlerResult {
        // The offer reaches every renderer for every slot, as the
        // terminal does: only the filled slot observes its input.
        if !self.fills(slot) {
            return crate::ext::HandlerResult::Handled(false);
        }
        let text = match input {
            crate::ext::FocusedInput::Key(key) => key,
            crate::ext::FocusedInput::Text(text) => text,
            crate::ext::FocusedInput::Paste(text) => text,
        };
        self.focused
            .borrow_mut()
            .push((slot.to_owned(), text.to_owned()));
        // A swallowing slot handles every input, arming the quit on the
        // first Ctrl+C; a handled Esc keeps the view open; anything else
        // falls through to the surfaces below.
        if self.swallow.get() {
            return crate::ext::HandlerResult::Handled(true);
        }
        if matches!(input, crate::ext::FocusedInput::Key("esc")) && self.handled_esc.get() {
            return crate::ext::HandlerResult::Handled(true);
        }
        crate::ext::HandlerResult::Handled(false)
    }
}

/// Picks a folder for the read-only source: the tracked hub `fork`,
/// written.
fn written_hub_fork(app: &mut App) -> String {
    app.set_unwritable(contract::SessionId(SESSION.to_owned()), "/gone".to_owned());
    let _listing = app.home_click(crate::home::Spot::Workspace);
    let Effect::SendTracked(forks) = app.home_click(crate::home::Spot::Pick(0)) else {
        panic!("the pick sends a tracked fork");
    };
    app.outbox.wrote(&forks[0].line);
    forks[0].id.0.clone()
}

#[test]
fn read_only_fork_unanswered_at_a_disconnect_is_not_sent_again() {
    let mut app = attached();
    let id = written_hub_fork(&mut app);
    app.disconnected();
    let lines = app.on_line(hub_line(
        "hub_hello",
        json!({"schema_version": contract::SCHEMA_VERSION}),
    ));
    assert!(
        !lines.iter().any(|line| line.contains(&id)),
        "the hub would make a second child: {lines:?}"
    );
    assert!(app.notices().into_iter().any(|line| matches!(
        line,
        crate::app::NoticeLine::Notice { text, .. }
            if text == "No answer before the connection was lost."
    )));
    // The wait is over, so another pick sends.
    written_hub_fork(&mut app);
}

#[test]
fn read_only_fork_answered_after_leaving_and_reopening_does_not_move_there() {
    let mut app = attached();
    let id = written_hub_fork(&mut app);
    app.attach(contract::SessionId("s_cccccccccccccccc".to_owned()));
    app.attach(contract::SessionId(SESSION.to_owned()));
    let lines = app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": id, "result": {"session_id": NEW}}),
    ));
    assert_eq!(lines, Vec::<String>::new());
    assert!(app.session().is_some_and(|session| session.0 == SESSION));
}

#[test]
fn read_only_fork_answered_after_opening_another_session_does_not_move_there() {
    let other = "s_cccccccccccccccc";
    let mut app = attached();
    let id = written_hub_fork(&mut app);
    app.attach(contract::SessionId(other.to_owned()));
    let lines = app.on_line(hub_line(
        "command_accepted",
        json!({"command_id": id, "result": {"session_id": NEW}}),
    ));
    assert_eq!(lines, Vec::<String>::new());
    assert!(app.session().is_some_and(|session| session.0 == other));
}
