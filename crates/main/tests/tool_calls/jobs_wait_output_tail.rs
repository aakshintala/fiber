//! A real background shell completion carries its output tail through `jobs wait`.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code"
)]

use crate::support;

use std::fs;
use std::io::Write;

use fakes::{ProviderServer, Request};
use serde_json::{Value, json};
use support::{Setup, StdoutRun, function_call, hello, run_to_exit, stream};

/// Returns a tool result's text from its completed call.
fn tool_result(lines: &[Value], name: &str) -> String {
    let call = lines
        .iter()
        .find(|line| line["kind"] == "tool_call_requested" && line["payload"]["name"] == name)
        .unwrap_or_else(|| {
            let kinds_and_names: Vec<_> = lines
                .iter()
                .map(|line| {
                    (
                        line["kind"].as_str().unwrap_or("?"),
                        line["payload"]["name"].as_str().unwrap_or(""),
                    )
                })
                .collect();
            panic!("tool call {name:?} was not requested; kinds/names: {kinds_and_names:?}");
        });
    let action = &call["action_id"];
    lines
        .iter()
        .find(|line| line["kind"] == "tool_call_completed" && line["action_id"] == *action)
        .expect("tool call completed")["payload"]["content"][0]["text"]
        .as_str()
        .expect("text result")
        .to_owned()
}

/// Returns the output of the background shell call, whatever its receipt says.
fn background_output(input: &[Value]) -> Option<&str> {
    input
        .iter()
        .find(|item| item["type"] == "function_call_output" && item["call_id"] == "call_background")
        .and_then(|item| item["output"].as_str())
}

/// Parses a job id from a background-start receipt.
fn receipt_id(output: &str) -> Option<&str> {
    output
        .strip_prefix("Started in the background.\nJob ")
        .and_then(|line| line.split_once('.').map(|(id, _)| id))
}

/// Reads the background shell result from the provider's second request.
fn receipt_output(requests: &[Request]) -> Option<String> {
    let body: Value = serde_json::from_slice(&requests.get(1)?.body).ok()?;
    background_output(body["input"].as_array()?).map(str::to_owned)
}

/// A completion writer in `background::to_completed_reported` reads this
/// shell's real output file; the next production `jobs wait` reads that
/// stored completion from the registry.
#[test]
fn a_real_background_completion_returns_its_output_tail_from_jobs_wait() {
    let setup = Setup::new();
    let ready_fifo = setup.workspace().join("ready.fifo");
    fakes::fifo(&ready_fifo);
    let ready = fakes::children::Ready::at(&ready_fifo, &|| setup.deadline.left());
    let release_fifo = setup.workspace().join("release.fifo");
    fakes::fifo(&release_fifo);
    let mut release = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&release_fifo)
        .expect("the background release fifo opens");
    let script_path = setup.workspace().join("background.sh");
    let script = format!(
        "printf 'one\\ntwo\\nthree\\n'\nprintf '%s\\n' \"$$\" > {}\nIFS= read -r line < {}\n",
        fakes::shell_quote(&ready_fifo),
        fakes::shell_quote(&release_fifo),
    );
    fs::write(&script_path, script).expect("the background script is written");
    let command = format!("/bin/sh {}", fakes::shell_quote(&script_path));
    let rule_command = command.clone();
    let provider = ProviderServer::start_responding(move |request: &Request| {
        let body: Value = serde_json::from_slice(&request.body).expect("provider request JSON");
        let input = body["input"].as_array().expect("provider input array");

        let Some(background_output) = background_output(input) else {
            return stream(&[function_call(
                "call_background",
                "shell",
                &json!({"command": command, "run_in_background": true}),
            )]);
        };

        let waited = input
            .iter()
            .any(|item| item["type"] == "function_call_output" && item["call_id"] == "call_wait");
        if waited {
            return hello();
        }

        let Some(id) = receipt_id(background_output) else {
            return hello();
        };
        stream(&[function_call(
            "call_wait",
            "jobs",
            &json!({"action": "wait", "job_id": id, "timeout_ms": 30000}),
        )])
    })
    .unwrap();
    provider.hold_from(2, fakes::deadline::BUDGET);
    setup.provider(&provider);
    fs::write(
        setup.home().join("rules"),
        format!(
            "{}\n",
            json!({"decision": "allow", "tool": "shell", "prefix": rule_command})
        ),
    )
    .unwrap();

    let (output, receipt_arrived, ready_timed_out) = std::thread::scope(|scope| {
        let provider = &provider;
        let release = &mut release;
        let release_response = scope.spawn(move || {
            let receipt_arrived =
                provider.await_requests(2, fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN));
            let has_job_receipt = receipt_output(&provider.requests())
                .as_deref()
                .and_then(receipt_id)
                .is_some();
            let ready_timed_out = match (receipt_arrived, has_job_receipt) {
                (true, true) => {
                    let ready_wait = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        ready.wait(fakes::Deadline::after(fakes::MUST_SUCCEED_WITHIN))
                    }));
                    match ready_wait {
                        Ok(_) => false,
                        Err(payload) => {
                            let timed_out =
                                payload.downcast_ref::<String>().is_some_and(|message| {
                                    message.starts_with("waited ")
                                        && message.contains(" for a ready line from ")
                                });
                            if !timed_out {
                                std::panic::resume_unwind(payload);
                            }
                            true
                        }
                    }
                }
                _ => false,
            };
            writeln!(release, "go").expect("the background command is released");
            provider.release();
            (receipt_arrived, ready_timed_out)
        });
        let output = run_to_exit(
            setup.deadline,
            "fiber ask",
            setup.fiber(&["ask", "start the background command and wait for it"]),
        );
        let (receipt_arrived, ready_timed_out) = release_response
            .join()
            .expect("the receipt releases the background command");
        (output, receipt_arrived, ready_timed_out)
    });
    assert!(receipt_arrived, "provider observed the background receipt");
    assert!(
        !ready_timed_out,
        "the background command reached its release FIFO"
    );
    let run = StdoutRun::from(output);
    assert_eq!(run.code, Some(0), "stderr: {}", run.stderr);
    assert!(
        run.lines.iter().any(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "shell"
        }),
        "shell tool call was not requested"
    );
    // Request has no Display implementation, so pretty Debug is required here.
    assert!(
        run.lines.iter().any(|line| {
            line["kind"] == "tool_call_requested" && line["payload"]["name"] == "jobs"
        }),
        "jobs tool call was not requested; decoded provider request: {:#?}",
        provider
            .requests()
            .last()
            .expect("at least one provider request")
    );
    let receipt =
        receipt_output(&provider.requests()).expect("provider observed the shell receipt");
    assert!(
        receipt_id("Different receipt.\nJob fake. Output: ignored.").is_none(),
        "only the exact background-start receipt prefix identifies a job"
    );
    assert!(
        receipt_id(&receipt).is_some(),
        "the shell receipt names a background job: {receipt}"
    );
    let waited = tool_result(&run.lines, "jobs");
    assert!(waited.contains("Job "), "{waited}");
    assert!(waited.contains("Last output:\none\ntwo\nthree"), "{waited}");
}
