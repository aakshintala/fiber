use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use contract::ErrorCode;
use contract::events::FileChange;
use contract::shapes::Effect;
use contract::tool::Tool;
use fakes::Deadline;
use fakes::{CancelToken, Recorder, TempDir};
use serde_json::json;

use super::{existing, line_changes, line_count, read_present, reversible};
use crate::Files;
use crate::files::path_text;

const DEADLINE: Duration = Duration::from_secs(10);

fn code(output: &contract::tool::Output) -> Option<ErrorCode> {
    output.error.as_ref().map(|error| error.code.clone())
}

fn canonical(path: &Path) -> std::path::PathBuf {
    fs::canonicalize(path).unwrap()
}

fn resolved(dir: &Path, name: &str) -> std::path::PathBuf {
    canonical(dir).join(name)
}

#[test]
fn creating_a_file_reports_its_size_and_adds_every_line() {
    let dir = TempDir::new("fiber-write-create");
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "sub/a.txt", "content": "x\ny\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    let path = resolved(dir.path(), "sub").join("a.txt");
    assert_eq!(fs::read(&path).unwrap(), b"x\ny\n");
    assert_eq!(
        fakes::text_of(&output),
        format!("Created {}: 4 bytes, 2 lines.", path_text(&path))
    );
    assert_eq!(
        output.changes,
        Some(vec![FileChange {
            path: path_text(&path),
            added: 2,
            removed: 0,
        }])
    );
}

#[test]
fn a_call_without_content_fails_invalid_arguments() {
    let dir = TempDir::new("fiber-write-args");
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::InvalidArguments));
    assert!(
        fakes::text_of(&output).starts_with("The arguments do not fit the schema:"),
        "{}",
        fakes::text_of(&output)
    );
    assert!(!dir.path().join("a.txt").exists());
}

#[test]
fn a_new_file_is_stored_as_given() {
    let dir = TempDir::new("fiber-write-as-given");
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "a\r\nb"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"a\r\nb");
    assert!(
        fakes::text_of(&output).contains("4 bytes, 2 lines."),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn replacing_after_a_read_keeps_crlf_and_the_byte_order_mark() {
    let dir = TempDir::new("fiber-write-crlf");
    let path = dir.path().join("a.txt");
    let mut bytes = vec![0xEF, 0xBB, 0xBF];
    bytes.extend_from_slice(b"a\r\nb\r\n");
    fs::write(&path, &bytes).unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "a\nc\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(&path).unwrap(), b"\xEF\xBB\xBFa\r\nc\r\n");
    assert!(
        fakes::text_of(&output).starts_with("Replaced "),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn replacing_an_unread_file_was_not_read() {
    let dir = TempDir::new("fiber-write-unread");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::StaleFile));
    assert!(
        fakes::text_of(&output).contains("was not read in this context"),
        "{}",
        fakes::text_of(&output)
    );
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"old\n");
}

#[test]
fn replacing_after_an_external_change_says_it_changed() {
    let dir = TempDir::new("fiber-write-changed");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    fs::write(dir.path().join("a.txt"), "edited\n").unwrap();
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::StaleFile));
    assert!(
        fakes::text_of(&output).contains("changed since it was read"),
        "{}",
        fakes::text_of(&output)
    );
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"edited\n");
}

#[test]
fn replacing_after_the_sessions_own_write_needs_no_read() {
    let dir = TempDir::new("fiber-write-own");
    let files = Files::new(dir.path().to_path_buf());
    files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "a\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "b\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"b\n");
}

#[test]
fn a_reread_after_an_external_edit_lets_the_replace_land() {
    let dir = TempDir::new("fiber-write-reread");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    fs::write(dir.path().join("a.txt"), "formatted\n").unwrap();
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "done\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"done\n");
}

#[test]
fn two_replacing_writes_after_one_read_do_not_mix() {
    let dir = TempDir::new("fiber-write-race");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let path = resolved(dir.path(), "a.txt");
    let held_locks = files.locks();
    let hold = held_locks.lock(&path);
    let first = files.write();
    let second = files.write();
    let (left_tx, left_rx) = mpsc::channel();
    let (right_tx, right_rx) = mpsc::channel();
    thread::spawn(move || {
        left_tx
            .send(first.run(
                &fakes::tool_args(json!({"path": "a.txt", "content": "AAA\n"})),
                &CancelToken::new(),
                &Recorder::default(),
            ))
            .unwrap();
    });
    thread::spawn(move || {
        right_tx
            .send(second.run(
                &fakes::tool_args(json!({"path": "a.txt", "content": "BBB\n"})),
                &CancelToken::new(),
                &Recorder::default(),
            ))
            .unwrap();
    });
    let locks = files.locks();
    fakes::wait_until(
        "both writes to be waiting on the path",
        Deadline::after(DEADLINE),
        move || locks.waiting() == 2,
    );
    drop(hold);
    let left = Deadline::after(DEADLINE)
        .recv(&left_rx)
        .expect("waited 10s for the first write");
    let right = Deadline::after(DEADLINE)
        .recv(&right_rx)
        .expect("waited 10s for the second write");
    let outputs = [left, right];
    assert_eq!(
        outputs
            .iter()
            .filter(|output| output.error.is_none())
            .count(),
        1
    );
    assert_eq!(
        outputs
            .iter()
            .filter(|output| code(output) == Some(ErrorCode::StaleFile))
            .count(),
        1
    );
    let body = fs::read(&path).unwrap();
    assert!(body == b"AAA\n" || body == b"BBB\n", "{body:?}");
}

#[test]
fn a_held_lock_blocks_write_until_it_is_released() {
    let dir = TempDir::new("fiber-write-lock");
    let files = Files::new(dir.path().to_path_buf());
    let path = resolved(dir.path(), "a.txt");
    let locks = files.locks();
    let hold = locks.lock(&path);
    let write = files.write();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        done_tx
            .send(write.run(
                &fakes::tool_args(json!({"path": "a.txt", "content": "hi\n"})),
                &CancelToken::new(),
                &Recorder::default(),
            ))
            .unwrap();
    });
    let locks = files.locks();
    fakes::wait_until(
        "write to be waiting on the path",
        Deadline::after(DEADLINE),
        move || locks.waiting() == 1,
    );
    assert!(done_rx.try_recv().is_err());
    drop(hold);
    let output = Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("waited 10s for write to finish");
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(&path).unwrap(), b"hi\n");
}

#[test]
fn a_retargeted_symlink_writes_nothing() {
    let dir = TempDir::new("fiber-write-retarget");
    fs::write(dir.path().join("a.txt"), "A\n").unwrap();
    fs::write(dir.path().join("b.txt"), "B\n").unwrap();
    symlink("a.txt", dir.path().join("link")).unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let arguments = fakes::tool_args(json!({"path": "link", "content": "new\n"}));
    files.write().effects(&arguments).unwrap();
    fs::remove_file(dir.path().join("link")).unwrap();
    symlink("b.txt", dir.path().join("link")).unwrap();
    let output = files
        .write()
        .run(&arguments, &CancelToken::new(), &Recorder::default());
    assert_eq!(code(&output), Some(ErrorCode::PathChanged));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"A\n");
    assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"B\n");
}

#[test]
fn a_symlink_retargeted_while_the_lock_is_held_writes_nothing() {
    let dir = TempDir::new("fiber-write-window");
    fs::write(dir.path().join("a.txt"), "A\n").unwrap();
    fs::write(dir.path().join("b.txt"), "B\n").unwrap();
    symlink("a.txt", dir.path().join("link")).unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let target = resolved(dir.path(), "a.txt");
    let locks = files.locks();
    let hold = locks.lock(&target);
    let write = files.write();
    let (done_tx, done_rx) = mpsc::channel();
    thread::spawn(move || {
        done_tx
            .send(write.run(
                &fakes::tool_args(json!({"path": "link", "content": "new\n"})),
                &CancelToken::new(),
                &Recorder::default(),
            ))
            .unwrap();
    });
    let locks = files.locks();
    fakes::wait_until(
        "write to be waiting on the old target",
        Deadline::after(DEADLINE),
        move || locks.waiting() == 1,
    );
    fs::remove_file(dir.path().join("link")).unwrap();
    symlink("b.txt", dir.path().join("link")).unwrap();
    drop(hold);
    let output = Deadline::after(DEADLINE)
        .recv(&done_rx)
        .expect("waited 10s for write to finish");
    assert_eq!(code(&output), Some(ErrorCode::PathChanged));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"A\n");
    assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"B\n");
}

#[test]
fn writing_a_directory_is_unsupported() {
    let dir = TempDir::new("fiber-write-dir");
    fs::create_dir(dir.path().join("sub")).unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "sub", "content": "x"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::UnsupportedFile));
    assert!(
        fakes::text_of(&output).contains("directory"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn forget_makes_the_next_replace_stale() {
    let dir = TempDir::new("fiber-write-forget");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    files.forget();
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::StaleFile));
    assert!(
        fakes::text_of(&output).contains("was not read"),
        "{}",
        fakes::text_of(&output)
    );
}

#[test]
fn creating_is_reversible_and_replacing_is_not() {
    let dir = TempDir::new("fiber-write-effects");
    let files = Files::new(dir.path().to_path_buf());
    let create = files
        .write()
        .effects(&fakes::tool_args(
            json!({"path": "a.txt", "content": "x\n"}),
        ))
        .unwrap();
    assert_eq!(create.declared.effects, vec![Effect::Writes]);
    assert!(create.declared.reversible);
    let path = resolved(dir.path(), "a.txt");
    assert_eq!(create.subject, Some(path_text(&path)));
    assert_eq!(
        create.prefix,
        Some(format!("{}/", path_text(&canonical(dir.path()))))
    );
    files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "x\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let replace = files
        .write()
        .effects(&fakes::tool_args(
            json!({"path": "a.txt", "content": "y\n"}),
        ))
        .unwrap();
    assert!(!replace.declared.reversible);
    assert_eq!(replace.declared.effects, vec![Effect::Writes]);
}

#[test]
fn a_replaced_files_changes_are_the_line_diff() {
    let dir = TempDir::new("fiber-write-diff");
    fs::write(dir.path().join("a.txt"), "a\nb\nc\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "a\nx\nc\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    let path = path_text(&resolved(dir.path(), "a.txt"));
    assert_eq!(
        output.changes,
        Some(vec![FileChange {
            path,
            added: 1,
            removed: 1,
        }])
    );
}

#[test]
fn a_non_utf8_file_counts_every_line_added_and_removed() {
    let old = b"\xff\n\xfe";
    let new = b"a\nb\n";
    assert_eq!(line_changes(old, new), (line_count(new), line_count(old)));
    assert_eq!(line_count(old), 2);
    assert_eq!(line_count(new), 2);
}

#[test]
fn a_symlink_to_a_missing_target_creates_the_target() {
    let dir = TempDir::new("fiber-write-symlink");
    symlink("missing.txt", dir.path().join("link")).unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "link", "content": "hi\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(dir.path().join("missing.txt")).unwrap(), b"hi\n");
}

#[test]
fn a_parent_that_is_a_file_writes_nothing() {
    let dir = TempDir::new("fiber-write-parent");
    fs::write(dir.path().join("f"), "x").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "f/child", "content": "nope"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert_eq!(fs::read(dir.path().join("f")).unwrap(), b"x");
    assert!(!dir.path().join("f").join("child").exists());
}

#[test]
fn a_diff_that_is_not_one_line_each_way_is_counted() {
    let dir = TempDir::new("fiber-write-diff-two");
    fs::write(dir.path().join("a.txt"), "a\nb\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "z\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    let path = path_text(&resolved(dir.path(), "a.txt"));
    assert_eq!(
        output.changes,
        Some(vec![FileChange {
            path,
            added: 1,
            removed: 2,
        }])
    );
}

#[test]
fn an_unsearchable_path_is_not_a_reversible_create() {
    let dir = TempDir::new("fiber-write-unsearch");
    let locked = dir.path().join("locked");
    fs::create_dir(&locked).unwrap();
    fakes::set_mode(&locked, 0o000);
    let child = locked.join("a.txt");
    assert!(!reversible(&child));
    let err = existing(&child).unwrap_err();
    fakes::set_mode(&locked, 0o755);
    assert!(matches!(err, crate::error::FileError::CouldNotWrite { .. }));
    assert_eq!(err.code(), ErrorCode::ToolError);
    assert!(err.to_string().contains("a.txt"), "{err}");
}

#[test]
fn a_file_that_vanishes_before_the_write_reads_it_is_a_create() {
    let dir = TempDir::new("fiber-write-vanished");
    let got = read_present(&dir.path().join("gone")).unwrap();
    assert!(got.is_none());
}

#[test]
fn an_unreadable_file_is_not_replaced() {
    let dir = TempDir::new("fiber-write-unreadable");
    let path = dir.path().join("a.txt");
    fs::write(&path, "old\n").unwrap();
    fakes::set_mode(&path, 0o000);
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    fakes::set_mode(&path, 0o644);
    assert_eq!(code(&output), Some(ErrorCode::ToolError));
    assert_eq!(fs::read(&path).unwrap(), b"old\n");
}

#[test]
fn a_read_only_file_keeps_its_mode() {
    let dir = TempDir::new("fiber-write-mode");
    let path = dir.path().join("a.txt");
    fs::write(&path, "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o444);
    fs::set_permissions(&path, perms).unwrap();
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(&path).unwrap(), b"new\n");
    assert_eq!(
        fs::metadata(&path).unwrap().permissions().mode() & 0o777,
        0o444
    );
}

#[test]
fn a_write_inside_a_protected_path_advances_the_baseline() {
    use crate::shell::sandbox::protected::ProtectedPaths;
    let dir = TempDir::new("fiber-write-protected");
    let fiber = dir.path().join(".fiber");
    std::fs::create_dir_all(&fiber).unwrap();
    std::fs::write(fiber.join("keep.txt"), b"original\n").unwrap();
    let home = dir.path().join("fiber-home");
    let (handle, _) = ProtectedPaths::open(
        &home,
        dir.path(),
        "git",
        crate::BASELINE_IDENTITY_BOUND,
        &support::clock::System,
    )
    .expect("protection opens");
    // The baseline is taken before the approved write lands.
    let begin = handle
        .begin(
            dir.path(),
            "git",
            crate::BASELINE_IDENTITY_BOUND,
            &support::clock::System,
        )
        .expect("begin snapshots");
    let files =
        Files::new(dir.path().to_path_buf()).with_protection(std::sync::Arc::clone(&handle));
    files.read().run(
        &fakes::tool_args(json!({"path": ".fiber/keep.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": ".fiber/keep.txt", "content": "approved\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    // A shell change after the approved write restores to the approved
    // content, never to what was there before it.
    std::fs::write(fiber.join("keep.txt"), b"shell\n").unwrap();
    let report = begin.guard.finish();
    assert_eq!(report.restored, vec![".fiber".to_owned()]);
    assert_eq!(
        std::fs::read(fiber.join("keep.txt")).unwrap(),
        b"approved\n",
        "the end restores to the approved write"
    );
}

#[test]
fn a_successful_replace_logs_the_stored_hash_and_resolved_path() {
    let dir = TempDir::new("fiber-write-seen-replace");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    files.read().run(
        &fakes::tool_args(json!({"path": "a.txt"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    let path = resolved(dir.path(), "a.txt");
    let hash = crate::files::hash_bytes("new\n".as_bytes());
    assert_eq!(
        output.details,
        Some(json!({"file_seen": {"path": path_text(&path), "hash": hash}}))
    );
}

#[test]
fn a_successful_create_logs_the_stored_hash_and_resolved_path() {
    let dir = TempDir::new("fiber-write-seen-create");
    let files = Files::new(dir.path().to_path_buf());
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "sub/a.txt", "content": "x\ny\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    let path = resolved(dir.path(), "sub").join("a.txt");
    let hash = crate::files::hash_bytes("x\ny\n".as_bytes());
    assert_eq!(
        output.details,
        Some(json!({"file_seen": {"path": path_text(&path), "hash": hash}}))
    );
}

#[test]
fn a_seeded_hash_permits_a_replace_but_changed_bytes_fail_changed() {
    use std::collections::BTreeMap;
    let dir = TempDir::new("fiber-write-seeded");
    fs::write(dir.path().join("a.txt"), "v1\n").unwrap();
    let path = resolved(dir.path(), "a.txt");
    let hash = crate::files::hash_bytes("v1\n".as_bytes());
    let seen = BTreeMap::from([(path, hash)]);
    let files = Files::new(dir.path().to_path_buf()).with_seen(seen);
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "a.txt", "content": "v2\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert!(output.error.is_none(), "{}", fakes::text_of(&output));
    assert_eq!(fs::read(dir.path().join("a.txt")).unwrap(), b"v2\n");
    // The file changed outside the session after the seeding hash was
    // taken: the same seeded record now refuses with the changed message.
    fs::write(dir.path().join("b.txt"), "v1\n").unwrap();
    let b = resolved(dir.path(), "b.txt");
    let files = Files::new(dir.path().to_path_buf()).with_seen(BTreeMap::from([(
        b,
        crate::files::hash_bytes("v1\n".as_bytes()),
    )]));
    fs::write(dir.path().join("b.txt"), "outside\n").unwrap();
    let output = files.write().run(
        &fakes::tool_args(json!({"path": "b.txt", "content": "v2\n"})),
        &CancelToken::new(),
        &Recorder::default(),
    );
    assert_eq!(code(&output), Some(ErrorCode::StaleFile));
    assert!(
        fakes::text_of(&output).contains("changed since it was read"),
        "{}",
        fakes::text_of(&output)
    );
    assert_eq!(fs::read(dir.path().join("b.txt")).unwrap(), b"outside\n");
}

#[test]
fn a_stale_refusal_leaves_out_read_it_first_when_read_is_off() {
    let dir = TempDir::new("fiber-write-read-off");
    fs::write(dir.path().join("a.txt"), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let refused = |off| {
        files.write().run_asking(
            &fakes::tool_args(json!({"path": "a.txt", "content": "new\n"})),
            &CancelToken::new(),
            &Recorder::default(),
            &crate::test_off::Off(off),
        )
    };
    let on = refused(&[]);
    assert!(fakes::text_of(&on).ends_with("in this context. Read it first.\n"));
    let off = refused(&["read"]);
    assert_eq!(code(&off), Some(ErrorCode::StaleFile));
    assert!(fakes::text_of(&off).ends_with("in this context.\n"));
    assert!(off.error.unwrap().message.ends_with("in this context."));
}

#[test]
fn a_stale_refusal_keeps_the_path_it_quotes() {
    let dir = TempDir::new("fiber-write-read-off-path");
    let name = "a Read it first. b.txt";
    fs::write(dir.path().join(name), "old\n").unwrap();
    let files = Files::new(dir.path().to_path_buf());
    let off = files.write().run_asking(
        &fakes::tool_args(json!({"path": name, "content": "new\n"})),
        &CancelToken::new(),
        &Recorder::default(),
        &crate::test_off::Off(&["read"]),
    );
    let message = off.error.expect("stale").message;
    assert!(message.contains(name), "{message}");
    assert!(message.ends_with("in this context."), "{message}");
}
