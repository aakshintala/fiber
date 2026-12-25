//! What a shell receipt and refusal leave out when `jobs` or `read` is off
//! (`docs/tools.md`, "Which tools the model sees").

#![allow(clippy::unwrap_used, clippy::panic, reason = "test code")]

use std::path::Path;

use contract::JobId;
use contract::events::JobStarted;
use contract::jobs::JobRecord;
use contract::shapes::ContentPart;
use contract::tool::Output;

use super::super::{detached, without_off_tools};
use super::{MoveReason, receipt, terminal_receipt};
use crate::error::ShellError;
use crate::test_off::Off;
use crate::tool_util::errored;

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

fn text(mut output: Output, off: &'static [&'static str]) -> String {
    without_off_tools(&mut output, &Off(off));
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
            "Type into it with `jobs write`",
        )
    };
    let on = text(terminal(), &[]);
    assert!(on.contains(" Type into it with `jobs write`; `jobs wait` waits for it.\n"));
    let off = text(terminal(), &["jobs"]);
    assert!(!off.contains("waits for it"), "{off}");
    assert!(
        off.ends_with("Output so far:\nType into it with `jobs write`\n"),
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
fn a_bare_wait_refusal_leaves_out_jobs_wait() {
    let refused = || {
        errored(ShellError::BareWait {
            command: "sleep 30".into(),
        })
    };
    assert!(text(refused(), &[]).contains(", then wait for it with `jobs wait`."));
    let off = text(refused(), &["jobs"]);
    assert!(off.contains("and the command `sleep 30`. To wait"), "{off}");
}
