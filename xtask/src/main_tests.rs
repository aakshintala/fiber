use super::*;
use std::os::unix::process::CommandExt as _;
use std::process::Stdio;

#[test]
fn changed_test_diff_contains_tracked_and_untracked_changes() {
    let root = std::env::temp_dir().join(format!("fiber-changed-diff-{}", std::process::id()));
    if root.exists() {
        fs::remove_dir_all(&root).expect("remove previous fixture");
    }
    fs::create_dir_all(&root).expect("fixture directory");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .status()
            .expect("git starts");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    fs::write(root.join("tracked.rs"), "fn before() {}\n").expect("tracked fixture");
    git(&["add", "tracked.rs"]);
    git(&["commit", "-qm", "fixture"]);
    fs::write(root.join("tracked.rs"), "fn after() {}\n").expect("tracked edit");
    fs::write(root.join("added.rs"), "#[test] fn added() {}\n").expect("untracked addition");
    let diff = changed_test_diff(&root, "HEAD").expect("actual working diff");
    assert!(diff.contains("-fn before() {}"));
    assert!(diff.contains("+fn after() {}"));
    assert!(diff.contains("+++ b/added.rs"));
    assert!(diff.contains("+#[test] fn added() {}"));
    fs::remove_dir_all(root).expect("remove test fixture");
}

#[test]
fn changed_test_diff_rejects_newline_and_carriage_return_paths() {
    let root = std::env::temp_dir().join(format!("fiber-invalid-diff-{}", std::process::id()));
    if root.exists() {
        fs::remove_dir_all(&root).expect("remove previous fixture");
    }
    fs::create_dir_all(&root).expect("fixture directory");
    let git = |args: &[&str]| {
        let status = Command::new("git")
            .arg("-C")
            .arg(&root)
            .args(args)
            .status()
            .expect("git starts");
        assert!(status.success(), "git {args:?}");
    };
    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "test@example.invalid"]);
    git(&["config", "user.name", "test"]);
    fs::write(root.join("base"), "base\n").expect("base fixture");
    git(&["add", "base"]);
    git(&["commit", "-qm", "fixture"]);
    for invalid in ["bad\nname.rs", "bad\rname.rs"] {
        fs::write(root.join(invalid), "#[test] fn added() {}\n").expect("invalid path fixture");
        let error = changed_test_diff(&root, "HEAD").expect_err("invalid path rejected");
        assert!(error.contains("cannot be represented"), "{error}");
        fs::remove_file(root.join(invalid)).expect("remove test file");
    }
    fs::remove_dir_all(root).expect("remove test fixture");
}
#[test]
fn rules_test_changes_must_be_rust_and_owned_by_a_workspace_package() {
    let members = workspace_members().expect("workspace metadata");
    let changed = [
        "crates/main/Cargo.toml".to_owned(),
        "research/outside.rs".to_owned(),
        "crates/main/src/lib.rs".to_owned(),
    ];
    assert_eq!(
        rules_changed_rust_files(&changed, &members),
        vec!["crates/main/src/lib.rs".to_owned()]
    );
}

#[test]
fn the_fiber_workspace_lists_tests_for_the_stress_job() {
    let members = workspace_members().expect("cargo metadata");
    assert!(
        members.contains_key("xtask"),
        "the stress planner lists only when the workspace has this package"
    );
}

#[test]
fn only_a_test_target_declaring_test_false_is_unrun() {
    let packages = vec![serde_json::json!({
        "name": "main",
        "version": "0.0.0",
        "manifest_path": "/ws/crates/main/Cargo.toml",
        "dependencies": [],
        "targets": [
            {"kind": ["lib"], "test": false, "src_path": "/ws/crates/main/src/lib.rs"},
            {"kind": ["example"], "test": false, "src_path": "/ws/crates/main/examples/e.rs"},
            {"kind": ["test"], "test": false, "src_path": "/ws/crates/main/tests/journeys.rs"},
            {"kind": ["test"], "test": true, "src_path": "/ws/crates/main/tests/normal.rs"},
            {"kind": ["test"], "src_path": "/ws/crates/main/tests/absent.rs"},
        ],
    })];
    let members = members_from("/ws", &packages);
    assert_eq!(
        members["main"].unrun_tests,
        vec!["crates/main/tests/journeys.rs".to_owned()]
    );
}

const MUTANTS_INPUT_PROBE: &str = "XTASK_MUTANTS_INPUT_PROBE";

fn run_mutants_input_probe(
    temp: &fakes::TempDir,
    case: &str,
    touched_failed: bool,
) -> std::process::Output {
    let mut command = Command::new(std::env::current_exe().expect("test executable"));
    command
        .args(["--exact", "tests::mutants_input_probe", "--nocapture"])
        .env(MUTANTS_INPUT_PROBE, case)
        .env("HEAD_FAILURES", temp.path().join("head-failures"))
        .env("BASE_LIST", temp.path().join("base-list"))
        .env("BASE_FAILED", temp.path().join("base-failed"))
        .env("BASE_EXECUTED", temp.path().join("base-executed"))
        .env("MUTANTS_FILTER_OUT", temp.path().join("filter.toml"));
    if touched_failed {
        command.env("TOUCHED_FAILED", "true");
    } else {
        command.env_remove("TOUCHED_FAILED");
    }
    let child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("mutants-input probe starts");
    fakes::wait_output(child, "mutants-input probe")
}

fn write_base_red_mutants_input(temp: &fakes::TempDir) {
    let id = "main::suite base_red_case\n";
    temp.write("head-failures", id);
    temp.write("base-list", id);
    temp.write("base-failed", id);
    temp.write("base-executed", id);
}

#[test]
fn mutants_input_probe() {
    let Some(case) = std::env::var_os(MUTANTS_INPUT_PROBE) else {
        return;
    };
    assert_eq!(
        run(&["verdict".to_owned(), "--mutants-input".to_owned()]),
        Ok(true)
    );
    let filter = std::env::var_os("MUTANTS_FILTER_OUT").expect("filter path");
    let filter = std::path::PathBuf::from(filter);
    match case.to_str().expect("probe case is UTF-8") {
        "base-red" => assert!(
            fs::read_to_string(filter)
                .expect("eligible input writes a filter")
                .contains("base_red_case"),
            "base-red failure must be excluded from mutant execution"
        ),
        "touched-retry" => assert!(
            !filter.exists(),
            "a touched test passing only on retry must not enable mutant execution"
        ),
        other => panic!("unknown mutants-input probe case {other}"),
    }
}

#[test]
fn mutants_input_allows_base_red_only_failures() {
    let temp = fakes::TempDir::new("xtask-mutants-input-base-red");
    write_base_red_mutants_input(&temp);
    let output = run_mutants_input_probe(&temp, "base-red", false);
    assert!(
        output.status.success(),
        "base-red mutants-input probe failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("eligible=true"),
        "base-red-only failures must be eligible: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        fs::read_to_string(temp.path().join("filter.toml"))
            .expect("eligible input writes a filter")
            .contains("base_red_case")
    );
}

#[test]
fn mutants_input_rejects_touched_retry_failures() {
    let temp = fakes::TempDir::new("xtask-mutants-input-touched-retry");
    write_base_red_mutants_input(&temp);
    let output = run_mutants_input_probe(&temp, "touched-retry", true);
    assert!(
        output.status.success(),
        "touched-retry mutants-input probe failed:\n{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("eligible=false"),
        "touched retry must keep mutant eligibility closed: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !temp.path().join("filter.toml").exists(),
        "ineligible input must not write a filter"
    );
}

const PLAN_PROBE: &str = "XTASK_PLAN_PROBE";

#[test]
fn plan_probe() {
    let Ok(args) = std::env::var(PLAN_PROBE) else {
        return;
    };
    let args: Vec<String> = args.split_terminator('\n').map(str::to_owned).collect();
    assert_eq!(run(&args), Ok(true));
}

/// The arguments the Plan step of `ci.yml` builds for an unlabelled draft
/// on `head_ref` with 40 mutants, one per line.
fn workflow_plan_args(head_ref: &str) -> String {
    let workflow = include_str!("../../.github/workflows/ci.yml");
    assert!(
        workflow.contains("HEAD_REF: ${{ github.event.pull_request.head.ref }}\n"),
        "the Plan step must set HEAD_REF to the head branch"
    );
    let (_, rest) = workflow
        .split_once("args=(--base")
        .expect("the Plan step builds its arguments");
    let (assignment, _) = rest.split_once(")\n").expect("the arguments close");
    let script = format!("args=(--base{assignment})\nprintf '%s\\n' plan \"${{args[@]}}\"");
    let child = Command::new("bash")
        .args(["-euc", &script])
        .env("BASE", "HEAD")
        .env("MODE", "crates")
        .env("PACKAGES", "log")
        .env("GITHUB_EVENT_NAME", "pull_request")
        .env("DRAFT", "true")
        .env("BUG", "false")
        .env("LABELS", "")
        .env("HEAD_REF", head_ref)
        .env("count", "40")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()
        .expect("bash starts");
    let output = fakes::wait_output(child, "Plan step arguments");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("arguments are UTF-8")
}

#[test]
fn the_workflows_plan_step_runs_mutants_on_an_unlabelled_yard_draft() {
    for (head_ref, expected) in [
        ("yard/t-1", "mutants=true"),
        ("feature/t-1", "mutants=false"),
    ] {
        let child = Command::new(std::env::current_exe().expect("test executable"))
            .args(["--exact", "tests::plan_probe", "--nocapture"])
            .env(PLAN_PROBE, workflow_plan_args(head_ref))
            .env_remove("GITHUB_STEP_SUMMARY")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()
            .expect("plan probe starts");
        let output = fakes::wait_output(child, "plan probe");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success(),
            "{head_ref}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(
            stdout.lines().any(|line| line == expected),
            "{head_ref}: expected {expected}: {stdout}"
        );
    }
}
