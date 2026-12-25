use super::*;
use crate::open_log;
use contract::SessionId;
use contract::events::EventKind;
use std::io::SeekFrom;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use fakes::Deadline;

const DEADLINE: Duration = Duration::from_secs(10);

fn write(dir: &std::path::Path, bytes: &[u8]) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::write(dir.join("events.jsonl"), bytes).unwrap();
}

fn project(home: &std::path::Path, key: &str, id: &str, logged: bool) {
    let dir = home.join("projects").join(key).join("sessions").join(id);
    std::fs::create_dir_all(&dir).unwrap();
    if logged {
        std::fs::write(
            dir.join("events.jsonl"),
            b"{\"kind\":\"session_started\"}\n",
        )
        .unwrap();
    }
}

/// A malformed ID at an API that normally receives the transparent wire type.
fn raw_id(text: &str) -> SessionId {
    serde_json::from_value(serde_json::Value::String(text.to_owned()))
        .expect("SessionId keeps its transparent serde representation")
}

#[test]
fn kind_of_reads_the_kind_string() {
    assert_eq!(
        kind_of(br#"{"kind":"fiber_exited"}"#).as_deref(),
        Some("fiber_exited")
    );
    assert_eq!(kind_of(b"not json"), None);
    assert_eq!(kind_of(br#"{"kind":7}"#), None);
    assert_eq!(kind_of(br#"{"ts":1}"#), None);
}

#[test]
fn last_kind_reads_only_a_whole_last_line() {
    let home = fakes::TempDir::new("log-last-kind");
    let dir = home.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    // Missing and empty logs give nothing.
    assert_eq!(last_kind(&dir), None);
    write(&dir, b"");
    assert_eq!(last_kind(&dir), None);
    write(&dir, b"{\"kind\":\"a\"}\n{\"kind\":\"fiber_exited\"}\n");
    assert_eq!(last_kind(&dir).as_deref(), Some("fiber_exited"));
    // A final line without a trailing newline still counts.
    write(&dir, b"{\"kind\":\"fiber_exited\"}");
    assert_eq!(last_kind(&dir).as_deref(), Some("fiber_exited"));
    // A torn tail does not parse.
    write(&dir, b"{\"kind\":\"fiber_exited\"}\n{\"kind\":\"tu");
    assert_eq!(last_kind(&dir), None);
    // A long log: only its tail is read.
    let filler = format!("{{\"kind\":\"x\",\"p\":\"{}\"}}\n", "y".repeat(100_000));
    write(
        &dir,
        format!("{filler}{{\"kind\":\"rewound\"}}\n").as_bytes(),
    );
    assert_eq!(last_kind(&dir).as_deref(), Some("rewound"));
    // A last line longer than the tail is neither exit line.
    write(
        &dir,
        format!("{{\"kind\":\"fiber_exited\"}}\n{filler}").as_bytes(),
    );
    assert_eq!(last_kind(&dir), None);
    // Even when the tail of that line happens to parse on its own.
    let inner = |pad: usize| {
        format!(
            "{{\"kind\":\"fiber_exited\",\"p\":\"{}\"}}",
            "y".repeat(pad)
        )
    };
    let pad = usize::try_from(TAIL).unwrap() - 1 - inner(0).len();
    write(&dir, format!("not json {}\n", inner(pad)).as_bytes());
    assert_eq!(last_kind(&dir), None);
    // A last line well inside the tail reads whole.
    let long = format!("{{\"kind\":\"z\",\"p\":\"{}\"}}\n", "y".repeat(2_000));
    write(&dir, format!("{filler}{long}").as_bytes());
    assert_eq!(last_kind(&dir).as_deref(), Some("z"));
}

#[test]
fn is_archived_reads_the_last_marker_in_file_order() {
    let home = fakes::TempDir::new("log-is-archived");
    let dir = home.path().join("s");
    // A missing log, and one with neither marker, read as not archived.
    assert!(!is_archived(&dir));
    write(&dir, b"");
    assert!(!is_archived(&dir));
    write(&dir, b"{\"kind\":\"session_started\"}\n");
    assert!(!is_archived(&dir));
    // An archived marker after the start archives the session.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"archived\"}\n",
    );
    assert!(is_archived(&dir));
    // A resume, a new fiber_started after the marker, unarchives it.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"archived\"}\n{\"kind\":\"fiber_started\"}\n",
    );
    assert!(!is_archived(&dir));
    // A repeated cycle archives it again.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"archived\"}\n{\"kind\":\"fiber_started\"}\n{\"kind\":\"archived\"}\n",
    );
    assert!(is_archived(&dir));
    // File order wins over timestamps: a newer-started line still comes
    // first when it was written earlier.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\",\"ts\":9}\n{\"kind\":\"archived\",\"ts\":1}\n",
    );
    assert!(is_archived(&dir));
    write(
        &dir,
        b"{\"kind\":\"archived\",\"ts\":9}\n{\"kind\":\"fiber_started\",\"ts\":1}\n",
    );
    assert!(!is_archived(&dir));
    // Intervening job lines change nothing.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"job_started\"}\n{\"kind\":\"archived\"}\n{\"kind\":\"job_completed\"}\n",
    );
    assert!(is_archived(&dir));
    // Shell lines are inert: neither starts nor stops the archive.
    write(
        &dir,
        b"{\"kind\":\"shell_command_started\",\"command_id\":\"c\"}\n{\"kind\":\"archived\"}\n{\"kind\":\"shell_command_delta\",\"text\":\"o\"}\n",
    );
    assert!(is_archived(&dir));
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"shell_command_started\",\"command_id\":\"c\"}\n{\"kind\":\"shell_command_delta\",\"text\":\"o\"}\n",
    );
    assert!(!is_archived(&dir));
    // A torn trailing marker is skipped: the last complete marker wins.
    write(
        &dir,
        b"{\"kind\":\"fiber_started\"}\n{\"kind\":\"archived\"}\n{\"kind\":\"arch",
    );
    assert!(is_archived(&dir));
    write(
        &dir,
        b"{\"kind\":\"archived\"}\n{\"kind\":\"fiber_started\"}\n{\"kind\":\"arch",
    );
    assert!(!is_archived(&dir));
}

#[test]
fn complete_len_of_stops_at_the_last_newline() {
    let home = fakes::TempDir::new("log-complete-len");
    let dir = home.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(complete_len_of(&dir), 0);
    write(&dir, b"");
    assert_eq!(complete_len_of(&dir), 0);
    write(&dir, b"abc");
    assert_eq!(complete_len_of(&dir), 0);
    write(&dir, b"abc\n");
    assert_eq!(complete_len_of(&dir), 4);
    write(&dir, b"ab\ncd\nXY");
    assert_eq!(complete_len_of(&dir), 6);
    write(&dir, b"ab\ncd\n");
    assert_eq!(complete_len_of(&dir), 6);
}

#[test]
fn complete_len_of_scans_back_across_chunk_edges() {
    let home = fakes::TempDir::new("log-complete-edge");
    let dir = home.path().join("s");
    let tail = usize::try_from(TAIL).unwrap();
    // No newline across more than three chunks reads to the start.
    write(&dir, &vec![b'x'; tail * 3 + 7]);
    assert_eq!(complete_len_of(&dir), 0);
    // The last newline's distance past it decides the chunks read:
    // one byte, exactly one chunk, and one past it.
    for suffix in [1, tail, tail + 1] {
        let mut bytes = vec![b'x'; tail * 2];
        bytes.push(b'\n');
        bytes.extend_from_slice(&vec![b'y'; suffix]);
        write(&dir, &bytes);
        assert_eq!(
            complete_len_of(&dir),
            tail as u64 * 2 + 1,
            "suffix {suffix} past the last newline"
        );
    }
    // A torn tail longer than two chunks is dropped: the end stays at
    // the last newline before it.
    let mut bytes = vec![b'x'; 3];
    bytes.push(b'\n');
    bytes.extend_from_slice(&vec![b'y'; tail * 2 + 11]);
    write(&dir, &bytes);
    assert_eq!(complete_len_of(&dir), 4);
}

#[test]
fn complete_len_of_a_long_log_reads_at_most_two_chunks() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Counting<R> {
        inner: R,
        bytes: AtomicUsize,
    }
    impl<R: std::io::Read> std::io::Read for Counting<R> {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.inner.read(buf)?;
            self.bytes.fetch_add(n, Ordering::SeqCst);
            Ok(n)
        }
    }
    impl<R: std::io::Seek> std::io::Seek for Counting<R> {
        fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
            self.inner.seek(pos)
        }
    }
    let tail = usize::try_from(TAIL).unwrap();
    let mut bytes = vec![b'x'; 8 * 1024 * 1024 - 40];
    bytes.extend_from_slice(b"{\"kind\":\"fiber_exited\"}\n");
    bytes.extend_from_slice(b"torn");
    let cursor = std::io::Cursor::new(bytes.clone());
    let len = bytes.len() as u64;
    let mut counting = Counting {
        inner: cursor,
        bytes: AtomicUsize::new(0),
    };
    let end = complete_len_in(&mut counting, len).unwrap();
    assert_eq!(end, len - 4);
    assert!(
        counting.bytes.load(Ordering::SeqCst) <= tail * 2,
        "read {} bytes, at most two chunks",
        counting.bytes.load(Ordering::SeqCst)
    );
}

#[test]
fn tail_lines_holds_the_window_complete_lines() {
    let home = fakes::TempDir::new("log-tail-lines");
    let dir = home.path().join("s");
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(tail_lines(&dir), Vec::<Vec<u8>>::new());
    let turn = |ts: u64| format!("{{\"kind\":\"turn_completed\",\"ts\":{ts}}}");
    write(&dir, format!("{}\n{}\n", turn(1), turn(2)).as_bytes());
    assert_eq!(
        tail_lines(&dir),
        vec![turn(1).into_bytes(), turn(2).into_bytes()]
    );
    // A torn last line is dropped.
    write(&dir, format!("{}\npartial", turn(3)).as_bytes());
    assert_eq!(tail_lines(&dir), vec![turn(3).into_bytes()]);
    // Empty lines are dropped.
    write(&dir, format!("\n{}\n\n", turn(4)).as_bytes());
    assert_eq!(tail_lines(&dir), vec![turn(4).into_bytes()]);
}

#[test]
fn tail_lines_at_a_window_edge_counts_a_whole_line_but_not_a_partial_one() {
    let home = fakes::TempDir::new("log-tail-edge");
    let dir = home.path().join("s");
    let tail = usize::try_from(TAIL).unwrap();
    let target = b"{\"kind\":\"turn_completed\",\"ts\":7}\n";
    let filler = b"{\"kind\":\"x\",\"ts\":1}\n";
    let pad = |n: usize| {
        let mut out = filler.repeat(n / filler.len());
        out.extend_from_slice(&vec![b'\n'; n % filler.len()]);
        out
    };
    let suffix = pad(tail - target.len());
    assert_eq!(target.len() + suffix.len(), tail);
    std::fs::create_dir_all(&dir).unwrap();
    let mut bytes = filler.to_vec();
    bytes.extend_from_slice(target);
    bytes.extend_from_slice(&suffix);
    write(&dir, &bytes);
    assert!(
        tail_lines(&dir)
            .iter()
            .any(|line| line == &target[..target.len() - 1])
    );
    // The window starts inside a trash line: its remainder is partial.
    let mut bytes = filler.to_vec();
    bytes.extend_from_slice(b"TRASH");
    bytes.extend_from_slice(target);
    bytes.extend_from_slice(&suffix);
    write(&dir, &bytes);
    assert!(
        !tail_lines(&dir)
            .iter()
            .any(|line| line == &target[..target.len() - 1])
    );
}

#[test]
fn lines_from_hands_complete_lines_from_an_offset() {
    let home = fakes::TempDir::new("log-lines-from");
    let dir = home.path().join("s");
    // A missing log is None.
    std::fs::create_dir_all(&dir).unwrap();
    assert!(lines_from(&dir, 0, |_| {}).is_none());
    write(&dir, b"");
    let scan = lines_from(&dir, 0, |_| panic!("empty hands nothing")).unwrap();
    assert_eq!((scan.end, scan.restarted), (0, false));
    write(&dir, b"{\"kind\":\"a\"}\n{\"kind\":\"b\"}\n");
    let mut seen = Vec::new();
    let scan = lines_from(&dir, 0, |line| seen.push(line.to_vec())).unwrap();
    assert_eq!(
        seen,
        vec![b"{\"kind\":\"a\"}".to_vec(), b"{\"kind\":\"b\"}".to_vec()]
    );
    assert_eq!((scan.end, scan.restarted), (26, false));
    // Mid-file at a line start.
    let mut seen = Vec::new();
    let scan = lines_from(&dir, 13, |line| seen.push(line.to_vec())).unwrap();
    assert_eq!(seen, vec![b"{\"kind\":\"b\"}".to_vec()]);
    assert_eq!((scan.end, scan.restarted), (26, false));
    // At the end hands nothing.
    let scan = lines_from(&dir, 26, |_| panic!("at end hands nothing")).unwrap();
    assert_eq!((scan.end, scan.restarted), (26, false));
    // Past the end restarts from zero.
    let mut seen = Vec::new();
    let scan = lines_from(&dir, 99, |line| seen.push(line.to_vec())).unwrap();
    assert_eq!(seen.len(), 2);
    assert_eq!((scan.end, scan.restarted), (26, true));
    // A partial tail is left unread, then read once it completes.
    write(&dir, b"{\"kind\":\"a\"}\npartial");
    let mut seen = Vec::new();
    let scan = lines_from(&dir, 0, |line| seen.push(line.to_vec())).unwrap();
    assert_eq!(seen, vec![b"{\"kind\":\"a\"}".to_vec()]);
    assert_eq!(scan.end, 13);
    write(&dir, b"{\"kind\":\"a\"}\npartial\n");
    let mut seen = Vec::new();
    let scan = lines_from(&dir, scan.end, |line| seen.push(line.to_vec())).unwrap();
    assert_eq!(seen, vec![b"partial".to_vec()]);
    assert_eq!(scan.end, 21);
}

#[test]
fn find_session_returns_the_first_project_in_key_order() {
    let home = fakes::TempDir::new("log-find-session");
    let id = SessionId::parse("s_e29d981844ba2750").expect("canonical session ID");
    assert_eq!(find_session(home.path(), &id), None);
    project(home.path(), "b", id.as_str(), false);
    let (key, dir) = find_session(home.path(), &id).unwrap();
    assert_eq!(key, "b");
    assert_eq!(
        dir,
        home.path()
            .join("projects")
            .join("b")
            .join("sessions")
            .join(id.as_str())
    );
    // Both hold it: the earlier key wins.
    project(home.path(), "a", id.as_str(), false);
    let (key, _) = find_session(home.path(), &id).unwrap();
    assert_eq!(key, "a");
    // A directory without a log is still found.
    assert!(find_session(home.path(), &id).is_some());
    // Bad ids give nothing.
    for bad in ["", "..", ".", "a/b", "a\\b"] {
        assert_eq!(find_session(home.path(), &raw_id(bad)), None, "{bad}");
    }
}

#[test]
fn find_session_dir_finds_logless_directories_in_key_order_and_skips_symlinks() {
    let home = fakes::TempDir::new("log-find-session-dir");
    let id = SessionId::parse("s_e29d981844ba2750").expect("canonical session ID");
    let target = home.path().join("target");
    std::fs::create_dir(&target).unwrap();
    let linked = home.path().join("projects/-a/sessions").join(id.as_str());
    std::fs::create_dir_all(linked.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&target, &linked).unwrap();
    project(home.path(), "-b", id.as_str(), false);

    assert_eq!(
        crate::find_session_dir(home.path(), &id),
        Some((
            "-b".to_owned(),
            home.path().join("projects/-b/sessions").join(id.as_str())
        )),
        "the earlier linked path is not a plain session directory"
    );

    std::fs::remove_file(&linked).unwrap();
    project(home.path(), "-a", id.as_str(), false);
    let found = crate::find_session_dir(home.path(), &id).unwrap();
    assert_eq!(found.0, "-a", "the first plain directory in key order wins");
    assert!(
        !found.1.join("events.jsonl").exists(),
        "the log is optional"
    );
}

#[test]
fn find_logged_session_skips_a_directory_without_a_log() {
    let home = fakes::TempDir::new("log-find-logged");
    let id = SessionId::parse("s_e29d981844ba2750").expect("canonical session ID");
    project(home.path(), "a", id.as_str(), false);
    project(home.path(), "b", id.as_str(), true);
    // `find_session` sees the earlier directory; the logged lookup
    // skips it for the later log.
    assert_eq!(find_session(home.path(), &id).unwrap().0, "a");
    assert_eq!(find_logged_session(home.path(), &id).unwrap().0, "b");
    // Both hold logs: the earlier key wins.
    project(home.path(), "a2", id.as_str(), true);
    std::fs::write(
        home.path()
            .join("projects")
            .join("a")
            .join("sessions")
            .join(id.as_str())
            .join("events.jsonl"),
        b"x\n",
    )
    .unwrap();
    assert_eq!(find_logged_session(home.path(), &id).unwrap().0, "a");
    // A directory named events.jsonl does not count.
    let home2 = fakes::TempDir::new("log-find-logged-dir");
    let dir = home2
        .path()
        .join("projects")
        .join("a")
        .join("sessions")
        .join(id.as_str());
    std::fs::create_dir_all(dir.join("events.jsonl")).unwrap();
    assert_eq!(find_logged_session(home2.path(), &id), None);
    assert_eq!(
        find_logged_session(
            home.path(),
            &SessionId::parse("s_e78bab3e12c8d5fd").expect("canonical session ID")
        ),
        None
    );
    for bad in ["", "..", ".", "a/b"] {
        assert_eq!(
            find_logged_session(home.path(), &raw_id(bad)),
            None,
            "{bad}"
        );
    }
}

#[test]
fn project_lookup_resolves_hashed_and_legacy_directories_without_crossing_projects() {
    let home = fakes::TempDir::new("log-project-lookup-identities");
    let identity = std::path::Path::new("/a-b");
    let hashed = support::project_key::project_key(identity);
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    let hashed_dir = home
        .path()
        .join("projects")
        .join(&hashed)
        .join("sessions")
        .join(id.as_str());
    let legacy_dir = home.path().join("projects/-a-b/sessions").join(id.as_str());
    std::fs::create_dir_all(&hashed_dir).unwrap();
    std::fs::create_dir_all(&legacy_dir).unwrap();
    std::fs::write(
        hashed_dir.join("events.jsonl"),
        b"{\"kind\":\"session_started\",\"payload\":{\"workspace\":\"/a-b\"}}\n",
    )
    .unwrap();
    std::fs::write(
        home.path()
            .join("projects")
            .join(&hashed)
            .join("legacy-key"),
        b"-a-b",
    )
    .unwrap();
    std::fs::write(
        legacy_dir.join("events.jsonl"),
        b"{\"kind\":\"session_started\",\"payload\":{\"workspace\":\"/a-b\"}}\n",
    )
    .unwrap();

    assert_eq!(
        find_session(home.path(), &id),
        Some(("-a-b".to_owned(), legacy_dir.clone()))
    );
    std::fs::remove_dir_all(&legacy_dir).unwrap();
    assert_eq!(
        find_session_in_project(home.path(), "-a-b", &id),
        Some((hashed.clone(), hashed_dir.clone()))
    );
    assert_eq!(
        find_logged_session_in(home.path(), identity, &id, &|workspace| workspace == "/a-b"),
        Some((hashed, hashed_dir))
    );
    assert!(
        find_logged_session_in(home.path(), identity, &id, &|workspace| workspace
            == "/wrong")
        .is_none()
    );
}

#[test]
fn find_session_in_project_resolves_slugged_hashed_key_and_absent_id() {
    let home = fakes::TempDir::new("log-find-project-key");
    let id =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let legacy = "a";
    let key = "a-0123456789abcdef";
    let dir = home
        .path()
        .join("projects")
        .join(legacy)
        .join("sessions")
        .join(id.as_str());
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(
        find_session_in_project(home.path(), key, &id),
        Some((key.to_owned(), dir))
    );
    assert_eq!(
        find_session_in_project(
            home.path(),
            key,
            &SessionId::parse("s_e78bab3e12c8d5fd").expect("canonical session ID")
        ),
        None
    );
}

#[test]
fn find_session_in_project_tests_marker_and_legacy_disjuncts() {
    let home = fakes::TempDir::new("log-find-project-key-marker");
    let id =
        SessionId::parse(("s_aaaaaaaaaaaaaaaa".to_owned()).as_str()).expect("canonical session ID");
    let key = "a-0123456789abcdef";
    let legacy_dir = home
        .path()
        .join("projects")
        .join("a")
        .join("sessions")
        .join(id.as_str());
    project(home.path(), "a", id.as_str(), false);
    let hashed_dir = home.path().join("projects").join(key);
    std::fs::create_dir_all(hashed_dir.join("sessions").join(id.as_str())).unwrap();
    std::fs::write(hashed_dir.join("legacy-key"), b"a").unwrap();
    assert_eq!(
        find_session_in_project(home.path(), key, &id),
        Some((key.to_owned(), legacy_dir.clone()))
    );
    let marker_id =
        SessionId::parse(("s_bbbbbbbbbbbbbbbb".to_owned()).as_str()).expect("canonical session ID");
    let marker_dir = hashed_dir.join("sessions").join(marker_id.as_str());
    std::fs::create_dir_all(&marker_dir).unwrap();
    assert_eq!(
        find_session_in_project(home.path(), "a", &marker_id),
        Some((key.to_owned(), marker_dir))
    );
    assert_eq!(
        find_session_in_project(
            home.path(),
            "a",
            &SessionId::parse("s_e78bab3e12c8d5fd").expect("canonical session ID")
        ),
        None
    );

    let adversarial = fakes::TempDir::new("log-find-project-key-wrong-marker");
    let physical = "a-0123456789abcdef";
    let adversarial_id =
        SessionId::parse(("s_cccccccccccccccc".to_owned()).as_str()).expect("canonical session ID");
    let project_dir = adversarial.path().join("projects").join(physical);
    let session_dir = project_dir.join("sessions").join(adversarial_id.as_str());
    std::fs::create_dir_all(&session_dir).unwrap();
    let other_suffixed_key = "b-0123456789abcdef";
    std::fs::write(
        project_dir.join("legacy-key"),
        other_suffixed_key.as_bytes(),
    )
    .unwrap();
    assert_eq!(
        find_session_in_project(adversarial.path(), other_suffixed_key, &adversarial_id),
        None
    );
}

#[test]
fn malformed_project_key_suffix_does_not_select_a_legacy_slug() {
    let home = fakes::TempDir::new("log-project-key-invalid-suffix");
    let id =
        SessionId::parse(("s_0123456789abcdef".to_owned()).as_str()).expect("canonical session ID");
    for key in [
        "-a-b-short",
        "-a-b-0123456789abcdeg",
        "-a-b-0123456789ABCDE",
    ] {
        project(home.path(), key, id.as_str(), false);
        assert!(find_session_in_project(home.path(), "-a-b-0123456789abcdef", &id).is_none());
    }
}

#[test]
fn a_project_list_reads_projects_once_and_resolves_as_the_single_lookup() {
    let home = fakes::TempDir::new("log-project-list");
    let key = "a-0123456789abcdef";
    project(home.path(), "a", "s_aaaaaaaaaaaaaaaa", false);
    project(home.path(), key, "s_bbbbbbbbbbbbbbbb", false);
    let before = project_scans();
    let projects = Projects::read(home.path());
    for id in ["s_aaaaaaaaaaaaaaaa", "s_bbbbbbbbbbbbbbbb"] {
        let found = projects.find_session_in_project(key, &raw_id(id));
        assert_eq!(found.map(|(key, _)| key).as_deref(), Some(key));
    }
    assert_eq!(project_scans() - before, 1);
}

#[test]
fn a_project_list_finds_a_project_renamed_after_it_was_read() {
    let home = fakes::TempDir::new("log-project-list-rename");
    let id = raw_id("s_aaaaaaaaaaaaaaaa");
    let key = "a-0123456789abcdef";
    project(home.path(), "a", id.as_str(), false);
    let projects = Projects::read(home.path());
    let renamed = home.path().join("projects").join(key);
    std::fs::rename(home.path().join("projects").join("a"), &renamed).unwrap();
    assert_eq!(
        projects.find_session_in_project(key, &id),
        Some((key.to_owned(), renamed.join("sessions").join(id.as_str())))
    );
}

#[test]
fn a_project_list_holds_no_session_whose_directory_is_gone() {
    let home = fakes::TempDir::new("log-project-list-gone");
    let id = raw_id("s_aaaaaaaaaaaaaaaa");
    project(home.path(), "a", id.as_str(), false);
    let projects = Projects::read(home.path());
    std::fs::remove_dir_all(home.path().join("projects").join("a")).unwrap();
    assert_eq!(projects.find_session_in_project("a", &id), None);
}

#[test]
fn legacy_slug_accepts_only_a_hash_suffixed_key() {
    assert_eq!(legacy_slug("a-0123456789abcdef"), Some("a"));
    assert_eq!(legacy_slug("a-b"), None);
    assert_eq!(legacy_slug("a"), None);
}

fn line() -> Envelope {
    Envelope {
        kind: EventKind::Unknown("x".into()),
        session_id: SessionId::parse("s_043a718774c572bd").expect("canonical session ID"),
        ts: 0,
        schema_version: 1,
        turn_id: None,
        action_id: None,
        seq: None,
        payload: Default::default(),
    }
}

#[test]
fn open_log_on_a_missing_log_is_not_found_naming_the_session_directory() {
    let home = fakes::TempDir::new("log-open-log-missing");
    let dir = home.path().join("s_aaaaaaaaaaaaaaaa");
    std::fs::create_dir_all(&dir).unwrap();
    let Err(Error::NotFound(path)) = open_log(&dir) else {
        panic!("a missing log opens");
    };
    assert_eq!(path, dir);
}

#[test]
fn open_log_under_a_regular_file_is_io_naming_the_log() {
    // The session path is a file, so the log under it cannot open for a
    // reason other than a missing log (`ENOTDIR`).
    let home = fakes::TempDir::new("log-open-log-file");
    let dir = home.path().join("s_aaaaaaaaaaaaaaaa");
    std::fs::write(&dir, b"not a directory").unwrap();
    let Err(Error::Io { path, .. }) = open_log(&dir) else {
        panic!("a log under a file opens");
    };
    assert_eq!(path, dir.join("events.jsonl"));
}

#[test]
fn open_log_on_an_existing_log_opens_it_for_reading() {
    use std::io::Read as _;
    let home = fakes::TempDir::new("log-open-log-present");
    let dir = home.path().join("s_aaaaaaaaaaaaaaaa");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("events.jsonl"), b"{\"kind\":\"x\"}\n").unwrap();
    let mut file = open_log(&dir).unwrap();
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).unwrap();
    assert_eq!(bytes, b"{\"kind\":\"x\"}\n");
}

#[test]
fn pending_is_false_for_an_empty_open_queue() {
    let state = State::default();
    assert!(!pending(&state));
}

#[test]
fn pending_is_true_with_a_queued_line() {
    let state = State {
        queue: VecDeque::from([line()]),
        ..Default::default()
    };
    assert!(pending(&state));
}

#[test]
fn pending_is_true_when_lagged() {
    let state = State {
        lagged: true,
        ..Default::default()
    };
    assert!(pending(&state));
}

#[test]
fn find_logged_session_in_uses_derived_directories_and_workspace_filter() {
    let home = fakes::TempDir::new("log-find-logged-in");
    let identity = std::path::Path::new("/a-b");
    let id = SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID");
    let candidates = crate::candidate_sessions_dirs(home.path(), identity);
    let legacy = candidates[0].join(id.as_str());
    std::fs::create_dir_all(&legacy).unwrap();
    let hashed = candidates[1].join(id.as_str());
    std::fs::create_dir_all(&hashed).unwrap();
    std::fs::write(
        hashed.join("events.jsonl"),
        b"{\"kind\":\"session_started\",\"payload\":{\"workspace\":\"/workspace\"}}\n",
    )
    .unwrap();
    let found = find_logged_session_in(home.path(), identity, &id, &|workspace| {
        workspace == "/workspace"
    });
    assert_eq!(
        found,
        Some((support::project_key::project_key(identity), hashed,))
    );
    assert!(find_logged_session_in(home.path(), identity, &id, &|_| false).is_none());
}

#[test]
fn pending_is_true_when_closed() {
    let state = State {
        end: End::Closed,
        ..Default::default()
    };
    assert!(pending(&state));
}

#[test]
fn pending_is_true_when_failed() {
    let state = State {
        end: End::Failed {
            session: "s".into(),
            cause: "c".into(),
        },
        ..Default::default()
    };
    assert!(pending(&state));
}

fn kept_line(kind: &str) -> Envelope {
    serde_json::from_str(&crate::fixtures::line(
        kind,
        "s_1",
        1,
        0,
        &serde_json::json!({}),
    ))
    .unwrap()
}

fn ended_watcher() -> (fakes::TempDir, Watcher) {
    let sessions = fakes::TempDir::new("log-unit-after-end");
    let log = crate::Log::create(
        sessions.path(),
        SessionId::parse("s_77ceec1a9c3f6d4a").expect("canonical session ID"),
        fakes::clock::FakeClock::new(),
    )
    .unwrap();
    let mut watcher = log.watch();
    drop(log);
    assert!(
        watcher
            .recv_timeout(DEADLINE)
            .expect("dropping the log ends its watchers")
            .unwrap()
            .is_none(),
        "the log's end"
    );
    (sessions, watcher)
}

#[test]
fn recv_after_end_returns_a_kept_line_pushed_after_the_end() {
    let (_sessions, mut watcher) = ended_watcher();
    watcher.injector().push_kept(kept_line("late"));
    assert_eq!(
        watcher.recv_after_end().kind(),
        EventKind::Unknown("late".into())
    );
}

#[test]
fn recv_after_end_waits_while_nothing_is_queued() {
    parked_after_end::clear();
    let (_sessions, mut watcher) = ended_watcher();
    let injector = watcher.injector();
    let (tx, rx) = mpsc::channel();
    thread::spawn(
        move || {
            if let Ok(()) = tx.send(watcher.recv_after_end().kind()) {}
        },
    );
    parked_after_end::wait();
    assert!(
        rx.try_recv().is_err(),
        "nothing queued: the call waits instead of returning the end"
    );
    injector.push_kept(kept_line("late"));
    assert_eq!(
        Deadline::after(Duration::from_secs(10))
            .recv(&rx)
            .expect("the pushed line wakes the wait"),
        EventKind::Unknown("late".into())
    );
}
