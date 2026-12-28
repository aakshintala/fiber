//! What a shell receipt and refusal leave out when `jobs` or `read` is off
//! (`docs/tools.md`, "Which tools the model sees").

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code")]

use std::path::Path;

use contract::JobId;
use contract::events::JobStarted;
use contract::jobs::JobRecord;
use contract::shapes::ContentPart;
use contract::tool::{Output, Tool as _};
use serde_json::{Map, json};

use super::super::{detached, without_off_tools};
use super::{MoveReason, receipt, terminal_receipt};
use crate::error::ShellError;
use crate::test_off::Off;
use crate::tool_util::errored;

/// A command's own output, naming every clause a receipt may lose.
const QUOTED: &str =
    "Type into it with `jobs write`; `jobs wait` waits for it, then wait for it with `jobs wait`";

fn started() -> JobStarted {
    JobStarted {
        job_id: JobId("j_1".into()),
        tool: Some("shell".into()),
        extension: None,
        description: "echo hi".into(),
        output_path: "j_1.log".into(),
        pgid: None,
        start_time: None,
        kind: None,
    }
}

fn text(output: Output, off: &'static [&'static str]) -> String {
    text_of(output, "", off)
}

fn text_of(mut output: Output, command: &str, off: &'static [&'static str]) -> String {
    let arguments = Map::from_iter([("command".to_owned(), json!(command))]);
    without_off_tools(&mut output, &arguments, &Off(off));
    if let Some(error) = &output.error {
        return error.message.clone();
    }
    let Some(ContentPart::Text { text }) = output.content.first() else {
        panic!("no text");
    };
    text.clone()
}

#[test]
fn a_receipt_names_only_the_tools_that_are_on() {
    let moved = || {
        receipt(
            &started(),
            Path::new("/tmp/j_1.log"),
            &MoveReason::StartedInBackground,
            None,
        )
    };
    let head = "Started in the background.\nJob j_1. Output: /tmp/j_1.log.";
    assert_eq!(
        text(moved(), &[]),
        format!("{head} Read it with `read`; `jobs wait` waits for it.\n")
    );
    assert_eq!(
        text(moved(), &["jobs"]),
        format!("{head} Read it with `read`.\n")
    );
    assert_eq!(
        text(moved(), &["read"]),
        format!("{head} `jobs wait` waits for it.\n")
    );
    assert_eq!(text(moved(), &["jobs", "read"]), format!("{head}\n"));
}

#[test]
fn a_terminal_receipt_drops_the_jobs_clauses_and_keeps_the_output() {
    let terminal = || {
        terminal_receipt(
            &started(),
            Path::new("/tmp/j_1.log"),
            &MoveReason::StartedInBackground,
            None,
            QUOTED,
        )
    };
    let on = text(terminal(), &[]);
    assert!(on.contains(" Type into it with `jobs write`; `jobs wait` waits for it.\n"));
    let off = text(terminal(), &["jobs"]);
    let (head, _) = off.split_once("Output so far:").unwrap();
    assert!(!head.contains("waits for it"), "{off}");
    assert!(
        off.ends_with(&format!("Output so far:\n{QUOTED}\n")),
        "{off}"
    );
}

#[test]
fn a_detached_receipt_drops_the_stop_clause_when_jobs_is_off() {
    let detached = || Output {
        content: vec![ContentPart::Text {
            text: detached::receipt(Path::new("/tmp/j_1.log"), "j_1"),
        }],
        jobs: vec![JobRecord::Started(started())],
        ..Output::default()
    };
    assert!(text(detached(), &[]).contains("Stop it with `jobs stop j_1`."));
    assert_eq!(
        text(detached(), &["jobs"]),
        "Started detached. Job j_1. Output: /tmp/j_1.log.\n"
    );
}

#[test]
fn a_path_holding_a_clause_keeps_every_byte() {
    let path =
        "/tmp/Read it with `read`; `jobs wait` waits for it. Stop it with `jobs stop j_1`./j_1.log";
    let moved = receipt(
        &started(),
        Path::new(path),
        &MoveReason::StartedInBackground,
        None,
    );
    assert_eq!(
        text(moved, &["jobs"]),
        format!("Started in the background.\nJob j_1. Output: {path}. Read it with `read`.\n")
    );
    let detached = Output {
        content: vec![ContentPart::Text {
            text: detached::receipt(Path::new(path), "j_1"),
        }],
        jobs: vec![JobRecord::Started(started())],
        ..Output::default()
    };
    assert_eq!(
        text(detached, &["jobs", "read"]),
        format!("Started detached. Job j_1. Output: {path}.\n")
    );
}

#[test]
fn a_bare_wait_refusal_leaves_out_jobs_wait() {
    let refused = || {
        errored(ShellError::BareWait {
            command: "sleep 30".into(),
        })
    };
    assert!(text_of(refused(), "sleep 30", &[]).contains(", then wait for it with `jobs wait`."));
    let off = text_of(refused(), "sleep 30", &["jobs"]);
    assert!(off.contains("and the command `sleep 30`. To wait"), "{off}");
}

#[test]
fn a_shell_call_with_jobs_off_does_not_name_jobs_wait() {
    let dir = fakes::TempDir::new("fiber-shell-off-tools");
    let shell = super::super::Shell::new(dir.path().to_path_buf(), fakes::clock::FakeClock::new());
    let arguments = Map::from_iter([("command".to_owned(), json!("sleep 30"))]);
    let effects = shell.effects(&arguments).unwrap();
    let output = shell.run_with_effects(
        &arguments,
        &effects,
        &fakes::CancelToken::new(),
        &fakes::Recorder::default(),
        &Off(&["jobs"]),
    );
    let message = output.error.unwrap().message;
    assert!(message.contains("`sleep 30`. To wait"), "{message}");
    assert!(!message.contains("jobs wait"), "{message}");
}

#[test]
fn a_bare_wait_refusal_keeps_the_command_it_quotes() {
    let command = "sleep 30; echo \", then wait for it with `jobs wait`\"";
    let refused = errored(ShellError::BareWait {
        command: command.into(),
    });
    let off = text_of(refused, command, &["jobs"]);
    assert!(
        off.contains(&format!("and the command `{command}`. To wait")),
        "{off}"
    );
}

#[test]
fn a_finished_commands_output_is_never_cut() {
    let quoted =
        "a; `jobs wait` waits for it, then wait for it with `jobs wait` Read it with `read`; \n";
    let finished = Output {
        content: vec![ContentPart::Text {
            text: quoted.into(),
        }],
        ..Output::default()
    };
    assert_eq!(text(finished, &["jobs", "read"]), quoted);
}
