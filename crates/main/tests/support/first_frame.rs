//! What a first-home-frame wait attaches to its failure: the app's
//! startup timing spans and the recent structured-log tail, read from
//! files so the failure path never waits, signals or panics. The spans
//! name the slow phase when the frame is late.

use std::fs;
use std::path::Path;

use serde_json::Value;

use super::Setup;

/// Lines kept from the end of each log.
const TAIL_LINES: usize = 20;
/// Bytes kept from each log's tail; two logs plus headings stay under
/// [`REPORT_CAP`].
const TAIL_FILE_CAP: usize = 4000;
/// The most the recent-log-tail section may hold.
pub(crate) const REPORT_CAP: usize = 8 * 1024;

/// The file's text, or why it is unreadable. Invalid UTF-8 is replaced,
/// never a failure.
fn read_log(path: &Path) -> Result<String, String> {
    fs::read(path)
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .map_err(|error| error.to_string())
}

/// The `op_timing` records of the `tui-<pid>` log, one `op=<op> ms=<ms>`
/// line each, in file order. A final line with no newline is a torn
/// record and is dropped. With no file or no records the text says so
/// and that spans record at debug only.
pub(crate) fn startup_spans_text(home: &Path, pid: u32) -> String {
    let name = format!("tui-{pid}.log");
    let absent = format!("no startup spans in {name} (spans record at debug only)");
    let Ok(contents) = read_log(&home.join("logs").join(&name)) else {
        return absent;
    };
    let complete = contents.rfind('\n').map_or("", |end| &contents[..=end]);
    let spans: Vec<String> = complete
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|line| line["code"] == "op_timing")
        .map(|line| {
            let data = &line["data"];
            format!(
                "op={} ms={}",
                data["op"].as_str().unwrap_or("?"),
                data["ms"]
            )
        })
        .collect();
    if spans.is_empty() {
        absent
    } else {
        spans.join("\n")
    }
}

/// The last [`TAIL_LINES`] lines of `text`, oldest dropped first until
/// the rest fits `cap` bytes; one line longer than `cap` keeps its end.
fn tail_of(text: &str, cap: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let mut kept = lines
        .get(lines.len().saturating_sub(TAIL_LINES)..)
        .unwrap_or(&[]);
    while kept.iter().map(|line| line.len() + 1).sum::<usize>() > cap && kept.len() > 1 {
        kept = kept.get(1..).unwrap_or(&[]);
    }
    let joined = kept.join("\n");
    let mut start = joined.len().saturating_sub(cap);
    while !joined.is_char_boundary(start) {
        start += 1;
    }
    joined.get(start..).unwrap_or("").to_string()
}

/// The last lines of the `tui-<pid>` and hub logs, each under its name;
/// a log that cannot be read says why. The whole section stays under
/// [`REPORT_CAP`].
pub(crate) fn recent_log_tail(home: &Path, pid: u32) -> String {
    let logs = home.join("logs");
    let sections: Vec<String> = [format!("tui-{pid}.log"), "hub.log".to_string()]
        .into_iter()
        .map(|name| match read_log(&logs.join(&name)) {
            Ok(text) => format!("{name}:\n{}", tail_of(&text, TAIL_FILE_CAP)),
            Err(error) => format!("{name}: not read ({error})"),
        })
        .collect();
    let mut tail = sections.join("\n\n");
    if tail.len() > REPORT_CAP {
        let mut end = REPORT_CAP;
        while !tail.is_char_boundary(end) {
            end -= 1;
        }
        tail.truncate(end);
    }
    tail
}

/// The failure text: the wait that expired, then the spans, then the log
/// tail.
pub(crate) fn first_frame_report(what: &str, spans: &str, tail: &str) -> String {
    format!(
        "first home frame wait expired for {what}\n\nstartup spans:\n{spans}\n\nrecent log tail:\n{tail}"
    )
}

/// The lead of a first-frame wait's failure panic, read from the run's
/// logs. The wait's own text follows it, so the lead ends in a blank
/// line.
pub(crate) fn first_frame_lead(setup: &Setup, pid: u32) -> String {
    let home = setup.home();
    format!(
        "{}\n\n",
        first_frame_report(
            "the first home frame",
            &startup_spans_text(&home, pid),
            &recent_log_tail(&home, pid)
        )
    )
}
