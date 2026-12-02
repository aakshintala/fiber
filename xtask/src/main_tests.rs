use super::*;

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
    let diff = changed_test_diff_at(&root, "HEAD").expect("actual working diff");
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
        let error = changed_test_diff_at(&root, "HEAD").expect_err("invalid path rejected");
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
