#![allow(clippy::unwrap_used, reason = "test failures are the assertion")]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn report_writer(home: PathBuf, fallback_workspace: PathBuf) -> tui::WriteFeedback {
    let clock: Arc<dyn contract::clock::Clock> = fakes::clock::FakeClock::new();
    super::terminal_feedback_writer(home, fallback_workspace, "test-version".to_owned(), clock)
}

fn fixture(
    name: &str,
) -> (
    fakes::TempDir,
    PathBuf,
    PathBuf,
    PathBuf,
    (PathBuf, PathBuf),
) {
    let root = fakes::TempDir::under(Path::new("/tmp"), name);
    let home = root.path().join("home");
    let launch_workspace = root.path().join("launch-workspace");
    let submitted_workspace = root.path().join("submitted-workspace");
    support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(&launch_workspace).unwrap();
    fs::create_dir_all(&submitted_workspace).unwrap();
    let launch_config = invalid_repository_config(&launch_workspace);
    let submitted_config = invalid_repository_config(&submitted_workspace);
    (
        root,
        home,
        launch_workspace,
        submitted_workspace,
        (launch_config, submitted_config),
    )
}

fn invalid_repository_config(workspace: &Path) -> PathBuf {
    let config = workspace.join(".fiber/config.json");
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    fs::write(&config, "{").unwrap();
    config
}

#[test]
fn feedback_report_uses_submitted_workspace_for_path_and_doctor() {
    let (_root, home, launch_workspace, submitted_workspace, (launch_config, submitted_config)) =
        fixture("main-feedback-submitted-workspace");
    let writer = report_writer(home, launch_workspace);

    let done = writer("the sound", Some(&submitted_workspace), None, &[])
        .expect("feedback report is written");

    assert_eq!(done.path.parent(), Some(submitted_workspace.as_path()));
    let report = fs::read_to_string(done.path).unwrap();
    assert!(
        report.contains(&format!("{} is not valid JSON", submitted_config.display())),
        "{report}"
    );
    assert!(
        !report.contains(&format!("{} is not valid JSON", launch_config.display())),
        "{report}"
    );
}

#[test]
fn feedback_report_falls_back_to_launch_workspace_without_a_submission() {
    let (_root, home, launch_workspace, _submitted_workspace, (launch_config, submitted_config)) =
        fixture("main-feedback-launch-workspace-fallback");
    let writer = report_writer(home, launch_workspace.clone());

    let done = writer("the sound", None, None, &[]).expect("feedback report is written");

    assert_eq!(done.path.parent(), Some(launch_workspace.as_path()));
    let report = fs::read_to_string(done.path).unwrap();
    assert!(
        report.contains(&format!("{} is not valid JSON", launch_config.display())),
        "{report}"
    );
    assert!(
        !report.contains(&format!("{} is not valid JSON", submitted_config.display())),
        "{report}"
    );
}
