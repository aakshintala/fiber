#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "a failure is the test's"
)]

use std::time::Duration;

use contract::clock::Clock;
use fakes::clock::FakeClock;

use super::{
    DELTA_BYTES, DELTAS, REPLY_BYTES, SEED, TAIL, WRAP_VAR, Wrap, WriteSummary, clean_samples,
    deltas, reply_text, script, strace_summary, summarize, window_ms, wrap_mode, wrap_prefix,
    write_bytes, write_samples, write_sizes,
};
use crate::busy;
use crate::home::Home;

#[test]
fn no_wrapper_means_a_clean_replay() {
    assert_eq!(wrap_mode(None), Ok(None));
}

#[test]
fn the_box_wraps_the_terminal_for_writes_or_the_profile() {
    assert_eq!(wrap_mode(Some("strace")), Ok(Some(Wrap::Strace)));
    assert_eq!(wrap_mode(Some("callgrind")), Ok(Some(Wrap::Callgrind)));
}

#[test]
fn an_unknown_wrapper_fails_naming_itself() {
    let err = wrap_mode(Some("perf")).expect_err("no perf wrapper exists");
    assert!(err.contains(WRAP_VAR), "{err}");
    assert!(err.contains("perf"), "{err}");
}

#[test]
fn the_strace_wrapper_writes_per_write_bytes_beside_the_home() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    let (program, argv) = wrap_prefix(&home, Wrap::Strace);
    assert_eq!(program, "strace");
    let argv: Vec<String> = argv
        .iter()
        .map(|arg| arg.to_string_lossy().into_owned())
        .collect();
    assert_eq!(
        &argv[..5],
        ["-f", "-y", "-e", "trace=write", "-o"],
        "{argv:?}"
    );
    let out = argv.get(5).expect("strace names its capture");
    assert!(
        out.starts_with(home.root().to_string_lossy().as_ref()),
        "{out}"
    );
    assert!(out.ends_with("stream-writes.txt"), "{out}");
}

#[test]
fn the_callgrind_wrapper_profiles_beside_the_home() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    let (program, argv) = wrap_prefix(&home, Wrap::Callgrind);
    assert_eq!(program, "valgrind");
    assert_eq!(argv.first().expect("a tool flag"), "--tool=callgrind");
    let out = argv.get(1).expect("callgrind names its capture");
    assert!(
        out.to_string_lossy().starts_with("--callgrind-out-file="),
        "{out:?}"
    );
    assert!(out.to_string_lossy().ends_with("stream-cg.out"), "{out:?}");
}

#[test]
fn the_reply_is_102400_ascii_bytes_ending_on_the_tail() {
    let text = reply_text();
    assert_eq!(text.len(), REPLY_BYTES);
    assert!(text.is_ascii(), "byte chunks never split a character");
    assert!(text.ends_with(&format!("\n\n{TAIL}\n")));
    // The filler's words alone set the length: the tail rides past them.
    assert_eq!(
        text.len(),
        busy::filler(REPLY_BYTES - "\n\n".len() - TAIL.len() - "\n".len(), SEED).len()
            + "\n\n".len()
            + TAIL.len()
            + "\n".len()
    );
}

#[test]
fn the_reply_splits_into_fifty_2048_byte_deltas() {
    let text = reply_text();
    let chunks = deltas(&text);
    assert_eq!(chunks.len(), DELTAS);
    for chunk in &chunks {
        assert_eq!(chunk.len(), DELTA_BYTES);
    }
    assert_eq!(chunks.concat(), text);
}

#[test]
fn the_script_streams_fifty_deltas_then_its_completion() {
    let script = script();
    assert_eq!(script.len(), 1);
    let response = script.first().expect("one long reply");
    assert_eq!(response.status, 200);
    let body = String::from_utf8(response.body.clone()).expect("the stream is text");
    assert_eq!(
        body.matches("event: response.output_text.delta").count(),
        DELTAS
    );
    assert!(body.contains("response.output_item.done"), "{body:?}");
    assert!(body.contains("response.completed"), "{body:?}");
    assert!(body.contains(TAIL), "the done item carries the whole reply");
    // One prompt in, the whole reply out, in whole tokens.
    assert!(body.contains("\"output_tokens\":25600"), "{body:?}");
}

#[test]
fn a_terminal_pty_write_reports_its_return() {
    assert_eq!(
        write_bytes("1092069 write(5</dev/pts/3>, \"hello\", 5) = 5"),
        Some(5)
    );
}

#[test]
fn a_write_holding_equals_signs_reports_its_return() {
    assert_eq!(
        write_bytes("1092069 write(7</dev/pts/9>, \"a=b\", 3) = 3"),
        Some(3)
    );
}

#[test]
fn other_calls_unfinished_lines_and_errors_carry_no_bytes() {
    assert_eq!(
        write_bytes("1092069 read(5</dev/pts/3>, \"a\", 1) = 1"),
        None
    );
    assert_eq!(
        write_bytes("1092069 write(7<socket:[123]>, \"a\", 1) = 1"),
        None
    );
    assert_eq!(write_bytes("1092069 <... write resumed> ) = 3"), None);
    assert_eq!(
        write_bytes(
            "1092069 write(5</dev/pts/3>, \"a\", 1) = -1 EAGAIN (Resource temporarily unavailable)"
        ),
        None
    );
}

#[test]
fn write_sizes_keep_every_terminal_write_in_order() {
    let strace = [
        "1092069 write(5</dev/pts/3>, \"a\", 1) = 1",
        "1092069 write(7<socket:[123]>, \"b\", 1) = 1",
        "1092071 write(5</dev/pts/4>, \"c=d\", 3) = 3",
        "1092069 <... write resumed> ) = 121",
        "1092069 read(5</dev/pts/3>, \"e\", 1) = 1",
    ]
    .join("\n");
    assert_eq!(write_sizes(&strace), [1, 3]);
}

#[test]
fn no_terminal_write_summarizes_to_nothing() {
    assert!(summarize(Vec::new()).is_none());
}

#[test]
fn a_single_write_summarizes_to_itself() {
    let summary = summarize(vec![80]).expect("one write");
    assert_eq!(summary.writes, 1);
    assert_eq!(
        (
            summary.total,
            summary.min,
            summary.p50,
            summary.p90,
            summary.max
        ),
        (80, 80, 80, 80, 80)
    );
}

#[test]
fn the_summary_sorts_counts_and_percentiles() {
    let summary = summarize(vec![30, 10, 20]).expect("three writes");
    assert_eq!(summary.writes, 3);
    assert_eq!(summary.total, 60);
    assert_eq!(
        (summary.min, summary.p50, summary.p90, summary.max),
        (10, 20, 30, 30)
    );
    let many: Vec<u64> = (1..=10).map(|n| n * 10).collect();
    let summary = summarize(many).expect("ten writes");
    assert_eq!(
        (summary.min, summary.p50, summary.p90, summary.max),
        (10, 60, 100, 100)
    );
}

#[test]
fn the_strace_capture_without_a_terminal_write_fails_the_run() {
    let exe = std::env::current_exe().expect("the test binary has a path");
    let home = Home::new(&exe).expect("a home copies the test binary");
    let err = strace_summary(&home).expect_err("no capture exists");
    assert!(err.contains("stream-writes.txt"), "{err}");
}

#[test]
fn clean_samples_carry_cpu_window_rate_and_bytes() {
    let samples = clean_samples(3_600, 43_000, 379_067);
    let value = |metric: &str| {
        samples
            .iter()
            .find(|(id, _)| *id == metric)
            .unwrap_or_else(|| panic!("{metric} is sampled"))
            .1
            .clone()
    };
    assert_eq!(value("terminal_stream_cpu_ms").as_u64(), Some(3_600));
    assert_eq!(value("terminal_stream_window_ms").as_u64(), Some(43_000));
    let rate = value("terminal_stream_ms_per_s")
        .as_f64()
        .expect("a rate in ms per streaming second");
    assert!((rate - 83.72).abs() < 0.01, "{rate}");
    assert_eq!(value("terminal_stream_pty_bytes").as_u64(), Some(379_067));
}

#[test]
fn the_cpu_rate_divides_by_one_on_an_empty_window() {
    let samples = clean_samples(50, 0, 0);
    let rate = samples
        .iter()
        .find(|(id, _)| *id == "terminal_stream_ms_per_s")
        .expect("the rate is sampled")
        .1
        .as_f64()
        .expect("a rate");
    assert_eq!(rate, 50_000.0);
}

#[test]
fn write_samples_carry_the_distribution_beside_the_bytes() {
    let summary = WriteSummary {
        writes: 454,
        total: 379_067,
        min: 22,
        p50: 121,
        p90: 5_858,
        max: 10_963,
    };
    let samples = write_samples(&summary, 379_067);
    let distribution = samples
        .iter()
        .find(|(id, _)| *id == "terminal_stream_writes")
        .expect("the distribution is sampled")
        .1
        .clone();
    assert_eq!(
        distribution
            .get("writes")
            .and_then(serde_json::Value::as_u64),
        Some(454)
    );
    assert_eq!(
        distribution.get("min").and_then(serde_json::Value::as_u64),
        Some(22)
    );
    assert_eq!(
        distribution.get("p50").and_then(serde_json::Value::as_u64),
        Some(121)
    );
    assert_eq!(
        distribution.get("p90").and_then(serde_json::Value::as_u64),
        Some(5_858)
    );
    assert_eq!(
        distribution.get("max").and_then(serde_json::Value::as_u64),
        Some(10_963)
    );
    assert_eq!(
        samples
            .iter()
            .find(|(id, _)| *id == "terminal_stream_pty_bytes")
            .expect("the bytes are sampled")
            .1
            .as_u64(),
        Some(379_067)
    );
}

#[test]
fn the_window_counts_fake_milliseconds() {
    let clock = FakeClock::new();
    let start = clock.now();
    assert_eq!(window_ms(&*clock, start), 0);
    let earlier = start
        .checked_sub(Duration::from_millis(1_500))
        .expect("a representable start");
    assert_eq!(window_ms(&*clock, earlier), 1_500);
}
