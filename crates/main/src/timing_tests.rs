//! Startup and routing timers under an injected clock
//! (`docs/state.md`, "What each part holds"): `parts_in` through the installed
//! timer, and one entered switch preparation.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    reason = "test code; a failure is the test's"
)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use contract::clock::Clock;
use fakes::Deadline;
use serde_json::json;

const ONE_STEP: &str = r#"{"steps": [{"text": "Hi."}]}"#;
const OMIT_REASON_MARKER: &str = "config-omit-reason-marker";
const BASE_URL_MARKER: &str = "https://private-base-url-marker.invalid/v1";

/// Test state for the scripted clock hook. The hook's k-th `now()` (from 1)
/// returns the origin plus the k-th triangular number of milliseconds. It
/// never advances a clock or reads the process clock; its unset hooks
/// delegate to the wrapped fake clock. A guard spanning reads k and k+1
/// reports k+1 ms, so a misplaced guard changes the asserted value.
struct ClockReads {
    reads: AtomicU64,
}

impl ClockReads {
    fn reads(&self) -> u64 {
        self.reads.load(Ordering::SeqCst)
    }
}

fn scripted_clock() -> (Arc<fakes::Overridden>, Arc<ClockReads>) {
    let inner = fakes::clock::FakeClock::new();
    let origin = inner.origin();
    let reads = Arc::new(ClockReads {
        reads: AtomicU64::new(0),
    });
    let observed = Arc::clone(&reads);
    let clock = Arc::new(fakes::Overridden::wrap(&inner));
    *::support::lock(&clock.on_now) = Some(Box::new(move |_| {
        let k = observed.reads.fetch_add(1, Ordering::SeqCst) + 1;
        origin + Duration::from_millis(k * (k + 1) / 2)
    }));
    (clock, reads)
}

/// `parts_in` over a scripted model with `level`, on its own thread so a
/// hang fails the test instead of hanging it. The fixture is a scripted
/// model, so no credential command runs and the only clock reads are the
/// stamp and the timers.
fn parts(
    level: &str,
    model: &str,
    reads: Arc<crate::switch::Reads>,
) -> (
    fakes::TempDir,
    Arc<ClockReads>,
    Result<crate::Parts, contract::shapes::Failure>,
) {
    parts_with_setup(level, model, reads, |_| {})
}

fn parts_with_setup(
    level: &str,
    model: &str,
    reads: Arc<crate::switch::Reads>,
    setup: impl FnOnce(&Path),
) -> (
    fakes::TempDir,
    Arc<ClockReads>,
    Result<crate::Parts, contract::shapes::Failure>,
) {
    let root = fakes::TempDir::new("fiber-timing-parts");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({"model": model, "diagnostics": {"level": level}}).to_string(),
    )
    .unwrap();
    std::fs::write(workspace.join("s.json"), ONE_STEP).unwrap();
    setup(&home);
    let (clock, clock_reads) = scripted_clock();
    let started = {
        let (home, workspace) = (home.clone(), workspace.clone());
        let clock: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
        fakes::within(
            "the startup",
            Deadline::after(Duration::from_secs(20)),
            move || {
                crate::parts_in(
                    home,
                    workspace,
                    Vec::new(),
                    None,
                    crate::credential::Labels::default(),
                    None,
                    clock,
                    None,
                    None,
                    reads,
                    log::diag::Process::Session,
                    extensions::StateSeed::new(),
                    crate::session_extensions::RepositoryScope::default(),
                )
            },
        )
    };
    (root, clock_reads, started)
}

fn install_stage_provider(home: &Path) {
    let data = json!({
        "name": "acme",
        "placeholders": {"workspace": {}},
        "models": [
            {"id": "fixed", "protocol": "openai-responses", "base_url": "https://fixed.example/v1", "context_window": 1000},
            {"id": "missing", "protocol": "openai-responses", "base_url": "https://{workspace}/v1", "context_window": 1000},
            {"id": "invalid", "protocol": "openai-responses", "base_url": "https://fixed.example/v1"},
            {"id": "invalid-too", "protocol": "openai-responses", "base_url": "https://fixed.example/v1"},
            {"id": "omitted", "protocol": "openai-responses", "base_url": "https://fixed.example/v1", "context_window": 1000, "omit_reason": OMIT_REASON_MARKER},
            {"id": "unlisted", "protocol": "openai-responses", "base_url": BASE_URL_MARKER, "context_window": 1000}
        ]
    });
    crate::test_support::install_extension(
        home,
        "extensions/acme-ext",
        json!({
            "name": "acme-ext",
            "version": "v1.0.0",
            "fiber": "0.1.0",
            "api": extensions::API,
            "providers": {"acme": ["https://fixed.example/v1", "https://{workspace}/v1"]}
        }),
        &[("acme", data)],
    );
    config::store_credential(home, "acme", "default", &config::Secret::new("key".into())).unwrap();
}

/// Startup model-stage lines under the home's `logs/`, in file order.
fn model_stage_lines(home: &Path) -> Vec<serde_json::Value> {
    let logs = home.join("logs");
    let mut files: Vec<_> = std::fs::read_dir(&logs)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    files.sort();
    files
        .into_iter()
        .flat_map(|file| {
            std::fs::read_to_string(file)
                .unwrap()
                .lines()
                .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
                .filter(|value| {
                    value["code"]
                        .as_str()
                        .is_some_and(|code| code.starts_with("startup.models_"))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// Every models.dev match-count line under the home's `logs/`.
fn model_match_lines(home: &Path) -> Vec<serde_json::Value> {
    let logs = home.join("logs");
    let mut lines = Vec::new();
    for entry in std::fs::read_dir(&logs).unwrap() {
        let text = std::fs::read_to_string(entry.unwrap().path()).unwrap();
        for line in text.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["code"] == "models_dev_match" {
                lines.push(value);
            }
        }
    }
    lines
}

/// Every `op_timing` line under the home's `logs/`, in file order.
fn op_lines(home: &Path) -> Vec<serde_json::Value> {
    let logs = home.join("logs");
    let mut files: Vec<_> = std::fs::read_dir(&logs)
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().path())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    files.sort();
    let mut lines = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap();
        for line in text.lines() {
            let value: serde_json::Value = serde_json::from_str(line).unwrap();
            if value["code"] == "op_timing" {
                lines.push(value);
            }
        }
    }
    lines
}

#[test]
fn debug_start_records_model_composition_stages_and_left_out_reasons() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) =
        parts_with_setup("debug", "scripted/s.json", reads, install_stage_provider);
    started.unwrap();

    let lines = model_stage_lines(&root.path().join("home"));
    let codes: Vec<&str> = lines
        .iter()
        .map(|line| line["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        [
            "startup.models_loaded",
            "startup.models_lua_added",
            "startup.models_catalog_applied",
            "startup.models_placeholders_filled",
        ]
    );
    let stages = ["load", "lua_add", "catalog_apply", "placeholder_fill"];
    for (line, stage) in lines.iter().zip(stages) {
        assert!(line["data"]["providers"].get("scripted").is_none());
        assert_eq!(line["level"], "debug");
        assert_eq!(line["process"], "session");
        assert!(line.get("session_id").is_none(), "{line}");
        assert_eq!(
            line["message"],
            "A provider model composition stage completed."
        );
        assert_eq!(line["data"]["stage"], stage);
    }

    let loaded = &lines[0]["data"]["providers"]["acme"];
    assert_eq!(loaded["count"], 2);
    let left_out = loaded["left_out"].as_array().unwrap();
    assert_eq!(left_out.len(), 4);
    assert_eq!(
        left_out
            .iter()
            .find(|entry| entry["id"] == "invalid")
            .unwrap()["reason"],
        "invalid"
    );
    assert_eq!(
        left_out
            .iter()
            .find(|entry| entry["id"] == "invalid-too")
            .unwrap()["reason"],
        "invalid"
    );
    assert_eq!(
        left_out
            .iter()
            .find(|entry| entry["id"] == "omitted")
            .unwrap()["reason"],
        "omitted"
    );
    assert_eq!(
        left_out
            .iter()
            .find(|entry| entry["id"] == "unlisted")
            .unwrap()["reason"],
        "unlisted"
    );

    let lua_added = &lines[1]["data"]["providers"]["acme"];
    assert_eq!(lua_added["count"], loaded["count"]);
    assert_eq!(lua_added["left_out"], json!([]));

    let catalog_applied = &lines[2]["data"]["providers"]["acme"];
    assert_eq!(catalog_applied["count"], lua_added["count"]);
    assert_eq!(catalog_applied["left_out"], json!([]));

    let filled = &lines[3]["data"]["providers"]["acme"];
    assert_eq!(filled["count"], 1);
    let left_out = filled["left_out"].as_array().unwrap();
    assert_eq!(left_out.len(), 1);
    assert_eq!(left_out[0]["id"], "missing");
    assert_eq!(left_out[0]["reason"], "unmatched_placeholder_fill");
}

#[test]
fn debug_start_omits_logged_out_provider_omission_ids() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) = parts_with_setup("debug", "scripted/s.json", reads, |home| {
        install_stage_provider(home);
        config::delete_credential(home, "acme", "default").unwrap();
    });
    started.unwrap();
    let lines = model_stage_lines(&root.path().join("home"));
    let left_out = lines[0]["data"]["providers"]["acme"]["left_out"]
        .as_array()
        .unwrap();
    assert!(!left_out.iter().any(|entry| entry["id"] == "omitted"));
    assert!(left_out.iter().any(|entry| entry["id"] == "unlisted"));
}

#[test]
fn debug_model_stage_reasons_do_not_record_provider_configuration_values() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) =
        parts_with_setup("debug", "scripted/s.json", reads, install_stage_provider);
    started.unwrap();

    let lines = model_stage_lines(&root.path().join("home"));
    assert_eq!(lines.len(), 4);
    let loaded = &lines[0]["data"]["providers"]["acme"]["left_out"];
    assert!(
        loaded
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "omitted")
    );
    assert!(
        loaded
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == "unlisted")
    );
    let serialized = lines
        .iter()
        .map(serde_json::Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(!serialized.contains(OMIT_REASON_MARKER));
    assert!(!serialized.contains(BASE_URL_MARKER));
}

#[test]
fn debug_start_emits_catalog_match_only_at_catalog_application() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) = parts_with_setup("debug", "scripted/s.json", reads, |home| {
        std::fs::write(
            home.join("config.json"),
            json!({
                "model": "scripted/s.json",
                "diagnostics": {"level": "debug"},
                "model_lists": {"models_dev": true}
            })
            .to_string(),
        )
        .unwrap();
    });
    started.unwrap();

    let lines = model_match_lines(&root.path().join("home"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["code"], "models_dev_match");
}

#[test]
fn info_start_writes_no_model_composition_stage_lines() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) =
        parts_with_setup("info", "scripted/s.json", reads, install_stage_provider);
    started.unwrap();
    assert!(model_stage_lines(&root.path().join("home")).is_empty());
}

#[test]
fn the_parts_home_is_private_before_startup() {
    use std::os::unix::fs::PermissionsExt;

    let reads = Arc::new(crate::switch::Reads::default());
    let (_root, _clock, started) = parts_with_setup("info", "scripted/s.json", reads, |home| {
        assert_eq!(
            std::fs::metadata(home).unwrap().permissions().mode() & 0o777,
            0o700
        );
    });
    started.unwrap();
}

#[test]
fn a_malformed_config_keeps_the_load_error_and_writes_nothing() {
    let root = fakes::TempDir::new("fiber-timing-malformed");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(home.join("config.json"), "{not json").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&home).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }
    let (clock, clock_reads) = scripted_clock();
    let reads = Arc::new(crate::switch::Reads::default());
    let (_, project) = ::cli::project_of(&home, &workspace).unwrap();
    let expected = config::Config::load(config::Sources {
        home: home.clone(),
        workspace: workspace.clone(),
        project,
        overrides: Vec::new(),
    })
    .err()
    .unwrap();
    let failed = {
        let (home, workspace) = (home.clone(), workspace.clone());
        let clock: Arc<dyn Clock> = Arc::clone(&clock) as Arc<dyn Clock>;
        fakes::within(
            "the startup",
            Deadline::after(Duration::from_secs(20)),
            move || {
                crate::parts_in(
                    home,
                    workspace,
                    Vec::new(),
                    None,
                    crate::credential::Labels::default(),
                    None,
                    clock,
                    None,
                    None,
                    reads,
                    log::diag::Process::Session,
                    extensions::StateSeed::new(),
                    crate::session_extensions::RepositoryScope::default(),
                )
            },
        )
    }
    .err()
    .unwrap();
    assert_eq!(failed.code, expected.code());
    assert_eq!(failed.message, expected.to_string());
    assert_eq!(clock_reads.reads(), 1);
    assert!(op_lines(&home).is_empty());
}

#[test]
fn an_info_start_reads_the_clock_once_and_writes_nothing() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, clock, started) = parts("info", "scripted/s.json", reads);
    started.unwrap();
    assert_eq!(clock.reads(), 1);
    assert!(op_lines(&root.path().join("home")).is_empty());
}

#[test]
fn a_debug_start_times_each_startup_operation_in_order() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, clock, started) = parts("debug", "scripted/s.json", reads);
    started.unwrap();
    let lines = op_lines(&root.path().join("home"));
    assert_eq!(lines.len(), 3);
    for line in &lines {
        assert_eq!(line["level"], "debug");
        assert_eq!(line["process"], "session");
        assert!(line.get("session_id").is_none(), "{line}");
        assert_eq!(line["code"], "op_timing");
        assert_eq!(line["message"], "An operation ended.", "{line}");
        let data = line["data"].as_object().expect("data is an object");
        assert_eq!(data.keys().collect::<Vec<_>>(), vec!["ms", "op"], "{line}");
    }
    let ops: Vec<&str> = lines
        .iter()
        .map(|line| line["data"]["op"].as_str().unwrap())
        .collect();
    assert_eq!(
        ops,
        ["startup.config", "startup.extensions", "startup.routing"],
        "config ends before extensions starts, extensions before routing"
    );
    let ms: Vec<u64> = lines
        .iter()
        .map(|line| line["data"]["ms"].as_u64().unwrap())
        .collect();
    assert_eq!(ms, [2, 4, 6]);
    assert_eq!(clock.reads(), 6);
}

#[test]
fn an_unknown_model_keeps_its_error_and_still_writes_all_three_lines() {
    let debug_reads = Arc::new(crate::switch::Reads::default());
    let (debug_root, debug_clock, debug_started) = parts("debug", "nope/x", debug_reads);
    let debug_failed = debug_started.err().unwrap();
    let info_reads = Arc::new(crate::switch::Reads::default());
    let (info_root, info_clock, info_started) = parts("info", "nope/x", info_reads);
    let info_failed = info_started.err().unwrap();
    assert_eq!(debug_failed.code, info_failed.code);
    assert_eq!(debug_failed.message, info_failed.message);
    let lines = op_lines(&debug_root.path().join("home"));
    let ops: Vec<&str> = lines
        .iter()
        .map(|line| line["data"]["op"].as_str().unwrap())
        .collect();
    assert_eq!(
        ops,
        ["startup.config", "startup.extensions", "startup.routing"]
    );
    let ms: Vec<u64> = lines
        .iter()
        .map(|line| line["data"]["ms"].as_u64().unwrap())
        .collect();
    assert_eq!(ms, [2, 4, 6]);
    assert_eq!(debug_clock.reads(), 6);
    assert!(op_lines(&info_root.path().join("home")).is_empty());
    assert_eq!(info_clock.reads(), 1);
}

/// A door whose `tools` answer goes nowhere.
fn quiet_door() -> crate::switch::Door {
    crate::switch::Door {
        declare: Arc::new(|_, _| {}),
        hosted_stands: false,
        backend: None,
    }
}

fn switch_args(model: &str, thinking: Option<&str>) -> contract::commands::ModelArgs {
    contract::commands::ModelArgs {
        model: model.to_owned(),
        thinking: thinking.map(str::to_owned),
    }
}

/// `prepare` on its own thread, so a hang fails the test instead of
/// hanging it.
#[track_caller]
fn bounded_prepare(
    switching: &Arc<crate::switch::Switching>,
    args: &contract::commands::ModelArgs,
    label: Option<&str>,
) -> Result<r#loop::Prepared, contract::inbox::Rejection> {
    let (switching, args, label) = (
        Arc::clone(switching),
        contract::commands::ModelArgs {
            model: args.model.clone(),
            thinking: args.thinking.clone(),
        },
        label.map(str::to_owned),
    );
    fakes::within(
        "the preparation",
        Deadline::after(Duration::from_secs(20)),
        move || crate::switch::prepare(&switching, &quiet_door(), &args, label.as_deref(), None),
    )
}

/// The `switching` sharing the session's diagnostic writer: every entered
/// preparation writes one line through it. `started` is owned, so the
/// field moves out once its writer is cloned.
fn diagnosed(started: crate::Parts) -> Arc<crate::switch::Switching> {
    let diag = Arc::clone(&started.diag);
    Arc::new(started.switching.diagnostics(diag))
}

/// The same `switching` without a writer: preparations carry no
/// factories and write no line.
fn undiagnosed(started: crate::Parts) -> Arc<crate::switch::Switching> {
    Arc::new(started.switching)
}

/// Every `routing.switch` line under the home's `logs/`.
fn switch_lines(home: &Path) -> Vec<serde_json::Value> {
    op_lines(home)
        .into_iter()
        .filter(|line| line["data"]["op"] == "routing.switch")
        .collect()
}

/// The outcome's shape: success with its model reference, or rejection
/// with its code and message.
fn outcome(
    result: &Result<r#loop::Prepared, contract::inbox::Rejection>,
) -> (bool, String, String) {
    match result {
        Ok(prepared) => (true, prepared.model.reference.clone(), String::new()),
        Err(rejection) => (
            false,
            format!("{:?}", rejection.code),
            rejection.message.clone(),
        ),
    }
}

/// A debug `Parts` over the scripted model and its diagnosing switch.
fn debug_switching() -> (
    fakes::TempDir,
    Arc<ClockReads>,
    Arc<crate::switch::Switching>,
) {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, clock, started) = parts("debug", "scripted/s.json", reads);
    let switching = diagnosed(started.unwrap());
    (root, clock, switching)
}

#[test]
fn a_switch_to_the_startup_model_writes_one_line_over_two_reads() {
    let (root, clock, switching) = debug_switching();
    let before = clock.reads();
    let prepared = bounded_prepare(&switching, &switch_args("scripted/s.json", None), None);
    let result = outcome(&prepared);
    assert!(result.0);
    assert_eq!(result.1, "scripted/s.json");
    let lines = switch_lines(&root.path().join("home"));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0]["data"]["ms"], before + 2);
    assert_eq!(clock.reads(), before + 2);
}

#[test]
fn a_switch_with_an_unknown_thinking_level_is_rejected_with_one_line() {
    let (root, _, switching) = debug_switching();
    let prepared = bounded_prepare(
        &switching,
        &switch_args("scripted/s.json", Some("nonsense")),
        None,
    );
    let result = outcome(&prepared);
    assert!(!result.0);
    assert_eq!(result.1, "InvalidArguments");
    assert_eq!(switch_lines(&root.path().join("home")).len(), 1);
}

#[test]
fn a_switch_to_a_scripted_model_from_another_session_is_rejected_with_one_line() {
    let (root, _, switching) = debug_switching();
    let prepared = bounded_prepare(&switching, &switch_args("scripted/other.json", None), None);
    let rejection = match prepared {
        Ok(_) => panic!("the switch prepared"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection.code, contract::ErrorCode::InvalidArguments);
    assert_eq!(rejection.message, extensions::START_ONLY);
    assert_eq!(switch_lines(&root.path().join("home")).len(), 1);
}

#[test]
fn a_switch_on_cancelled_reads_is_rejected_with_the_read_code_and_one_line() {
    let reads = Arc::new(crate::switch::Reads::default());
    let (root, _, started) = parts("debug", "scripted/s.json", Arc::clone(&reads));
    let switching = diagnosed(started.unwrap());
    reads.cancel();
    let prepared = bounded_prepare(&switching, &switch_args("scripted/s.json", None), None);
    let rejection = match prepared {
        Ok(_) => panic!("the switch prepared"),
        Err(rejection) => rejection,
    };
    assert_eq!(rejection.code, contract::ErrorCode::Closing);
    assert_eq!(switch_lines(&root.path().join("home")).len(), 1);
}

/// Each outcome above, on an info-started `Parts` and on a `Switching`
/// with no writer: the same outcome, no line, and no added clock read
/// at info.
#[test]
fn every_switch_outcome_matches_without_a_writer_and_reads_nothing_at_info() {
    let cases = [
        ("scripted/s.json", None, false),
        ("scripted/s.json", Some("nonsense"), false),
        ("scripted/other.json", None, false),
        ("scripted/s.json", None, true),
    ];
    for (model, thinking, cancelled) in cases {
        let debug_reads = Arc::new(crate::switch::Reads::default());
        let (debug_root, _, debug_started) =
            parts("debug", "scripted/s.json", Arc::clone(&debug_reads));
        let debug_switching = diagnosed(debug_started.unwrap());
        if cancelled {
            debug_reads.cancel();
        }
        let args = switch_args(model, thinking);
        let debug_outcome = outcome(&bounded_prepare(&debug_switching, &args, None));

        let info_reads = Arc::new(crate::switch::Reads::default());
        let (info_root, info_clock, info_started) =
            parts("info", "scripted/s.json", Arc::clone(&info_reads));
        let info_switching = diagnosed(info_started.unwrap());
        if cancelled {
            info_reads.cancel();
        }
        let info_before = info_clock.reads();
        let info_outcome = outcome(&bounded_prepare(&info_switching, &args, None));
        assert_eq!(
            info_outcome, debug_outcome,
            "{model} {thinking:?} cancelled={cancelled}"
        );
        assert!(switch_lines(&info_root.path().join("home")).is_empty());
        assert_eq!(info_clock.reads(), info_before);

        let plain_reads = Arc::new(crate::switch::Reads::default());
        let (plain_root, _, plain_started) =
            parts("debug", "scripted/s.json", Arc::clone(&plain_reads));
        let plain_switching = undiagnosed(plain_started.unwrap());
        if cancelled {
            plain_reads.cancel();
        }
        let plain_outcome = outcome(&bounded_prepare(&plain_switching, &args, None));
        assert_eq!(
            plain_outcome, debug_outcome,
            "{model} {thinking:?} cancelled={cancelled}"
        );
        assert!(switch_lines(&plain_root.path().join("home")).is_empty());
        let _ = debug_root;
    }
}

#[test]
fn switching_keeps_the_process_start_level() {
    let debug_reads = Arc::new(crate::switch::Reads::default());
    let (debug_root, _, debug_started) =
        parts("debug", "scripted/s.json", Arc::clone(&debug_reads));
    let home = debug_root.path().join("home");
    std::fs::write(
        home.join("config.json"),
        serde_json::json!({"model": "scripted/s.json", "diagnostics": {"level": "info"}})
            .to_string(),
    )
    .unwrap();
    let debug_switching = diagnosed(debug_started.unwrap());
    bounded_prepare(
        &debug_switching,
        &switch_args("scripted/s.json", None),
        None,
    )
    .unwrap_or_else(|rejection| panic!("the switch rejected: {}", rejection.message));
    assert_eq!(switch_lines(&home).len(), 1);

    let info_reads = Arc::new(crate::switch::Reads::default());
    let (info_root, _, info_started) = parts("info", "scripted/s.json", Arc::clone(&info_reads));
    let info_home = info_root.path().join("home");
    std::fs::write(
        info_home.join("config.json"),
        serde_json::json!({"model": "scripted/s.json", "diagnostics": {"level": "debug"}})
            .to_string(),
    )
    .unwrap();
    let info_switching = diagnosed(info_started.unwrap());
    bounded_prepare(&info_switching, &switch_args("scripted/s.json", None), None)
        .unwrap_or_else(|rejection| panic!("the switch rejected: {}", rejection.message));
    assert!(switch_lines(&info_home).is_empty());
}
