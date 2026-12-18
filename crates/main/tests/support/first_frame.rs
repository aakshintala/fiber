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
const REPORT_CAP: usize = 8 * 1024;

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
fn startup_spans_text(home: &Path, pid: u32) -> String {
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
fn recent_log_tail(home: &Path, pid: u32) -> String {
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
fn first_frame_report(what: &str, spans: &str, tail: &str) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn op_line(op: &str, ms: u64) -> String {
        format!(
            "{{\"ts\":1700000000007,\"level\":\"debug\",\"process\":\"tui\",\"code\":\"op_timing\",\"message\":\"An operation ended.\",\"data\":{{\"op\":\"{op}\",\"ms\":{ms}}}}}\n"
        )
    }

    fn seeded_home(name: &str, contents: &str) -> (Setup, std::path::PathBuf) {
        let setup = Setup::new();
        let home = setup.home();
        fs::create_dir_all(home.join("logs")).unwrap();
        fs::write(home.join("logs").join(name), contents).unwrap();
        (setup, home)
    }

    #[test]
    fn the_report_names_the_wait_then_spans_then_tail() {
        let spans = "op=tui.attach_setup ms=7\nop=tui.startup ms=1200";
        let report = first_frame_report("home with its box", spans, "line one");
        let wait = report.find("home with its box").unwrap();
        let at_spans = report.find("startup spans:").unwrap();
        let at_tail = report.find("recent log tail:").unwrap();
        assert!(wait < at_spans && at_spans < at_tail, "{report}");
        assert!(report.contains("op=tui.attach_setup ms=7"), "{report}");
        assert!(report.contains("op=tui.startup ms=1200"), "{report}");
        assert!(report.contains("line one"), "{report}");
    }

    #[test]
    fn complete_op_lines_parse_and_a_torn_tail_is_dropped() {
        let torn = op_line("tui.torn", 9);
        let contents = format!(
            "{}{{\"code\":\"other\",\"data\":{{\"op\":\"x\",\"ms\":1}}}}\n{}{}",
            op_line("tui.attach_setup", 7),
            op_line("tui.startup", 1200),
            torn.trim_end()
        );
        let (_setup, home) = seeded_home("tui-4242.log", &contents);
        let spans = startup_spans_text(&home, 4242);
        assert_eq!(
            spans, "op=tui.attach_setup ms=7\nop=tui.startup ms=1200",
            "complete op lines only, no torn tail, no other codes"
        );
    }

    #[test]
    fn the_forced_expiry_report_carries_the_seeded_spans() {
        let (_setup, home) = seeded_home("tui-4242.log", &op_line("tui.attach_setup", 7));
        let report = first_frame_report(
            "home with its box",
            &startup_spans_text(&home, 4242),
            &recent_log_tail(&home, 4242),
        );
        assert!(report.contains("tui.attach_setup"), "{report}");
        assert!(report.contains("ms=7"), "{report}");
    }

    /// Forces a real expiry through `wait_screen_leading`: the wait's
    /// deadline is already spent, so its predicate never gets a frame it
    /// accepts and the wait panics with the lead in front.
    #[test]
    fn an_expired_first_frame_wait_reports_the_seeded_spans() {
        use std::io::Write as _;

        let contents = format!(
            "{}{}",
            op_line("tui.attach_setup", 7),
            op_line("tui.startup", 1200)
        );
        let (setup, _home) = seeded_home("tui-4242.log", &contents);
        let term = super::super::pty::open(100, 40);
        let mut slave = term.terminal;
        slave.write_all(b"test-mark-4242").unwrap();
        let master = std::fs::File::from(term.main);
        let clock = Box::leak(Box::new(fakes::clock::FakeClock::new()));
        let spent = super::super::Deadline::on(&**clock);
        // No code under test waits on the clock here; it only ages the wait's deadline (ruling 6179406086).
        #[allow(
            clippy::disallowed_methods,
            reason = "no code under test waits on the clock (ruling 6179406086)"
        )]
        clock.advance(super::super::WAITS);
        let mut run = super::super::pty::Run::attach(master, 100, 40, spent);
        for _ in 0..100_000 {
            if run.output().windows(14).any(|w| w == b"test-mark-4242") {
                break;
            }
            std::thread::yield_now();
        }
        let mark = run.wait_bytes_any(b"test-mark-4242", "the seeded test marker");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            run.wait_screen_leading(
                mark,
                "home with its box",
                |_| false,
                || first_frame_lead(&setup, 4242),
            )
        }));
        assert!(result.is_err(), "the forced wait should expire");
        let payload = result.err().unwrap();
        let text = payload.downcast::<String>().unwrap();
        assert!(text.contains("home with its box"), "{text}");
        assert!(text.contains("op=tui.attach_setup ms=7"), "{text}");
        assert!(text.contains("op=tui.startup ms=1200"), "{text}");
    }

    #[test]
    fn no_file_or_no_op_lines_is_an_explicit_absence() {
        let setup = Setup::new();
        let absent = startup_spans_text(&setup.home(), 4242);
        assert_eq!(
            absent,
            "no startup spans in tui-4242.log (spans record at debug only)"
        );
        let (_setup, home) = seeded_home("tui-4242.log", "{\"code\":\"other\"}\n");
        assert_eq!(startup_spans_text(&home, 4242), absent);
    }

    #[test]
    fn the_tail_keeps_the_last_twenty_lines_and_notes_a_missing_log() {
        let text: String = (0..30).map(|n| format!("row {n}\n")).collect();
        let (_setup, home) = seeded_home("tui-4242.log", &text);
        let tail = recent_log_tail(&home, 4242);
        assert!(tail.contains("row 29"), "{tail}");
        assert!(tail.contains("row 10"), "{tail}");
        assert!(!tail.contains("row 9\n"), "{tail}");
        assert!(tail.contains("hub.log: not read"), "{tail}");
    }

    #[test]
    fn the_tail_stays_under_the_cap_for_huge_lines() {
        let huge = format!("{}\n", "é".repeat(50_000));
        let (_setup, home) = seeded_home("tui-4242.log", &huge.repeat(30));
        fs::write(home.join("logs").join("hub.log"), huge.repeat(30)).unwrap();
        let tail = recent_log_tail(&home, 4242);
        assert!(tail.len() <= REPORT_CAP, "{} bytes", tail.len());
        assert!(tail.contains("hub.log:"), "the hub log keeps its section");
    }

    #[test]
    fn an_unreadable_log_is_a_note_not_a_panic() {
        let (setup, _home) = seeded_home("hub.log", "x\n");
        let home = setup.home();
        fs::create_dir(home.join("logs").join("tui-1.log")).unwrap();
        let lead = first_frame_lead(&setup, 1);
        assert!(lead.contains("no startup spans in tui-1.log"), "{lead}");
        assert!(lead.contains("tui-1.log: not read"), "{lead}");
        assert!(lead.ends_with("\n\n"), "{lead:?}");
    }
}
