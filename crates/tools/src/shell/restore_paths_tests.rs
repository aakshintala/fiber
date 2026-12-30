//! Restore declarations protect earlier work without exposing shell syntax to the loop.

use contract::tool::Tool;
use fakes::{TempDir, clock::FakeClock};
use serde_json::json;

use super::Shell;

#[test]
fn shell_declares_named_working_tree_restores() {
    let workspace = TempDir::new("fiber-restore-declarations");
    let shell = Shell::new(workspace.path().to_path_buf(), FakeClock::new());
    for (command, paths) in [
        ("git restore -- person.txt", vec!["person.txt"]),
        (
            "git -c core.autocrlf=false restore -- person.txt",
            vec!["person.txt"],
        ),
        ("git restore -- -person.txt", vec!["-person.txt"]),
        (r"git restore -- person\ name.txt", vec!["person name.txt"]),
        (
            r"git restore -- 'person\name.txt'",
            vec![r"person\name.txt"],
        ),
        ("git restore -- person.txt; printf done", vec!["person.txt"]),
        ("git restore \\\n-- person.txt", vec!["person.txt"]),
        ("git restore person.txt", vec!["person.txt"]),
        ("git checkout -- person.txt", vec!["person.txt"]),
        ("git checkout person.txt", vec!["person.txt"]),
        (
            "git checkout -f HEAD -- person.txt",
            vec!["HEAD", "person.txt"],
        ),
        ("git checkout HEAD person.txt", vec!["HEAD", "person.txt"]),
        (
            "git checkout HEAD -- person.txt",
            vec!["HEAD", "person.txt"],
        ),
        (
            "git restore --source HEAD --worktree person.txt",
            vec!["person.txt"],
        ),
        ("git restore -sHEAD -W -- person.txt", vec!["person.txt"]),
        (
            "git restore --staged --worktree --source=HEAD -- person.txt",
            vec!["person.txt"],
        ),
        ("git restore -SW person.txt", vec!["person.txt"]),
        ("git restore -- './person.txt'", vec!["./person.txt"]),
        ("git -C sub restore -- person.txt", vec!["sub/person.txt"]),
        ("git -Csub restore -- person.txt", vec!["sub/person.txt"]),
        ("git -C '' restore -- person.txt", vec!["person.txt"]),
        (
            "printf ready; git restore -- person.txt",
            vec!["person.txt"],
        ),
        (
            "git restore --source=HEAD -- person.txt",
            vec!["person.txt"],
        ),
        ("git restore --staged person.txt", vec![]),
        ("git restore -S -- person.txt", vec![]),
        ("git restore -- other.txt", vec!["other.txt"]),
        ("git restore -- .", vec!["."]),
        ("git stash", vec![]),
    ] {
        let paths: Vec<_> = paths
            .into_iter()
            .map(|path| workspace.path().join(path))
            .collect();
        assert_eq!(
            shell.restore_paths(&fakes::tool_args(json!({"command": command}))),
            paths,
            "{command}"
        );
    }
    assert_eq!(
        shell.restore_paths(&fakes::tool_args(json!({
            "command": "git restore -- person.txt", "workdir": "sub"
        }))),
        vec![workspace.path().join("sub/person.txt")]
    );
}

#[test]
fn file_tools_declare_attempts_even_when_edit_execution_would_fail() {
    let workspace = TempDir::new("fiber-edit-declarations");
    let files = crate::Files::new(workspace.path().to_path_buf());
    let arguments = fakes::tool_args(json!({"path": "alias.txt"}));
    assert_eq!(files.edit().edit_path(&arguments), Some("alias.txt".into()));
    assert_eq!(
        files.write().edit_path(&arguments),
        Some("alias.txt".into())
    );
}
