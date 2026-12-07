//! Scratch live request matrix for #5773, with a credential-free offline capture.

#![allow(
    clippy::print_stdout,
    clippy::print_stderr,
    reason = "the scratch matrix prints its measured tables"
)]

#[allow(
    dead_code,
    reason = "the matrix uses reviewer_provider from the shared sweep support module"
)]
#[path = "../tests/support/review_sweep.rs"]
mod sweep;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use contract::events::{
    CacheLifetime, CallStatus, InputItem, PreambleBuilt, SentTool, ToolCallCompleted,
    ToolCallRequested, TurnStarted,
};
use contract::provider::{CallError, Delta, Input, Media, ModelRequest, ToolDefinition};
use contract::shapes::ContentPart;
use contract::{ActionId, ErrorCode, ThinkingLevel};
use provider::openai_responses::Responses;
use provider::{Compat, Endpoint};
use serde_json::{Value, json};

const REVIEWER_INPUTS: &str =
    "/Users/aakshintala/.claude/jobs/45b9305e/tmp/inputs/reviewer-requests.jsonl";
const MAIN_EVENTS: &str =
    "/Users/aakshintala/.claude/jobs/45b9305e/tmp/inputs/main-session.events.jsonl";
const MODEL: &str = "codex/gpt-6-luna";
const LIVE_GAP: Duration = Duration::from_secs(45);
const SEND_LIMIT: usize = 24;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("--send-child") => send_child(),
        Some("--h-send-child") => send_h_child(),
        Some("--h-offline") => match run_h_offline() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("matrix5773: H offline checks failed: {error}");
                ExitCode::from(2)
            }
        },
        Some("--h-live") => match run_h_live() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("matrix5773: H stopped: {error}");
                ExitCode::from(2)
            }
        },
        Some("--live") => match run_live() {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => {
                eprintln!("matrix5773: stopped before completing the matrix");
                ExitCode::from(2)
            }
        },
        Some("--offline") | None => match run_offline() {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                eprintln!("matrix5773: offline capture failed: {error}");
                ExitCode::from(2)
            }
        },
        _ => {
            eprintln!("matrix5773: use --offline or --live");
            ExitCode::from(2)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum ArmKind {
    B,
    A,
    F,
    C,
    D,
    E,
    G,
}

impl ArmKind {
    fn label(self) -> &'static str {
        match self {
            Self::B => "B",
            Self::A => "A",
            Self::F => "F",
            Self::C => "C",
            Self::D => "D",
            Self::E => "E",
            Self::G => "G",
        }
    }

    fn omit_cache_header(self) -> bool {
        self == Self::C
    }
}

struct ArmFixture {
    kind: ArmKind,
    label: String,
    session_id: String,
    salt: String,
    requests: Vec<ModelRequest>,
}

struct Inputs {
    reviewer: Vec<(String, Vec<Input>)>,
    preamble: PreambleBuilt,
    main_user: Input,
    pairs: Vec<(Input, Input)>,
    main_tools: Vec<ToolDefinition>,
    main_thinking: Option<ThinkingLevel>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct WireSnapshot {
    session_header: Option<String>,
    prompt_cache_key: String,
    effort: Option<String>,
    tools: usize,
    tools_hash: String,
    tool_choice: String,
    max_output_tokens: Option<u64>,
    instructions_hash: String,
}

struct SendResult {
    status: Option<u16>,
    input: u64,
    cache_read: u64,
    cache_write: BTreeMap<String, u64>,
    success: bool,
    stop: bool,
}

struct HPlan {
    request1: ModelRequest,
    request2: ModelRequest,
    system_prompt: String,
    cache_key: String,
    suffix3: Vec<Input>,
}

struct HReply {
    send: SendResult,
    reply_text: Option<String>,
    reply_model: Option<String>,
}

fn run_h_offline() -> Result<(), String> {
    let inputs = read_inputs()?;
    let _plan = build_h_plan(&inputs)?;
    Ok(())
}

fn build_h_plan(inputs: &Inputs) -> Result<HPlan, String> {
    let (prompt25, line25) = inputs
        .reviewer
        .first()
        .ok_or_else(|| "review line 25 missing".to_owned())?;
    let (prompt26, line26) = inputs
        .reviewer
        .get(1)
        .ok_or_else(|| "review line 26 missing".to_owned())?;
    let (prompt27, line27) = inputs
        .reviewer
        .get(2)
        .ok_or_else(|| "review line 27 missing".to_owned())?;
    if prompt25 != prompt26 || prompt26 != prompt27 {
        return Err("review instructions differ across H inputs".to_owned());
    }
    let cut25 = line25
        .len()
        .checked_sub(2)
        .ok_or_else(|| "review line 25 is too short".to_owned())?;
    let cut26 = line26
        .len()
        .checked_sub(2)
        .ok_or_else(|| "review line 26 is too short".to_owned())?;
    let history25 = serialized_input_prefix(&line25[..cut25], line26)?;
    let history26 = serialized_input_prefix(&line26[..cut26], line27)?;
    println!(
        "Reviewer history prefix checks: line 25[..{cut25}] -> line 26: {}; line 26[..{cut26}] -> line 27: {}",
        if history25 { "PASS" } else { "FAIL" },
        if history26 { "PASS" } else { "FAIL" }
    );
    if !history25 || !history26 {
        return Err("reviewer history prefix check failed".to_owned());
    }

    let session_id = support::id::mint("s_");
    if !contract::is_minted_session_id(&session_id) {
        return Err("H session id malformed".to_owned());
    }
    let salt_nonce = support::id::mint("").chars().take(8).collect::<String>();
    let salt = format!("[matrix H {salt_nonce}] ");
    let cache_key = format!("{session_id}:reviewer");
    let mut messages1 = line25.clone();
    prepend_salt(&mut messages1, &salt)?;
    let mut messages2 = messages1.clone();
    messages2.extend(line26[cut25..].iter().cloned());
    let request1 = model_request(
        prompt25.clone(),
        Vec::new(),
        Some(ThinkingLevel::Low),
        "auto".to_owned(),
        CacheLifetime::OneHour,
        cache_key.clone(),
        messages1,
    );
    let request2 = model_request(
        prompt25.clone(),
        Vec::new(),
        Some(ThinkingLevel::Low),
        "auto".to_owned(),
        CacheLifetime::OneHour,
        cache_key.clone(),
        messages2,
    );
    let request1_prefix = serialized_input_prefix(
        request1.conversation.as_ref(),
        request2.conversation.as_ref(),
    )?;
    let mut request3_shape = request2.conversation.to_vec();
    request3_shape.push(Input::Assistant {
        model: MODEL.to_owned(),
        text: String::new(),
        provider_item: None,
    });
    request3_shape.extend(line27[cut26..].iter().cloned());
    let request2_prefix = serialized_input_prefix(request2.conversation.as_ref(), &request3_shape)?;
    println!(
        "H request extension checks: request 1 -> request 2: {}; request 2 -> request 3 shape: {}",
        if request1_prefix { "PASS" } else { "FAIL" },
        if request2_prefix { "PASS" } else { "FAIL" }
    );
    if !request1_prefix || !request2_prefix {
        return Err("H request extension check failed".to_owned());
    }
    println!(
        "H message counts: request 1 = {}; request 2 = {}; request 3 shape = {}",
        request1.conversation.len(),
        request2.conversation.len(),
        request3_shape.len()
    );
    Ok(HPlan {
        request1,
        request2,
        system_prompt: prompt25.clone(),
        cache_key,
        suffix3: line27[cut26..].to_vec(),
    })
}

fn serialized_input_prefix(prefix: &[Input], full: &[Input]) -> Result<bool, String> {
    let prefix =
        serde_json::to_value(prefix).map_err(|_| "input prefix serialization failed".to_owned())?;
    let full =
        serde_json::to_value(full).map_err(|_| "full input serialization failed".to_owned())?;
    let prefix = prefix
        .as_array()
        .ok_or_else(|| "serialized input prefix is not an array".to_owned())?;
    let full = full
        .as_array()
        .ok_or_else(|| "serialized input list is not an array".to_owned())?;
    Ok(full.get(..prefix.len()) == Some(prefix.as_slice()))
}

fn run_h_live() -> Result<(), String> {
    let inputs = read_inputs()?;
    let plan = build_h_plan(&inputs)?;
    println!("H LIVE TABLE");
    println!(
        "| Request | Gap (s) | Message count | Uncached input | cache_read | cache_write | HTTP status |"
    );
    println!("|---:|---:|---:|---:|---:|---|---|");

    let mut total_sends = 21usize;
    let mut previous_send = None;
    let mut reply_text = None;
    let mut reply_model = None;
    let mut request2_succeeded = false;
    for (number, request) in [(1usize, &plan.request1), (2usize, &plan.request2)] {
        if total_sends >= SEND_LIMIT {
            break;
        }
        let (result, sent_at, gap) = send_h_live(request, previous_send)?;
        total_sends = total_sends.saturating_add(1);
        previous_send = Some(sent_at);
        print_h_row(number, gap, request.conversation.len(), &result.send);
        if number == 2 && result.send.success {
            reply_text = result.reply_text;
            reply_model = result.reply_model;
            request2_succeeded = true;
        }
        if result.send.stop || !result.send.success {
            break;
        }
    }

    if request2_succeeded && total_sends < SEND_LIMIT {
        let text = reply_text
            .as_ref()
            .ok_or_else(|| "request 2 reply text missing".to_owned())?;
        let model = reply_model
            .as_ref()
            .ok_or_else(|| "request 2 model reference missing".to_owned())?;
        let mut messages3 = plan.request2.conversation.to_vec();
        messages3.push(Input::Assistant {
            model: model.clone(),
            text: text.clone(),
            provider_item: None,
        });
        messages3.extend(plan.suffix3.iter().cloned());
        let request3 = model_request(
            plan.system_prompt.clone(),
            Vec::new(),
            Some(ThinkingLevel::Low),
            "auto".to_owned(),
            CacheLifetime::OneHour,
            plan.cache_key.clone(),
            messages3,
        );
        let request2_prefix = serialized_input_prefix(
            plan.request2.conversation.as_ref(),
            request3.conversation.as_ref(),
        )?;
        println!(
            "H actual request 2 -> request 3 prefix: {}",
            if request2_prefix { "PASS" } else { "FAIL" }
        );
        if !request2_prefix {
            return Err("actual request 2 is not a prefix of request 3".to_owned());
        }
        let (result, sent_at, gap) = send_h_live(&request3, previous_send)?;
        total_sends = total_sends.saturating_add(1);
        print_h_row(3, gap, request3.conversation.len(), &result.send);
    }
    let reply = reply_text.unwrap_or_else(|| "unavailable".to_owned());
    let reply = reply
        .chars()
        .take(200)
        .collect::<String>()
        .replace(['\r', '\n'], " ");
    println!("Request 2 reply text (up to 200 characters): {reply}");
    println!("Total live sends including prior matrix: {total_sends}");
    Ok(())
}

fn send_h_live(
    request: &ModelRequest,
    last_sent: Option<Instant>,
) -> Result<(HReply, Instant, Option<f64>), String> {
    let executable =
        std::env::current_exe().map_err(|_| "harness executable unavailable".to_owned())?;
    let mut command = Command::new(executable);
    command
        .arg("--h-send-child")
        .env_remove("FIBER_5773_NO_CACHE_HEADER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|_| "H send child could not start".to_owned())?;
    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| "H send child input unavailable".to_owned())?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| "H send child output unavailable".to_owned())?;
    let bytes =
        serde_json::to_vec(request).map_err(|_| "H request serialization failed".to_owned())?;
    child_stdin
        .write_all(&bytes)
        .and_then(|()| child_stdin.write_all(b"\n"))
        .map_err(|_| "H request handoff failed".to_owned())?;
    child_stdin
        .flush()
        .map_err(|_| "H request handoff failed".to_owned())?;
    let mut child_stdout = BufReader::new(child_stdout);
    let mut ready = String::new();
    child_stdout
        .read_line(&mut ready)
        .map_err(|_| "H send child setup failed".to_owned())?;
    if ready.trim() != "READY" {
        let _status = child.wait();
        return Err("H send child setup failed".to_owned());
    }
    if let Some(last_sent) = last_sent {
        let elapsed = last_sent.elapsed();
        if elapsed < LIVE_GAP {
            thread::sleep(LIVE_GAP.saturating_sub(elapsed));
        }
    }
    child_stdin
        .write_all(b"GO\n")
        .and_then(|()| child_stdin.flush())
        .map_err(|_| "H send child not ready".to_owned())?;
    drop(child_stdin);
    let mut sent = String::new();
    child_stdout
        .read_line(&mut sent)
        .map_err(|_| "H send child did not start request".to_owned())?;
    if sent.trim() != "SENT" {
        let _status = child.wait();
        return Err("H send child did not start request".to_owned());
    }
    let start = Instant::now();
    let gap = last_sent.map(|previous| start.duration_since(previous).as_secs_f64());
    let mut result_line = String::new();
    let read_ok = child_stdout.read_line(&mut result_line).is_ok();
    let child_status = child.wait().ok();
    let result = if read_ok && child_status.is_some_and(|status| status.success()) {
        parse_h_result(&result_line).unwrap_or_else(failed_h_result)
    } else {
        failed_h_result()
    };
    Ok((result, start, gap))
}

fn parse_h_result(line: &str) -> Option<HReply> {
    let value: Value = serde_json::from_str(line).ok()?;
    Some(HReply {
        send: parse_send_result(line)?,
        reply_text: value
            .get("reply_text")
            .and_then(Value::as_str)
            .map(str::to_owned),
        reply_model: value
            .get("reply_model")
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn failed_h_result() -> HReply {
    HReply {
        send: failed_send_result(),
        reply_text: None,
        reply_model: None,
    }
}

fn print_h_row(number: usize, gap: Option<f64>, message_count: usize, result: &SendResult) {
    let gap = gap.map_or_else(|| "n/a".to_owned(), |value| format!("{value:.3}"));
    let cache_write = if result.cache_write.is_empty() {
        "0".to_owned()
    } else {
        result
            .cache_write
            .iter()
            .map(|(kind, count)| format!("{kind}={count}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let status = result
        .status
        .map_or_else(|| "error".to_owned(), |status| format!("HTTP {status}"));
    println!(
        "| {number} | {gap} | {message_count} | {} | {} | {cache_write} | {status} |",
        result.input, result.cache_read
    );
}
fn run_offline() -> Result<(), String> {
    let inputs = read_inputs()?;
    let fixtures = build_initial_fixtures(&inputs)?;
    let mut snapshots = BTreeMap::new();
    println!("OFFLINE FIELD TABLE");
    println!(
        "| Arm | session_id header | prompt_cache_key | reasoning.effort | tools | tool_choice | max_output_tokens | SHA-256(instructions) | delta from A |"
    );
    println!("|---|---|---|---|---:|---|---:|---|---|");
    for fixture in &fixtures {
        let request = fixture
            .requests
            .first()
            .ok_or_else(|| "request missing".to_owned())?;
        let captured = capture_wire(request, !fixture.kind.omit_cache_header())?;
        validate_wire(fixture, request, &captured)?;
        let delta = match fixture.kind {
            ArmKind::A => "baseline",
            ArmKind::B => "cache key format",
            ArmKind::C => "session_id header",
            ArmKind::D => "reasoning effort",
            ArmKind::E => "tools + tool_choice",
            ArmKind::F | ArmKind::G => "main-shaped (by design)",
        };
        println!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |",
            fixture.label,
            captured.session_header.as_deref().unwrap_or("absent"),
            captured.prompt_cache_key,
            captured.effort.as_deref().unwrap_or("absent"),
            captured.tools,
            captured.tool_choice,
            captured
                .max_output_tokens
                .map_or_else(|| "absent".to_owned(), |value| value.to_string()),
            captured.instructions_hash,
            delta
        );
        snapshots.insert(fixture.kind, captured);
    }
    verify_offline_differences(&fixtures, &snapshots)?;
    println!(
        "offline diff check: B=key; C=session_id header; D=reasoning; E=tools + tool_choice; F/G=main-shaped"
    );
    Ok(())
}

fn run_live() -> Result<(), String> {
    let inputs = read_inputs()?;
    let fixtures = build_initial_fixtures(&inputs)?;
    println!("LIVE TABLE");
    println!(
        "| Arm | Request | Gap (s) | Uncached input | cache_read | cache_write | Varied field | HTTP status or error |"
    );
    println!("|---|---:|---:|---:|---:|---|---|---|");
    let mut send_count = 0usize;
    let mut outcomes = BTreeMap::<ArmKind, Vec<SendResult>>::new();
    let mut stopped = false;
    for fixture in fixtures.iter().filter(|fixture| fixture.kind != ArmKind::G) {
        let mut rows = Vec::new();
        let mut previous_send = None;
        for (index, request) in fixture.requests.iter().enumerate() {
            if send_count >= SEND_LIMIT {
                stopped = true;
                break;
            }
            let outcome = match send_live(request, fixture.kind.omit_cache_header(), previous_send)
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    stopped = true;
                    break;
                }
            };
            send_count = send_count.saturating_add(1);
            previous_send = Some(outcome.1);
            let result = outcome.0;
            let gap = outcome.2;
            print_live_row(fixture, request, index + 1, gap, &result);
            rows.push(result);
            if rows.last().is_some_and(|row| row.stop) {
                stopped = true;
                break;
            }
        }
        outcomes.insert(fixture.kind, rows);
        if stopped {
            break;
        }
    }

    let f_has_no_reads = outcomes
        .get(&ArmKind::F)
        .and_then(|rows| rows.get(1))
        .is_some_and(|second| second.success && second.cache_read == 0)
        && outcomes
            .get(&ArmKind::F)
            .and_then(|rows| rows.get(2))
            .is_some_and(|third| third.success && third.cache_read == 0);
    if !stopped && f_has_no_reads {
        let g = fixtures
            .iter()
            .find(|fixture| fixture.kind == ArmKind::G)
            .ok_or_else(|| "G fixture missing".to_owned())?;
        let mut rows = Vec::new();
        let mut previous_send = None;
        for (index, request) in g.requests.iter().enumerate() {
            if send_count >= SEND_LIMIT {
                stopped = true;
                break;
            }
            let outcome = match send_live(request, false, previous_send) {
                Ok(outcome) => outcome,
                Err(_) => {
                    stopped = true;
                    break;
                }
            };
            send_count = send_count.saturating_add(1);
            previous_send = Some(outcome.1);
            let result = outcome.0;
            print_live_row(g, request, index + 1, outcome.2, &result);
            rows.push(result);
            if rows.last().is_some_and(|row| row.stop) {
                stopped = true;
                break;
            }
        }
        outcomes.insert(ArmKind::G, rows);
    }

    if !stopped {
        let repeated = [ArmKind::B, ArmKind::C, ArmKind::D, ArmKind::E]
            .into_iter()
            .filter(|kind| {
                outcomes
                    .get(kind)
                    .and_then(|rows| rows.get(1))
                    .is_some_and(|second| second.success && second.cache_read > 0)
                    && outcomes
                        .get(kind)
                        .and_then(|rows| rows.get(2))
                        .is_some_and(|third| third.success && third.cache_read > 0)
            })
            .collect::<Vec<_>>();
        if repeated.len() == 1 && send_count.saturating_add(3) <= SEND_LIMIT {
            let kind = repeated
                .first()
                .copied()
                .ok_or_else(|| "repeat arm missing".to_owned())?;
            let original = fixtures
                .iter()
                .find(|fixture| fixture.kind == kind)
                .ok_or_else(|| "repeat source missing".to_owned())?;
            let repeat = build_fixture(&inputs, kind, format!("{}-repeat", kind.label()))?;
            if repeat.session_id == original.session_id
                || fixtures.iter().any(|fixture| {
                    fixture.session_id == repeat.session_id
                        || salt_nonce(&fixture.salt) == salt_nonce(&repeat.salt)
                })
            {
                return Err("repeat identity collision".to_owned());
            }
            let mut previous_send = None;
            for (index, request) in repeat.requests.iter().enumerate() {
                if send_count >= SEND_LIMIT {
                    stopped = true;
                    break;
                }
                let outcome =
                    match send_live(request, repeat.kind.omit_cache_header(), previous_send) {
                        Ok(outcome) => outcome,
                        Err(_) => {
                            stopped = true;
                            break;
                        }
                    };
                send_count = send_count.saturating_add(1);
                previous_send = Some(outcome.1);
                print_live_row(&repeat, request, index + 1, outcome.2, &outcome.0);
                if outcome.0.stop {
                    stopped = true;
                    break;
                }
            }
        }
    }
    println!("Total live sends: {send_count}");
    if stopped {
        println!("Matrix stopped after a send error or at the hard limit.");
    }
    Ok(())
}

fn read_inputs() -> Result<Inputs, String> {
    let reviewer_text = std::fs::read_to_string(REVIEWER_INPUTS)
        .map_err(|_| "reviewer input unavailable".to_owned())?;
    let reviewer_lines = reviewer_text.lines().collect::<Vec<_>>();
    let mut reviewer = Vec::new();
    for line_number in [25usize, 26, 27] {
        let line = reviewer_lines
            .get(line_number.saturating_sub(1))
            .ok_or_else(|| "reviewer input line missing".to_owned())?;
        let value: Value =
            serde_json::from_str(line).map_err(|_| "reviewer input malformed".to_owned())?;
        let stage = value
            .get("stages")
            .and_then(Value::as_array)
            .and_then(|stages| stages.first())
            .ok_or_else(|| "review stage missing".to_owned())?;
        let system_prompt = stage
            .get("system_prompt")
            .and_then(Value::as_str)
            .ok_or_else(|| "review system prompt missing".to_owned())?
            .to_owned();
        let messages: Vec<Input> = serde_json::from_value(
            stage
                .get("messages")
                .cloned()
                .ok_or_else(|| "review messages missing".to_owned())?,
        )
        .map_err(|_| "review messages malformed".to_owned())?;
        if messages.iter().any(|input| !input.media_paths().is_empty()) {
            return Err("review media is not present in the supplied input".to_owned());
        }
        reviewer.push((system_prompt, messages));
    }
    let main_text = std::fs::read_to_string(MAIN_EVENTS)
        .map_err(|_| "main event log unavailable".to_owned())?;
    let mut preamble = None;
    let mut turn = None;
    let mut raw_events = Vec::new();
    for line in main_text.lines() {
        let event: Value =
            serde_json::from_str(line).map_err(|_| "main event log malformed".to_owned())?;
        match event.get("kind").and_then(Value::as_str) {
            Some("preamble_built") => {
                preamble = Some(
                    serde_json::from_value::<PreambleBuilt>(
                        event
                            .get("payload")
                            .cloned()
                            .ok_or_else(|| "preamble payload missing".to_owned())?,
                    )
                    .map_err(|_| "preamble payload malformed".to_owned())?,
                );
            }
            Some("turn_started") => {
                turn = Some(
                    serde_json::from_value::<TurnStarted>(
                        event
                            .get("payload")
                            .cloned()
                            .ok_or_else(|| "turn payload missing".to_owned())?,
                    )
                    .map_err(|_| "turn payload malformed".to_owned())?,
                );
            }
            _ => {}
        }
        raw_events.push(event);
    }
    let preamble = preamble.ok_or_else(|| "main preamble missing".to_owned())?;
    let turn = turn.ok_or_else(|| "main turn missing".to_owned())?;
    if preamble.model != MODEL {
        return Err("main model does not match".to_owned());
    }
    let main_user = turn
        .input
        .iter()
        .find_map(|item| match item {
            InputItem::Message { content, .. } => Some(user_input(content)),
            InputItem::ShellCommand { .. }
            | InputItem::Jobs { .. }
            | InputItem::Compaction { .. }
            | InputItem::Rewind { .. }
            | InputItem::Unknown => None,
        })
        .ok_or_else(|| "person message missing".to_owned())?;
    if !main_user.media_paths().is_empty() {
        return Err("main media is not present in the supplied input".to_owned());
    }
    let main_tools = preamble
        .tools
        .iter()
        .map(tool_definition)
        .collect::<Result<Vec<_>, _>>()?;
    let main_thinking = preamble
        .thinking
        .as_deref()
        .map(str::parse::<ThinkingLevel>)
        .transpose()
        .map_err(|_| "main thinking level malformed".to_owned())?;
    let pairs = collect_pairs(&raw_events, &preamble.model)?;
    if pairs.len() < 8 {
        return Err("fewer than eight complete tool pairs".to_owned());
    }
    Ok(Inputs {
        reviewer,
        preamble,
        main_user,
        pairs,
        main_tools,
        main_thinking,
    })
}

fn user_input(content: &[ContentPart]) -> Input {
    let text = content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let images = content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Image {
                path,
                mime_type,
                width,
                height,
            } => Some(contract::provider::ImageRef {
                path: path.clone(),
                mime_type: mime_type.clone(),
                width: *width,
                height: *height,
            }),
            ContentPart::Text { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
        })
        .collect();
    Input::User { text, images }
}

fn tool_definition(sent: &SentTool) -> Result<ToolDefinition, String> {
    let type_name = sent
        .definition
        .get("type")
        .and_then(Value::as_str)
        .ok_or_else(|| "sent tool type missing".to_owned())?;
    let hosted = (type_name != "function").then(|| type_name.to_owned());
    let description = sent
        .definition
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let input_schema = sent
        .definition
        .get("parameters")
        .cloned()
        .unwrap_or_else(|| json!({}));
    Ok(ToolDefinition {
        name: sent.name.clone(),
        description,
        input_schema,
        deferred: sent.deferred,
        hosted,
    })
}

fn collect_pairs(events: &[Value], model: &str) -> Result<Vec<(Input, Input)>, String> {
    struct Pending {
        action_id: ActionId,
        call: Input,
        result: Option<Input>,
    }
    let mut pending = Vec::<Pending>::new();
    let mut index_by_action = HashMap::<String, usize>::new();
    for event in events {
        let Some(kind) = event.get("kind").and_then(Value::as_str) else {
            continue;
        };
        let Some(action_value) = event.get("action_id") else {
            continue;
        };
        let action_id: ActionId = serde_json::from_value(action_value.clone())
            .map_err(|_| "tool action id malformed".to_owned())?;
        match kind {
            "tool_call_requested" => {
                let call: ToolCallRequested = serde_json::from_value(
                    event
                        .get("payload")
                        .cloned()
                        .ok_or_else(|| "tool request payload missing".to_owned())?,
                )
                .map_err(|_| "tool request malformed".to_owned())?;
                if call.ran_by.is_some() || call.provider_item.is_some() {
                    continue;
                }
                let key = action_id.0.clone();
                let slot = pending.len();
                index_by_action.insert(key, slot);
                pending.push(Pending {
                    action_id: action_id.clone(),
                    call: Input::ToolCall {
                        action_id,
                        call,
                        model: model.to_owned(),
                    },
                    result: None,
                });
            }
            "tool_call_completed" => {
                let Some(slot) = index_by_action.get(&action_id.0).copied() else {
                    continue;
                };
                let completed: ToolCallCompleted = serde_json::from_value(
                    event
                        .get("payload")
                        .cloned()
                        .ok_or_else(|| "tool result payload missing".to_owned())?,
                )
                .map_err(|_| "tool result malformed".to_owned())?;
                if let Some(entry) = pending.get_mut(slot) {
                    entry.result = Some(result_input(&entry.action_id, completed));
                }
            }
            _ => {}
        }
    }
    Ok(pending
        .into_iter()
        .filter_map(|entry| entry.result.map(|result| (entry.call, result)))
        .collect())
}

fn result_input(action_id: &ActionId, completed: ToolCallCompleted) -> Input {
    if completed.status == CallStatus::Completed
        && let Some(loaded) = completed.loaded.as_ref()
        && !loaded.is_empty()
    {
        return Input::ToolSearchResult {
            action_id: action_id.clone(),
            loaded: loaded.clone(),
        };
    }
    let text = completed
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let text = if completed.status == CallStatus::Failed && text.is_empty() {
        completed
            .error
            .as_ref()
            .map(|failure| failure.message.clone())
            .unwrap_or_default()
    } else {
        text
    };
    let images = completed
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Image {
                path,
                mime_type,
                width,
                height,
            } => Some(contract::provider::ImageRef {
                path: path.clone(),
                mime_type: mime_type.clone(),
                width: *width,
                height: *height,
            }),
            ContentPart::Text { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
        })
        .collect();
    let pdfs = completed
        .content
        .iter()
        .filter_map(|part| match part {
            ContentPart::Pdf(pdf) => Some(contract::provider::PdfRef {
                path: pdf.path().to_owned(),
                page_count: pdf.page_count(),
                pages: pdf.pages().map(|pages| {
                    pages
                        .iter()
                        .cloned()
                        .map(contract::provider::ImageRef::from)
                        .collect()
                }),
            }),
            ContentPart::Text { .. } | ContentPart::Image { .. } | ContentPart::Unknown => None,
        })
        .collect();
    Input::ToolResult {
        action_id: action_id.clone(),
        text,
        is_error: completed.status == CallStatus::Failed,
        images,
        pdfs,
    }
}

fn build_initial_fixtures(inputs: &Inputs) -> Result<Vec<ArmFixture>, String> {
    let fixtures = [
        ArmKind::B,
        ArmKind::A,
        ArmKind::F,
        ArmKind::C,
        ArmKind::D,
        ArmKind::E,
        ArmKind::G,
    ]
    .into_iter()
    .map(|kind| build_fixture(inputs, kind, kind.label().to_owned()))
    .collect::<Result<Vec<_>, _>>()?;
    let ids = fixtures
        .iter()
        .map(|fixture| fixture.session_id.as_str())
        .collect::<HashSet<_>>();
    if ids.len() != fixtures.len() {
        return Err("arm session id collision".to_owned());
    }
    let nonces = fixtures
        .iter()
        .map(|fixture| salt_nonce(&fixture.salt).unwrap_or_default())
        .collect::<HashSet<_>>();
    if nonces.len() != fixtures.len()
        || fixtures
            .iter()
            .any(|fixture| salt_nonce(&fixture.salt).is_none())
    {
        return Err("arm salt collision or malformed salt".to_owned());
    }
    Ok(fixtures)
}

fn salt_nonce(salt: &str) -> Option<String> {
    let nonce = salt.split_whitespace().nth(2)?.strip_suffix(']')?;
    (nonce.len() == 8
        && nonce
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
    .then(|| nonce.to_owned())
}

fn build_fixture(inputs: &Inputs, kind: ArmKind, label: String) -> Result<ArmFixture, String> {
    let session_id = support::id::mint("s_");
    if !contract::is_minted_session_id(&session_id) {
        return Err("session id malformed".to_owned());
    }
    let salt_hex = support::id::mint("");
    let salt_tail = salt_hex.chars().take(8).collect::<String>();
    let salt = format!("[matrix {label} {salt_tail}] ");
    let requests = match kind {
        ArmKind::B | ArmKind::A | ArmKind::C | ArmKind::D | ArmKind::E => {
            let mut requests = Vec::new();
            for (system_prompt, messages) in &inputs.reviewer {
                let mut messages = messages.clone();
                prepend_salt(&mut messages, &salt)?;
                let tools = if kind == ArmKind::E {
                    inputs.main_tools.clone()
                } else {
                    Vec::new()
                };
                let thinking = if kind == ArmKind::D {
                    inputs.main_thinking
                } else {
                    Some(ThinkingLevel::Low)
                };
                let tool_choice = if kind == ArmKind::E {
                    "none".to_owned()
                } else {
                    "auto".to_owned()
                };
                let cache_key = match kind {
                    ArmKind::B => format!("{session_id}-reviewer"),
                    _ => format!("{session_id}:reviewer"),
                };
                requests.push(model_request(
                    system_prompt.clone(),
                    tools,
                    thinking,
                    tool_choice,
                    CacheLifetime::OneHour,
                    cache_key,
                    messages,
                ));
            }
            requests
        }
        ArmKind::F | ArmKind::G => {
            let mut requests = Vec::new();
            for pair_count in [6usize, 7, 8] {
                let mut conversation = vec![inputs.main_user.clone()];
                prepend_salt(&mut conversation, &salt)?;
                for pair in inputs.pairs.iter().take(pair_count) {
                    conversation.push(pair.0.clone());
                    conversation.push(pair.1.clone());
                }
                let key = if kind == ArmKind::G {
                    session_id.clone()
                } else {
                    format!("{session_id}:reviewer")
                };
                requests.push(model_request(
                    inputs.preamble.system_prompt.clone(),
                    inputs.main_tools.clone(),
                    inputs.main_thinking,
                    inputs.preamble.tool_choice.clone(),
                    inputs.preamble.cache_lifetime,
                    key,
                    conversation,
                ));
            }
            requests
        }
    };
    if requests.len() != 3 {
        return Err("each arm needs three requests".to_owned());
    }
    if matches!(kind, ArmKind::F | ArmKind::G) {
        for pair in requests.windows(2) {
            let (Some(previous), Some(next)) = (pair.first(), pair.get(1)) else {
                return Err("request prefix check failed".to_owned());
            };
            if next.conversation.get(..previous.conversation.len())
                != Some(previous.conversation.as_ref())
            {
                return Err("main request histories are not prefixes".to_owned());
            }
        }
    }
    for request in &requests {
        if request
            .conversation
            .iter()
            .any(|input| !input.media_paths().is_empty())
        {
            return Err("media bytes are not present in the supplied inputs".to_owned());
        }
    }
    Ok(ArmFixture {
        kind,
        label,
        session_id,
        salt,
        requests,
    })
}

fn model_request(
    system_prompt: String,
    tools: Vec<ToolDefinition>,
    thinking: Option<ThinkingLevel>,
    tool_choice: String,
    cache_lifetime: CacheLifetime,
    cache_key: String,
    conversation: Vec<Input>,
) -> ModelRequest {
    ModelRequest {
        system_prompt,
        tools,
        thinking,
        tool_choice,
        cache_lifetime,
        cache_key,
        conversation: Arc::from(conversation),
        sent_tools: None,
        previous_end: None,
        max_output_tokens: Some(4096),
        media: Arc::new(Media::new()),
    }
}

fn prepend_salt(messages: &mut [Input], salt: &str) -> Result<(), String> {
    let first = messages
        .first_mut()
        .ok_or_else(|| "message list empty".to_owned())?;
    match first {
        Input::User { text, .. } => {
            let mut salted = String::with_capacity(salt.len().saturating_add(text.len()));
            salted.push_str(salt);
            salted.push_str(text);
            *text = salted;
            Ok(())
        }
        _ => Err("first history item is not a user message".to_owned()),
    }
}

fn capture_wire(request: &ModelRequest, include_header: bool) -> Result<WireSnapshot, String> {
    let listener =
        TcpListener::bind("127.0.0.1:0").map_err(|_| "local listener unavailable".to_owned())?;
    let address = listener
        .local_addr()
        .map_err(|_| "local listener address unavailable".to_owned())?;
    let server = thread::spawn(move || capture_local_request(listener));
    let mut endpoint = Endpoint {
        provider: "codex".to_owned(),
        model: "gpt-6-luna".to_owned(),
        base_url: format!("http://{address}"),
        headers: vec![("originator".to_owned(), "fiber".to_owned())],
        compat: Compat {
            store: Some(false),
            ..Compat::default()
        },
        max_output_tokens: Some(128_000),
        direct: true,
        ..Endpoint::default()
    };
    endpoint.text_only = false;
    let responses = if include_header {
        Responses::new(endpoint).cache_key_header("session_id")
    } else {
        Responses::new(endpoint)
    };
    let call = responses.request(request);
    let mut body = call
        .open()
        .map_err(|_| "local request did not open".to_owned())?;
    io::copy(&mut body, &mut io::sink()).map_err(|_| "local response read failed".to_owned())?;
    let captured = server
        .join()
        .map_err(|_| "local capture thread failed".to_owned())??;
    let parsed = parse_captured_request(&captured)?;
    let request_body: Value = serde_json::from_slice(&parsed.1)
        .map_err(|_| "captured request body malformed".to_owned())?;
    let session_header = parsed
        .0
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("session_id"))
        .map(|(_, value)| value.clone());
    let prompt_cache_key = request_body
        .get("prompt_cache_key")
        .and_then(Value::as_str)
        .ok_or_else(|| "captured cache key missing".to_owned())?
        .to_owned();
    let instructions = request_body
        .get("instructions")
        .and_then(Value::as_str)
        .ok_or_else(|| "captured instructions missing".to_owned())?;
    let tools_value = request_body
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| "captured tools missing".to_owned())?;
    let tools = tools_value.len();
    let tools_bytes = serde_json::to_vec(tools_value)
        .map_err(|_| "captured tools could not be hashed".to_owned())?;
    let tools_hash = support::sha256_hex(&tools_bytes);
    let effort = request_body
        .get("reasoning")
        .and_then(|value| value.get("effort"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let tool_choice = request_body
        .get("tool_choice")
        .and_then(Value::as_str)
        .ok_or_else(|| "captured tool choice missing".to_owned())?
        .to_owned();
    let max_output_tokens = request_body
        .get("max_output_tokens")
        .and_then(Value::as_u64);
    Ok(WireSnapshot {
        session_header,
        prompt_cache_key,
        effort,
        tools,
        tools_hash,
        tool_choice,
        max_output_tokens,
        instructions_hash: support::sha256_hex(instructions.as_bytes()),
    })
}

fn capture_local_request(listener: TcpListener) -> Result<Vec<u8>, String> {
    let (mut stream, _) = listener
        .accept()
        .map_err(|_| "local accept failed".to_owned())?;
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|_| "local timeout failed".to_owned())?;
    let request =
        read_local_request(&mut stream).map_err(|_| "local request read failed".to_owned())?;
    stream
        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
        .map_err(|_| "local reply failed".to_owned())?;
    Ok(request)
}

fn read_local_request(stream: &mut TcpStream) -> io::Result<Vec<u8>> {
    let mut received = Vec::new();
    let mut buffer = [0u8; 8192];
    let mut expected = None;
    loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        received.extend_from_slice(
            buffer
                .get(..count)
                .ok_or_else(|| io::Error::other("invalid read size"))?,
        );
        if expected.is_none()
            && let Some(header_end) = find_bytes(&received, b"\r\n\r\n")
        {
            let headers = std::str::from_utf8(
                received
                    .get(..header_end)
                    .ok_or_else(|| io::Error::other("invalid header range"))?,
            )
            .map_err(io::Error::other)?;
            let length = headers
                .lines()
                .filter_map(|line| line.split_once(':'))
                .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .ok_or_else(|| io::Error::other("content length missing"))?;
            expected = Some(header_end.saturating_add(4).saturating_add(length));
        }
        if expected.is_some_and(|length| received.len() >= length) {
            break;
        }
    }
    Ok(received)
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn parse_captured_request(bytes: &[u8]) -> Result<(Vec<(String, String)>, Vec<u8>), String> {
    let end =
        find_bytes(bytes, b"\r\n\r\n").ok_or_else(|| "captured headers missing".to_owned())?;
    let header_bytes = bytes
        .get(..end)
        .ok_or_else(|| "captured headers malformed".to_owned())?;
    let headers =
        std::str::from_utf8(header_bytes).map_err(|_| "captured headers malformed".to_owned())?;
    let mut lines = headers.lines();
    let _request_line = lines.next();
    let parsed = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_owned(), value.trim().to_owned()))
        .collect::<Vec<_>>();
    let body_start = end.saturating_add(4);
    let body = bytes
        .get(body_start..)
        .ok_or_else(|| "captured body missing".to_owned())?
        .to_vec();
    Ok((parsed, body))
}

fn validate_wire(
    fixture: &ArmFixture,
    request: &ModelRequest,
    snapshot: &WireSnapshot,
) -> Result<(), String> {
    if snapshot.prompt_cache_key != request.cache_key {
        return Err("wire body cache key mismatch".to_owned());
    }
    let expected_header = (!fixture.kind.omit_cache_header()).then(|| request.cache_key.clone());
    if snapshot.session_header != expected_header {
        return Err("wire header mismatch".to_owned());
    }
    if snapshot.max_output_tokens != Some(4096) {
        return Err("wire output cap mismatch".to_owned());
    }
    let expected_effort = request.thinking.map(|level| {
        if level == ThinkingLevel::Off {
            "none".to_owned()
        } else {
            level.as_str().to_owned()
        }
    });
    if snapshot.effort != expected_effort {
        return Err("wire reasoning mismatch".to_owned());
    }
    if snapshot.tools != request.tools.len() {
        return Err("wire tools count mismatch".to_owned());
    }
    if snapshot.tool_choice != request.tool_choice {
        return Err("wire tool choice mismatch".to_owned());
    }
    Ok(())
}

fn verify_offline_differences(
    fixtures: &[ArmFixture],
    snapshots: &BTreeMap<ArmKind, WireSnapshot>,
) -> Result<(), String> {
    let baseline = snapshots
        .get(&ArmKind::A)
        .ok_or_else(|| "offline baseline missing".to_owned())?;
    for kind in [ArmKind::B, ArmKind::C, ArmKind::D, ArmKind::E] {
        let snapshot = snapshots
            .get(&kind)
            .ok_or_else(|| "offline arm missing".to_owned())?;
        if snapshot.instructions_hash != baseline.instructions_hash
            || snapshot.max_output_tokens != baseline.max_output_tokens
        {
            return Err("review arm changed an unrelated field".to_owned());
        }
        match kind {
            ArmKind::B => {
                if snapshot.prompt_cache_key == baseline.prompt_cache_key
                    || snapshot.session_header == baseline.session_header
                    || snapshot.effort != baseline.effort
                    || snapshot.tools != baseline.tools
                    || snapshot.tools_hash != baseline.tools_hash
                    || snapshot.tool_choice != baseline.tool_choice
                {
                    return Err("B did not change only its cache key format".to_owned());
                }
            }
            ArmKind::C => {
                if snapshot.session_header.is_some()
                    || snapshot.prompt_cache_key != request_key_for(fixtures, ArmKind::C)?
                    || snapshot.effort != baseline.effort
                    || snapshot.tools != baseline.tools
                    || snapshot.tools_hash != baseline.tools_hash
                    || snapshot.tool_choice != baseline.tool_choice
                {
                    return Err("C changed more than its session header".to_owned());
                }
            }
            ArmKind::D => {
                if snapshot.prompt_cache_key != request_key_for(fixtures, ArmKind::D)?
                    || snapshot.effort == baseline.effort
                    || snapshot.tools != baseline.tools
                    || snapshot.tools_hash != baseline.tools_hash
                    || snapshot.tool_choice != baseline.tool_choice
                {
                    return Err("D did not change only its reasoning effort".to_owned());
                }
            }
            ArmKind::E => {
                if snapshot.prompt_cache_key != request_key_for(fixtures, ArmKind::E)?
                    || snapshot.effort != baseline.effort
                    || (snapshot.tools == baseline.tools
                        && snapshot.tools_hash == baseline.tools_hash)
                    || snapshot.tool_choice == baseline.tool_choice
                {
                    return Err("E did not change only its tools and tool choice".to_owned());
                }
            }
            ArmKind::A | ArmKind::F | ArmKind::G => {}
        }
    }
    let main_tools = snapshots
        .get(&ArmKind::F)
        .ok_or_else(|| "main-shaped offline arm missing".to_owned())?;
    for kind in [ArmKind::F, ArmKind::G] {
        let snapshot = snapshots
            .get(&kind)
            .ok_or_else(|| "main-shaped offline arm missing".to_owned())?;
        if snapshot.tools_hash != main_tools.tools_hash || snapshot.tools != main_tools.tools {
            return Err("main-shaped tool lists differ".to_owned());
        }
    }
    let tools_arm = snapshots
        .get(&ArmKind::E)
        .ok_or_else(|| "E offline arm missing".to_owned())?;
    if tools_arm.tools_hash != main_tools.tools_hash || tools_arm.tools != main_tools.tools {
        return Err("E tools do not match the main preamble".to_owned());
    }
    Ok(())
}

fn request_key_for(fixtures: &[ArmFixture], kind: ArmKind) -> Result<String, String> {
    fixtures
        .iter()
        .find(|fixture| fixture.kind == kind)
        .and_then(|fixture| fixture.requests.first())
        .map(|request| request.cache_key.clone())
        .ok_or_else(|| "offline request key missing".to_owned())
}

fn send_live(
    request: &ModelRequest,
    omit_cache_header: bool,
    last_sent: Option<Instant>,
) -> Result<(SendResult, Instant, Option<f64>), String> {
    let executable =
        std::env::current_exe().map_err(|_| "harness executable unavailable".to_owned())?;
    let mut command = Command::new(executable);
    command
        .arg("--send-child")
        .env_remove("FIBER_5773_NO_CACHE_HEADER")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if omit_cache_header {
        command.env("FIBER_5773_NO_CACHE_HEADER", "1");
    }
    let mut child = command
        .spawn()
        .map_err(|_| "send child could not start".to_owned())?;
    let mut child_stdin = child
        .stdin
        .take()
        .ok_or_else(|| "send child input unavailable".to_owned())?;
    let child_stdout = child
        .stdout
        .take()
        .ok_or_else(|| "send child output unavailable".to_owned())?;
    let bytes =
        serde_json::to_vec(request).map_err(|_| "request serialization failed".to_owned())?;
    child_stdin
        .write_all(&bytes)
        .and_then(|()| child_stdin.write_all(b"\n"))
        .map_err(|_| "request handoff failed".to_owned())?;
    child_stdin
        .flush()
        .map_err(|_| "request handoff failed".to_owned())?;
    let mut child_stdout = BufReader::new(child_stdout);
    let mut ready = String::new();
    child_stdout
        .read_line(&mut ready)
        .map_err(|_| "send child setup failed".to_owned())?;
    if ready.trim() != "READY" {
        let _status = child.wait();
        return Err("send child setup failed".to_owned());
    }
    if let Some(last_sent) = last_sent {
        let elapsed = last_sent.elapsed();
        if elapsed < LIVE_GAP {
            thread::sleep(LIVE_GAP.saturating_sub(elapsed));
        }
    }
    child_stdin
        .write_all(b"GO\n")
        .and_then(|()| child_stdin.flush())
        .map_err(|_| "send child not ready".to_owned())?;
    drop(child_stdin);
    let mut sent = String::new();
    child_stdout
        .read_line(&mut sent)
        .map_err(|_| "send child did not start request".to_owned())?;
    if sent.trim() != "SENT" {
        let _status = child.wait();
        return Err("send child did not start request".to_owned());
    }
    let start = Instant::now();
    let gap = last_sent.map(|previous| start.duration_since(previous).as_secs_f64());
    let mut result_line = String::new();
    let read_ok = child_stdout.read_line(&mut result_line).is_ok();
    let child_status = child.wait().ok();
    let result = if read_ok && child_status.is_some_and(|status| status.success()) {
        parse_send_result(&result_line).unwrap_or_else(failed_send_result)
    } else {
        failed_send_result()
    };
    Ok((result, start, gap))
}

fn parse_send_result(line: &str) -> Option<SendResult> {
    let value: Value = serde_json::from_str(line).ok()?;
    let status = value
        .get("status")
        .and_then(Value::as_u64)
        .and_then(|status| u16::try_from(status).ok());
    let input = value.get("input")?.as_u64()?;
    let cache_read = value.get("cache_read")?.as_u64()?;
    let cache_write = value
        .get("cache_write")?
        .as_object()?
        .iter()
        .map(|(key, value)| Some((key.clone(), value.as_u64()?)))
        .collect::<Option<BTreeMap<_, _>>>()?;
    Some(SendResult {
        status,
        input,
        cache_read,
        cache_write,
        success: value.get("success")?.as_bool()?,
        stop: value.get("stop")?.as_bool()?,
    })
}

fn failed_send_result() -> SendResult {
    SendResult {
        status: None,
        input: 0,
        cache_read: 0,
        cache_write: BTreeMap::new(),
        success: false,
        stop: true,
    }
}

fn send_h_child() -> ExitCode {
    match send_h_child_inner() {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::from(2),
    }
}

fn send_h_child_inner() -> Result<(), ()> {
    let stdin = io::stdin();
    let mut stdin = stdin.lock();
    let mut serialized = String::new();
    stdin.read_line(&mut serialized).map_err(|_| ())?;
    let request: ModelRequest = serde_json::from_str(&serialized).map_err(|_| ())?;
    let home = config::fiber_home_path_from_env().map_err(|_| ())?;
    let workspace = std::env::current_dir().map_err(|_| ())?;
    let clock: Arc<dyn contract::clock::Clock> = Arc::new(fakes::clock::SystemClock);
    let (provider, model) =
        sweep::reviewer_provider(&home, &workspace, MODEL, &clock).map_err(|_| ())?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(b"READY\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    let mut go = String::new();
    stdin.read_line(&mut go).map_err(|_| ())?;
    if go.trim() != "GO" {
        return Err(());
    }
    stdout.write_all(b"SENT\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    let mut ignore_delta = |_delta: Delta| {};
    let (result, reply_text) = match provider.call(&request).run(&mut ignore_delta) {
        Ok(reply) => {
            let reply_text = reply.text();
            let tokens = reply.tokens;
            (
                SendResult {
                    status: Some(200),
                    input: tokens.input,
                    cache_read: tokens.cache_read,
                    cache_write: tokens.cache_write,
                    success: true,
                    stop: false,
                },
                Some(reply_text),
            )
        }
        Err(error) => (send_error_result(&error), None),
    };
    let serialized_result = json!({
        "status": result.status,
        "input": result.input,
        "cache_read": result.cache_read,
        "cache_write": result.cache_write,
        "success": result.success,
        "stop": result.stop,
        "reply_text": reply_text,
        "reply_model": model.reference,
    });
    serde_json::to_writer(&mut stdout, &serialized_result).map_err(|_| ())?;
    stdout.write_all(b"\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    Ok(())
}

fn send_child() -> ExitCode {
    let result = send_child_inner();
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(()) => ExitCode::from(2),
    }
}

fn send_child_inner() -> Result<(), ()> {
    let stdin = io::stdin();
    let mut stdin = stdin.lock();
    let mut serialized = String::new();
    stdin.read_line(&mut serialized).map_err(|_| ())?;
    let request: ModelRequest = serde_json::from_str(&serialized).map_err(|_| ())?;
    let home = config::fiber_home_path_from_env().map_err(|_| ())?;
    let workspace = std::env::current_dir().map_err(|_| ())?;
    let clock: Arc<dyn contract::clock::Clock> = Arc::new(fakes::clock::SystemClock);
    let (provider, _) =
        sweep::reviewer_provider(&home, &workspace, MODEL, &clock).map_err(|_| ())?;
    let mut stdout = io::stdout().lock();
    stdout.write_all(b"READY\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    let mut go = String::new();
    stdin.read_line(&mut go).map_err(|_| ())?;
    if go.trim() != "GO" {
        return Err(());
    }
    stdout.write_all(b"SENT\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    let mut ignore_delta = |_delta: Delta| {};
    let result = match provider.call(&request).run(&mut ignore_delta) {
        Ok(reply) => SendResult {
            status: Some(200),
            input: reply.tokens.input,
            cache_read: reply.tokens.cache_read,
            cache_write: reply.tokens.cache_write,
            success: true,
            stop: false,
        },
        Err(error) => send_error_result(&error),
    };
    let serialized = json!({
        "status": result.status,
        "input": result.input,
        "cache_read": result.cache_read,
        "cache_write": result.cache_write,
        "success": result.success,
        "stop": result.stop,
    });
    serde_json::to_writer(&mut stdout, &serialized).map_err(|_| ())?;
    stdout.write_all(b"\n").map_err(|_| ())?;
    stdout.flush().map_err(|_| ())?;
    Ok(())
}

fn send_error_result(error: &CallError) -> SendResult {
    let usage = error.usage();
    let mut status = None;
    let mut stop = false;
    if let CallError::Failed { failure, .. } = error {
        status = failure
            .provider
            .as_ref()
            .and_then(|provider| provider.status);
        stop = matches!(
            &failure.code,
            ErrorCode::AuthenticationFailed | ErrorCode::QuotaExceeded | ErrorCode::RateLimited
        );
    }
    SendResult {
        status,
        input: usage.tokens.input,
        cache_read: usage.tokens.cache_read,
        cache_write: usage.tokens.cache_write.clone(),
        success: false,
        stop,
    }
}

fn print_live_row(
    fixture: &ArmFixture,
    request: &ModelRequest,
    request_number: usize,
    gap_seconds: Option<f64>,
    result: &SendResult,
) {
    let gap = gap_seconds.map_or_else(|| "n/a".to_owned(), |value| format!("{value:.3}"));
    let cache_write = if result.cache_write.is_empty() {
        "0".to_owned()
    } else {
        result
            .cache_write
            .iter()
            .map(|(kind, count)| format!("{kind}={count}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    let status = result
        .status
        .map_or_else(|| "error".to_owned(), |value| format!("HTTP {value}"));
    let varied = match fixture.kind {
        ArmKind::B => format!("key={}", request.cache_key),
        ArmKind::A => "baseline reviewer request".to_owned(),
        ArmKind::F => format!(
            "main-shaped; key={}; tools={}; effort={}",
            request.cache_key,
            request.tools.len(),
            request.thinking.map_or("absent", ThinkingLevel::as_str)
        ),
        ArmKind::C => "session_id header=absent".to_owned(),
        ArmKind::D => format!(
            "effort={}",
            request.thinking.map_or("absent", ThinkingLevel::as_str)
        ),
        ArmKind::E => format!(
            "tools={}; tool_choice={}",
            request.tools.len(),
            request.tool_choice
        ),
        ArmKind::G => format!("main-shaped; key={}", request.cache_key),
    };
    println!(
        "| {} | {} | {} | {} | {} | {} | {} | {} |",
        fixture.label,
        request_number,
        gap,
        result.input,
        result.cache_read,
        cache_write,
        varied,
        status
    );
    let _ = io::stdout().flush();
}
