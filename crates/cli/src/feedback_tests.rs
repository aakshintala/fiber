//! Tests for the shared feedback report both doors call: the report
//! text, the install value, the title cut, the link limit, the
//! write-once file with its collision bump, and the Diagnostics section's
//! filtering, windows and caps under a fake clock.

#![allow(clippy::unwrap_used, reason = "test helpers; a failure is the test's")]

use super::{
    DoctorText, FeedbackError, ReportContext, build_report, crash_details, diagnostics,
    install_method, issue_link, select_session, title, write,
};
use contract::clock::{Clock, wall_ms};
use contract::{ErrorCode, SessionId};
use fakes::clock::FakeClock;
use std::fs;
use std::path::Path;

const VERSION: &str = "0.3.0 (abc123)";
const PLATFORM: &str = "linux/x86_64";
const INSTALL: &str = "install.sh";
const DESCRIPTION: &str = "The picker opened empty.";
const DOCTOR: &str = "fiber 0.3.0 (abc123)\ndefault model: none\n";

/// A doctor text with nothing to take out of its public form.
fn same(text: String) -> DoctorText {
    DoctorText {
        public: text.clone(),
        full: text,
    }
}

const DIAGNOSTICS: &str = "## Diagnostics\n\nstub diagnostics\n";

fn stub_diagnostics(_: Option<&SessionId>) -> String {
    DIAGNOSTICS.to_owned()
}

/// A context writing into `cwd` with the stub doctor report and the stub
/// diagnostics.
fn ctx<'a>(
    cwd: &'a Path,
    clock: &'a dyn Clock,
    doctor: &'a dyn Fn() -> Result<DoctorText, FeedbackError>,
) -> ReportContext<'a> {
    ctx_with(cwd, clock, doctor, &stub_diagnostics)
}

fn ctx_with<'a>(
    cwd: &'a Path,
    clock: &'a dyn Clock,
    doctor: &'a dyn Fn() -> Result<DoctorText, FeedbackError>,
    diagnostics: &'a dyn Fn(Option<&SessionId>) -> String,
) -> ReportContext<'a> {
    ctx_frames(cwd, clock, doctor, diagnostics, &[])
}

fn ctx_frames<'a>(
    cwd: &'a Path,
    clock: &'a dyn Clock,
    doctor: &'a dyn Fn() -> Result<DoctorText, FeedbackError>,
    diagnostics: &'a dyn Fn(Option<&SessionId>) -> String,
    frames: &'a [contract::feedback::FrameShape],
) -> ReportContext<'a> {
    ReportContext {
        version: VERSION,
        cwd,
        clock,
        doctor,
        diagnostics,
        frames,
    }
}

#[test]
fn the_report_pins_every_section_in_order() {
    assert_eq!(
        build_report(VERSION, PLATFORM, INSTALL, DESCRIPTION, DOCTOR),
        "# Fiber feedback\n\
         \n\
         - Version: fiber 0.3.0 (abc123)\n\
         - Platform: linux/x86_64\n\
         - Install: install.sh\n\
         \n\
         ## What happened\n\
         \n\
         The picker opened empty.\n\
         \n\
         ## Doctor\n\
         \n\
         fiber 0.3.0 (abc123)\n\
         default model: none\n"
    );
}

#[test]
fn the_doctor_output_stays_verbatim() {
    let doctor = "fiber 0.3.0 (abc123)\nnewest error: x, 1s old, usage: No.\n";
    let report = build_report(VERSION, PLATFORM, INSTALL, DESCRIPTION, doctor);
    assert!(
        report
            .ends_with("## Doctor\n\nfiber 0.3.0 (abc123)\nnewest error: x, 1s old, usage: No.\n")
    );
}

#[test]
fn install_is_source_with_a_commit_and_unknown_without() {
    assert_eq!(install_method("0.3.0 (abc123)", false), "source");
    assert_eq!(install_method("0.3.0 (abc123)", true), "install.sh");
    assert_eq!(install_method("0.3.0", false), "unknown");
    assert_eq!(install_method("0.3.0", true), "unknown");
}

#[test]
fn the_title_takes_the_description_first_line_only() {
    assert_eq!(title("first line\nsecond line"), "Feedback: first line");
    assert_eq!(title(""), "Feedback: ");
}

#[test]
fn the_title_keeps_120_chars_and_cuts_121() {
    let at = "a".repeat(110);
    let kept = title(&at);
    assert_eq!(kept.chars().count(), 120);
    assert_eq!(kept, format!("Feedback: {at}"));
    let over = "a".repeat(111);
    let cut = title(&over);
    assert_eq!(cut.chars().count(), 120);
    assert_eq!(cut, format!("Feedback: {}", "a".repeat(110)));
}

#[test]
fn the_title_cut_lands_on_a_character_boundary() {
    let over = "é".repeat(115);
    let cut = title(&over);
    assert_eq!(cut.chars().count(), 120);
    assert_eq!(cut, format!("Feedback: {}", "é".repeat(110)));
}

/// The full issue link for a description of `desc_len` `a`s and a doctor
/// report of `doctor_len` `d`s.
fn full_url(desc_len: usize, doctor_len: usize) -> String {
    let description = "a".repeat(desc_len);
    let doctor = "d".repeat(doctor_len);
    let report = build_report(VERSION, PLATFORM, INSTALL, &description, &doctor);
    let (url, _) = issue_link(&title(&description), &report, &description);
    url
}

/// The overhead every full link carries: the URL, the encoded title
/// prefix and the two description copies beyond their own lengths.
fn overhead() -> usize {
    full_url(0, 0).len()
}

/// The doctor length that lands the full link on exactly `target` chars
/// with a 100-char description.
fn doctor_len_for(target: usize) -> usize {
    target - overhead() - 2 * 100
}

/// Decodes one `%XX` query component.
fn decode(component: &str) -> String {
    let mut bytes = Vec::new();
    let raw = component.as_bytes();
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'%' {
            bytes.push(u8::from_str_radix(&component[i + 1..i + 3], 16).unwrap());
            i += 3;
        } else {
            bytes.push(raw[i]);
            i += 1;
        }
    }
    String::from_utf8(bytes).unwrap()
}

/// The title and body the link carries, decoded.
fn linked(url: &str) -> (String, String) {
    let query = url.split("?title=").nth(1).unwrap();
    let (title, body) = query.split_once("&body=").unwrap();
    (decode(title), decode(body))
}

#[test]
fn the_link_carries_the_full_report_at_6499_and_6500_chars() {
    for target in [6499, 6500] {
        let description = "a".repeat(100);
        let doctor = "d".repeat(doctor_len_for(target));
        let report = build_report(VERSION, PLATFORM, INSTALL, &description, &doctor);
        let (url, attach) = issue_link(&title(&description), &report, &description);
        assert!(!attach, "{target}");
        assert_eq!(url.len(), target, "{target}");
        assert!(url.starts_with("https://github.com/aakshintala/fiber/issues/new?title="));
        let (linked_title, linked_body) = linked(&url);
        assert_eq!(linked_title, title(&description));
        assert_eq!(linked_body, report);
    }
}

#[test]
fn the_normal_report_link_carries_all_sections() {
    // An ordinary report: a short description and a doctor listing of
    // about 1.5 KB raw. Percent-encoding pushes its link past 2000
    // characters, yet the link still carries every section whole and
    // never tells the reader to attach the file.
    let description = "The picker opened empty after I switched models.";
    let doctor: String = (0..28)
        .map(|n| format!("check {n:02}: ok (synthetic detail line, 40 chars)\n"))
        .collect();
    let report = build_report(VERSION, PLATFORM, INSTALL, description, &doctor);
    assert!(
        report.len() > 1400 && report.len() < 1700,
        "{}",
        report.len()
    );
    assert!(super::encode(&report).len() > 2000);
    let (url, attach) = issue_link(&title(description), &report, description);
    assert!(!attach);
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, title(description));
    assert_eq!(linked_body, report);
    assert!(linked_body.contains("## What happened"));
    assert!(linked_body.contains("## Doctor"));
    assert!(!linked_body.contains("attach the report file"));
}

#[test]
fn the_link_falls_back_past_6500_chars_with_the_title_kept() {
    let description = "a".repeat(100);
    let doctor = "d".repeat(doctor_len_for(6501));
    let report = build_report(VERSION, PLATFORM, INSTALL, &description, &doctor);
    // The would-be full link is exactly 6501 chars, so the fallback
    // fires: the body is no longer the report.
    let full = format!(
        "https://github.com/aakshintala/fiber/issues/new?title={}&body={}",
        super::encode(&title(&description)),
        super::encode(&report)
    );
    assert_eq!(full.len(), 6501);
    let (url, attach) = issue_link(&title(&description), &report, &description);
    assert!(attach);
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, title(&description));
    assert_ne!(linked_body, report);
    assert!(linked_body.starts_with(&description));
    assert!(linked_body.contains("attach the report file"));
}

#[test]
fn non_ascii_and_newlines_round_trip_through_the_link() {
    let description = "héllo wörld\nsecond line";
    let report = build_report(VERSION, PLATFORM, INSTALL, description, DOCTOR);
    let (url, attach) = issue_link(&title(description), &report, description);
    assert!(!attach);
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, "Feedback: héllo wörld");
    assert_eq!(linked_body, report);
}

/// The instruction every fallback body and fallback output carries.
const ATTACH: &str = "The full report was too long for a link: attach the report file.";

#[test]
fn the_link_short_fallback_keeps_the_whole_description() {
    // A long report with a short description: the fallback carries the
    // description whole, with no cut marker.
    let description = "a".repeat(100);
    let doctor = "d".repeat(doctor_len_for(6501));
    let report = build_report(VERSION, PLATFORM, INSTALL, &description, &doctor);
    let (url, attach) = issue_link(&title(&description), &report, &description);
    assert!(attach);
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, title(&description));
    assert_eq!(linked_body, format!("{description}\n\n{ATTACH}"));
}

#[test]
fn the_link_8k_description_falls_back_capped_with_attach() {
    // RULING-4976-1: an 8 KiB description gives a link of at most 6500
    // characters, and the body still carries the attach instruction.
    let description = "a".repeat(8192);
    let report = build_report(VERSION, PLATFORM, INSTALL, &description, DOCTOR);
    let (url, attach) = issue_link(&title(&description), &report, &description);
    assert!(attach);
    // The cut fills the room: the link sits at the cap, not far under it.
    assert!(url.len() <= 6500 && url.len() > 6400, "{}", url.len());
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, title(&description));
    let clipped = linked_body
        .strip_suffix(&format!("\n\n{ATTACH}"))
        .unwrap_or_else(|| panic!("attach sentence: {linked_body}"));
    assert!(clipped.ends_with("…"), "{clipped}");
    assert!(clipped.len() < description.len(), "{clipped}");
}

#[test]
fn the_link_clips_on_a_character_boundary_with_ellipsis() {
    // A description over the cap with multi-byte text at the cut: the
    // link stays capped, decodes to valid text, and ends the kept
    // description with `…` while the title and attach sentence stay whole.
    let description = format!("{}tail", "é".repeat(3000));
    let report = build_report(VERSION, PLATFORM, INSTALL, &description, DOCTOR);
    let expected_title = title(&description);
    let (url, attach) = issue_link(&expected_title, &report, &description);
    assert!(attach);
    assert!(url.len() <= 6500, "{}", url.len());
    // Decoding unwraps the UTF-8, so a split character or `%XX`
    // escape fails the test instead of passing silently.
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, expected_title);
    let clipped = linked_body
        .strip_suffix(&format!("\n\n{ATTACH}"))
        .unwrap_or_else(|| panic!("attach sentence: {linked_body}"));
    assert!(clipped.ends_with("…"), "{clipped}");
    assert!(linked_body.contains(ATTACH));
}

#[test]
fn the_link_clip_keeps_an_exact_fit_before_the_marker() {
    // `clip_description`'s boundary: a character fitting exactly
    // (`used + width + marker_len == budget`) is kept before the marker,
    // and a following character one byte over budget is dropped.
    let kept = super::clip_description(&"a".repeat(20), 10);
    assert!(kept.ends_with('…'));
    assert_eq!(kept, "a…");
    let kept = super::clip_description(&"aé".repeat(10), 10);
    assert!(kept.ends_with('…'));
    assert_eq!(kept, "a…");
}

#[test]
fn the_link_four_byte_title_and_empty_description_still_fit() {
    // A 120-character title of four-byte characters with an empty
    // description: the fallback still carries the whole title and the
    // whole attach sentence within the cap.
    let title = title(&"𐀀".repeat(300));
    assert_eq!(title.chars().count(), 120);
    let report = build_report(VERSION, PLATFORM, INSTALL, "", &"d".repeat(9000));
    let (url, attach) = issue_link(&title, &report, "");
    assert!(attach);
    assert!(url.len() <= 6500, "{}", url.len());
    let (linked_title, linked_body) = linked(&url);
    assert_eq!(linked_title, title);
    assert_eq!(linked_body, format!("\n\n{ATTACH}"));
}

#[test]
fn the_link_write_reports_fallback_through_attach() {
    let root = fakes::TempDir::new("fiber-feedback-attach");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let short = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    assert!(!short.attach);
    let long = write(
        &"a".repeat(8192),
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    assert!(long.attach);
}

#[test]
fn write_writes_the_report_once_and_returns_its_path_and_link() {
    let root = fakes::TempDir::new("fiber-feedback-write");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let done = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    let expected = root
        .path()
        .join(format!("fiber-feedback-{}.md", wall_ms(clock.wall())));
    assert_eq!(done.path, expected);
    assert_eq!(
        fs::read_to_string(&expected).unwrap(),
        format!(
            "{}\n{DIAGNOSTICS}{EMPTY_SHAPES}",
            build_report(
                VERSION,
                &super::platform(),
                install_method(VERSION, false),
                DESCRIPTION,
                DOCTOR
            )
        )
    );
    assert!(
        done.link
            .starts_with("https://github.com/aakshintala/fiber/issues/new?title=")
    );
    let (_, linked_body) = linked(&done.link);
    assert!(linked_body.contains(DESCRIPTION));
}

#[test]
fn write_bumps_the_name_when_the_millisecond_collides() {
    let root = fakes::TempDir::new("fiber-feedback-collision");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let stamp = wall_ms(clock.wall());
    fs::write(
        root.path().join(format!("fiber-feedback-{stamp}.md")),
        "old",
    )
    .unwrap();
    let second = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    assert_eq!(
        second.path,
        root.path().join(format!("fiber-feedback-{stamp}-2.md"))
    );
    let third = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    assert_eq!(
        third.path,
        root.path().join(format!("fiber-feedback-{stamp}-3.md"))
    );
    assert_eq!(
        fs::read_to_string(root.path().join(format!("fiber-feedback-{stamp}.md"))).unwrap(),
        "old"
    );
}

#[test]
fn write_into_a_file_leaves_no_report_behind() {
    let root = fakes::TempDir::new("fiber-feedback-unwritable");
    let not_a_dir = root.path().join("file");
    fs::write(&not_a_dir, "x").unwrap();
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let error = write(DESCRIPTION, None, &ctx(&not_a_dir, clock.as_ref(), &doctor)).unwrap_err();
    assert!(matches!(error, FeedbackError::Write { .. }));
    assert_eq!(
        fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect::<Vec<_>>(),
        [std::ffi::OsString::from("file")]
    );
}

#[test]
fn an_empty_description_is_a_usage_error() {
    for description in ["", "   ", "\n  \n"] {
        let root = fakes::TempDir::new("fiber-feedback-empty");
        let clock = FakeClock::new();
        let doctor = || Ok(same(DOCTOR.to_owned()));
        let error = write(
            description,
            None,
            &ctx(root.path(), clock.as_ref(), &doctor),
        )
        .unwrap_err();
        assert_eq!(
            error.to_string(),
            "No description. Run `fiber feedback \"<description>\"` or `fiber feedback < <file>`."
        );
        assert!(fs::read_dir(root.path()).unwrap().next().is_none());
    }
}

#[test]
fn a_doctor_failure_writes_nothing() {
    let root = fakes::TempDir::new("fiber-feedback-doctor-fails");
    let clock = FakeClock::new();
    let doctor = || Err(FeedbackError::Doctor("closed stdout".to_owned()));
    let error = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap_err();
    assert_eq!(
        error.to_string(),
        "could not capture the `fiber doctor` output: closed stdout"
    );
    assert!(fs::read_dir(root.path()).unwrap().next().is_none());
}

#[test]
fn platform_names_the_os_and_arch() {
    assert_eq!(
        super::platform(),
        format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
    );
}

/// `has_userinfo` for the capture test: what a `@` in the URL means.
struct Remote;

impl contract::McpRemote for Remote {
    fn has_userinfo(&self, url: &str) -> bool {
        url.contains('@')
    }

    fn token_key(&self, _url: &str) -> Result<String, contract::shapes::Failure> {
        unreachable!("feedback capture reads no MCP token")
    }

    fn login(
        &self,
        _files: &dyn contract::mcp_tokens::TokenFiles,
        _url: &str,
        _present: &dyn Fn(&str),
        _clock: &dyn contract::clock::Clock,
        _debug: Option<std::sync::Arc<dyn contract::diag::DebugLog>>,
    ) -> Result<(), contract::shapes::Failure> {
        unreachable!("feedback capture logs in to no MCP server")
    }
}

#[test]
fn capture_returns_the_printed_report_with_whether_a_session_can_start() {
    let root = fakes::TempDir::new("fiber-feedback-capture");
    let home = root.path().join("home");
    let workspace = root.path().join("workspace");
    ::support::private_fs::create_private_dir(&home).unwrap();
    fs::create_dir_all(&workspace).unwrap();
    let clock = FakeClock::new();
    let report =
        super::super::doctor::capture(&home, &workspace, VERSION, clock.as_ref(), &Remote).unwrap();
    assert_eq!(report.full.lines().next(), Some("✗ A session can't start."));
    assert!(report.full.contains("hub: not running"));
}

#[test]
fn the_file_ends_with_diagnostics_and_the_link_never_carries_them() {
    let root = fakes::TempDir::new("fiber-feedback-link");
    let clock = FakeClock::new();
    let doctor = || {
        Ok(DoctorText {
            full: "credential work-acme\n".to_owned(),
            public: "credential <label>\n".to_owned(),
        })
    };
    let done = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    let saved = fs::read_to_string(&done.path).unwrap();
    assert!(saved.contains("credential work-acme\n"), "{saved}");
    let (_, body) = linked(&done.link);
    assert!(body.contains("credential <label>"), "{body}");
    assert!(!body.contains("work-acme"), "{body}");
    assert!(saved.contains(&format!("\n{DIAGNOSTICS}")), "{saved}");
    assert!(saved.ends_with(EMPTY_SHAPES), "{saved}");
    let (_, body) = linked(&done.link);
    assert!(!body.contains("stub diagnostics"), "{body}");
    assert!(!body.contains("## Diagnostics"), "{body}");

    // A report too long for the link falls back to the description, and
    // that form carries no diagnostics either.
    let long = || Ok(same("d".repeat(9000)));
    let done = write(DESCRIPTION, None, &ctx(root.path(), clock.as_ref(), &long)).unwrap();
    let (_, body) = linked(&done.link);
    assert!(body.contains("attach the report file"), "{body}");
    assert!(!body.contains("stub diagnostics"), "{body}");
    assert!(
        fs::read_to_string(&done.path)
            .unwrap()
            .contains("stub diagnostics")
    );
}

#[test]
fn write_hands_the_capturer_the_selected_session() {
    let root = fakes::TempDir::new("fiber-feedback-session");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let seen = std::cell::RefCell::new(Vec::new());
    let capture = |session: Option<&SessionId>| {
        seen.borrow_mut().push(session.cloned());
        DIAGNOSTICS.to_owned()
    };
    let context = ctx_with(root.path(), clock.as_ref(), &doctor, &capture);
    write(
        DESCRIPTION,
        Some(&SessionId::parse(SESSION).expect("valid session ID")),
        &context,
    )
    .unwrap();
    write(DESCRIPTION, None, &context).unwrap();
    assert_eq!(
        *seen.borrow(),
        [
            Some(SessionId::parse(SESSION).expect("valid session ID")),
            None
        ]
    );
}

const SESSION: &str = "s_0123456789abcdef";
const OTHER: &str = "s_fedcba9876543210";
const DAY_MS: u64 = 24 * 60 * 60 * 1000;

/// Hub, session and crash files the report reads, for a clock at
/// [`now`].
struct Home(fakes::TempDir);

fn now() -> u64 {
    wall_ms(FakeClock::new().wall())
}

impl Home {
    fn new() -> Self {
        Self(fakes::TempDir::new("fiber-feedback-diagnostics"))
    }

    /// Writes `lines` to `relative` under the home, one per line.
    fn put(&self, relative: &str, lines: &[String]) {
        let path = self.0.path().join(relative);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, lines.join("\n") + "\n").unwrap();
    }

    fn report(&self, session: Option<&str>) -> String {
        let session = session.map(|id| SessionId::parse(id).expect("valid session ID"));
        diagnostics(self.0.path(), FakeClock::new().as_ref(), session.as_ref())
    }

    fn session(&self, stored_in: &Path, workspace: &Path, id: &str, ts: u64, parent: Option<&str>) {
        let project = worktree::project(stored_in);
        let dir = log::sessions_dir(self.0.path(), &project).join(id);
        fs::create_dir_all(&dir).unwrap();
        let mut payload = serde_json::json!({
            "workspace": workspace,
            "variables": {"path": "", "names": [], "source": "inherited"}
        });
        if let Some(parent) = parent {
            payload["parent"] = serde_json::json!({
                "session_id": parent,
                "delegate_id": "j_1"
            });
        }
        let started = serde_json::json!({
            "kind": "session_started",
            "session_id": id,
            "ts": ts,
            "schema_version": 1,
            "seq": 0,
            "payload": payload
        });
        fs::write(dir.join("events.jsonl"), format!("{started}\n")).unwrap();
    }
}

#[test]
fn select_session_accepts_an_explicit_non_delegate_id() {
    let home = Home::new();
    let workspace = home.0.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    home.session(&workspace, &workspace, SESSION, 1, None);

    assert_eq!(
        select_session(
            home.0.path(),
            &workspace,
            Some(SessionId::parse(SESSION).expect("valid session ID"))
        )
        .unwrap(),
        Some(SessionId::parse(SESSION).expect("valid session ID"))
    );
}

#[test]
fn select_session_rejects_an_explicit_delegate_id() {
    let home = Home::new();
    let workspace = home.0.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    home.session(&workspace, &workspace, SESSION, 1, Some(OTHER));

    let error = select_session(
        home.0.path(),
        &workspace,
        Some(SessionId::parse(SESSION).expect("valid session ID")),
    )
    .unwrap_err();
    assert_eq!(error.code, ErrorCode::SessionNotFound);
}

#[test]
fn select_session_finds_a_session_after_legacy_directory_migration() {
    let home = Home::new();
    let workspace = home.0.path().join("workspace");
    fs::create_dir_all(&workspace).unwrap();
    let identity = fs::canonicalize(&workspace).unwrap();
    let legacy = support::project_key::legacy_project_slug(&identity);
    let dir = log::session_dir(
        home.0.path(),
        &legacy,
        &SessionId::parse(SESSION).expect("valid session ID"),
    );
    fs::create_dir_all(&dir).unwrap();
    let started = serde_json::json!({
        "kind": "session_started", "session_id": SESSION, "seq": 0, "ts": 1,
        "schema_version": 1,
        "payload": {"workspace": identity, "variables": {"path": "", "names": [], "source": "inherited"}}
    });
    fs::write(dir.join("events.jsonl"), format!("{started}\n")).unwrap();
    let source = dir.parent().unwrap().parent().unwrap();
    let target = home
        .0
        .path()
        .join("projects")
        .join(config::ProjectKey::for_project(&identity).as_str());
    fs::write(source.join("legacy-key"), legacy.as_bytes()).unwrap();
    fs::rename(source, target).unwrap();

    assert_eq!(
        select_session(
            home.0.path(),
            &workspace,
            Some(SessionId::parse(SESSION).expect("valid session ID"))
        )
        .unwrap(),
        Some(SessionId::parse(SESSION).expect("valid session ID"))
    );
}

#[test]
fn select_session_without_an_id_uses_the_newest_session_in_the_workspace_project() {
    let home = Home::new();
    let workspace = home.0.path().join("workspace");
    let other_workspace = home.0.path().join("elsewhere");
    fs::create_dir_all(&workspace).unwrap();
    fs::create_dir_all(&other_workspace).unwrap();
    home.session(&workspace, &workspace, SESSION, 1, None);
    // A session directory in this project's store can still record a different
    // workspace; selection must not use its later timestamp.
    home.session(&workspace, &other_workspace, OTHER, 2, None);

    assert_eq!(
        select_session(home.0.path(), &workspace, None).unwrap(),
        Some(SessionId::parse(SESSION).expect("valid session ID"))
    );
}

/// One recorded line of `process`; its message is `tag`, so a test can
/// tell lines apart.
fn line(ts: u64, level: &str, process: &str, session: Option<&str>, tag: &str) -> String {
    let mut fields = serde_json::json!({
        "ts": ts, "level": level, "process": process, "code": "some_code", "message": tag,
    });
    if let Some(session) = session {
        fields["session_id"] = session.into();
    }
    fields.to_string()
}

fn hub(ts: u64, session: Option<&str>, tag: &str) -> String {
    line(ts, "info", "hub", session, tag)
}

/// The messages of the lines under `### title`, in the order printed.
fn messages(report: &str, title: &str) -> Vec<String> {
    let body = report
        .split(&format!("### {title}\n\n"))
        .nth(1)
        .unwrap_or_else(|| panic!("no `{title}` section: {report}"));
    let body = body.split("\n### ").next().unwrap();
    body.lines()
        .filter(|text| text.starts_with('{'))
        .map(|text| {
            let value: serde_json::Value = serde_json::from_str(text).unwrap();
            value["message"].as_str().unwrap().to_owned()
        })
        .collect()
}

#[test]
fn a_session_report_names_the_session_and_how_to_export_it_privately() {
    let home = Home::new();
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[line(5, "info", "session", Some(SESSION), "kept")],
    );
    let report = home.report(Some(SESSION));
    assert!(report.starts_with("## Diagnostics\n\n"), "{report}");
    assert!(
        report.contains(&format!("Session: {SESSION}\n")),
        "{report}"
    );
    assert!(
        report.contains(&format!("`fiber sessions export {SESSION}`")),
        "{report}"
    );
    assert!(report.contains("privately"), "{report}");
    assert!(!report.contains("no diagnostic lines"), "{report}");
    assert_eq!(messages(&report, "Session log lines"), ["kept"]);
}

#[test]
fn a_session_with_no_local_lines_says_so_and_keeps_the_hub_lines() {
    let home = Home::new();
    home.put("logs/hub.log", &[hub(now(), None, "hub-line")]);
    let report = home.report(Some(SESSION));
    assert!(
        report.contains(&format!(
            "This machine has no diagnostic lines for session {SESSION}.\n"
        )),
        "{report}"
    );
    assert!(
        report.contains(&format!("Session: {SESSION}\n")),
        "{report}"
    );
    assert_eq!(messages(&report, "Hub log lines"), ["hub-line"]);
    assert!(messages(&report, "Session log lines").is_empty());
    // A session whose only lines are left out has none to report either.
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[line(5, "info", "session", Some(SESSION), "x").replace("some_code", "extension_log")],
    );
    assert!(home.report(Some(SESSION)).contains("no diagnostic lines"));
}

#[test]
fn without_a_session_the_report_holds_hub_lines_only() {
    let home = Home::new();
    home.put("logs/hub.log", &[hub(now(), None, "hub-line")]);
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[line(5, "info", "session", Some(SESSION), "session-line")],
    );
    home.put(
        &format!("crashes/{SESSION}-5.txt"),
        &["thread 'main' panicked at src/x.rs:1:1:".to_owned()],
    );
    let report = home.report(None);
    assert!(!report.contains("Session:"), "{report}");
    assert!(!report.contains("session-line"), "{report}");
    assert!(!report.contains("Crash reports"), "{report}");
    assert!(!report.contains("fiber sessions export"), "{report}");
    assert_eq!(messages(&report, "Hub log lines"), ["hub-line"]);
}

#[test]
fn nothing_to_report_prints_none_for_each_section() {
    let home = Home::new();
    let report = home.report(Some(SESSION));
    assert_eq!(report.matches("None.\n").count(), 3, "{report}");
}

#[test]
fn a_session_line_needs_every_documented_field_and_the_selected_id() {
    let home = Home::new();
    let good = line(10, "info", "session", Some(SESSION), "good");
    let extension = good.replace("some_code", "extension_log");
    let wrong_level = line(10, "fatal", "session", Some(SESSION), "level");
    let wrong_process = line(10, "info", "ask", Some(SESSION), "process");
    let other = line(10, "info", "session", Some(OTHER), "other");
    let no_id = line(10, "info", "session", None, "no-id");
    let float_ts = r#"{"ts":10.5,"level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c","message":"float"}"#;
    let text_ts = r#"{"ts":"10","level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c","message":"text"}"#;
    let negative_ts = r#"{"ts":-1,"level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c","message":"negative"}"#;
    let no_ts = r#"{"level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c","message":"no-ts"}"#;
    let no_level = r#"{"ts":10,"process":"session","session_id":"s_0123456789abcdef","code":"c","message":"no-level"}"#;
    let no_process = r#"{"ts":10,"level":"info","session_id":"s_0123456789abcdef","code":"c","message":"no-process"}"#;
    let no_code = r#"{"ts":10,"level":"info","process":"session","session_id":"s_0123456789abcdef","message":"no-code"}"#;
    let numeric_code = r#"{"ts":10,"level":"info","process":"session","session_id":"s_0123456789abcdef","code":7,"message":"numeric-code"}"#;
    let no_message = r#"{"ts":10,"level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c"}"#;
    let numeric_message = r#"{"ts":10,"level":"info","process":"session","session_id":"s_0123456789abcdef","code":"c","message":7}"#;
    let numeric_id = r#"{"ts":10,"level":"info","process":"session","session_id":7,"code":"c","message":"numeric-id"}"#;
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[
            good,
            extension,
            wrong_level,
            wrong_process,
            other,
            no_id,
            float_ts.to_owned(),
            text_ts.to_owned(),
            negative_ts.to_owned(),
            no_ts.to_owned(),
            no_level.to_owned(),
            no_process.to_owned(),
            no_code.to_owned(),
            numeric_code.to_owned(),
            no_message.to_owned(),
            numeric_message.to_owned(),
            numeric_id.to_owned(),
            "not json".to_owned(),
            "[1,2]".to_owned(),
            String::new(),
        ],
    );
    let report = home.report(Some(SESSION));
    assert_eq!(messages(&report, "Session log lines"), ["good"]);
}

#[test]
fn a_debug_lines_data_must_be_an_object() {
    let home = Home::new();
    let with_data = |data: &str, tag: &str| {
        format!(
            r#"{{"ts":10,"level":"debug","process":"session","session_id":"{SESSION}","code":"c","message":"{tag}","data":{data}}}"#
        )
    };
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[
            with_data(r#"{"op":"x","ms":3}"#, "object"),
            with_data("{}", "empty-object"),
            with_data(r#""text""#, "string"),
            with_data("[1,2]", "array"),
            with_data("null", "null"),
            with_data("7", "number"),
            line(10, "debug", "session", Some(SESSION), "missing-data"),
        ],
    );
    assert_eq!(
        messages(&home.report(Some(SESSION)), "Session log lines"),
        ["object", "empty-object"]
    );
}

#[test]
fn a_line_torn_mid_character_leaves_the_lines_around_it() {
    let home = Home::new();
    let path = home.0.path().join(format!("logs/session-{SESSION}.log"));
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let mut bytes = line(1, "info", "session", Some(SESSION), "before").into_bytes();
    bytes.extend_from_slice(b"\n\xE2\x82\n");
    bytes.extend_from_slice(line(2, "info", "session", Some(SESSION), "after").as_bytes());
    bytes.push(b'\n');
    fs::write(path, bytes).unwrap();
    assert_eq!(
        messages(&home.report(Some(SESSION)), "Session log lines"),
        ["before", "after"]
    );
}

#[test]
fn every_level_the_docs_name_is_reported() {
    let home = Home::new();
    let lines = [
        line(0, "error", "tui", Some(SESSION), "error"),
        line(1, "warn", "tui", Some(SESSION), "warn"),
        line(2, "info", "tui", Some(SESSION), "info"),
        serde_json::json!({
            "ts": 3,
            "level": "debug",
            "process": "tui",
            "session_id": SESSION,
            "code": "some_code",
            "message": "debug",
            "data": {}
        })
        .to_string(),
    ];
    home.put(&format!("logs/tui-{SESSION}.log"), &lines);
    assert_eq!(
        messages(&home.report(Some(SESSION)), "Session log lines"),
        ["error", "warn", "info", "debug"]
    );
}

#[test]
fn session_lines_merge_by_time_and_break_ties_by_file_then_line() {
    let home = Home::new();
    home.put(
        &format!("logs/tui-{SESSION}.log"),
        &[
            line(5, "info", "tui", Some(SESSION), "tui-5"),
            line(5, "info", "tui", Some(SESSION), "tui-5b"),
        ],
    );
    home.put(
        &format!("logs/ask-{SESSION}.log"),
        &[line(5, "info", "ask", Some(SESSION), "ask-5")],
    );
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[
            line(9, "info", "session", Some(SESSION), "session-9"),
            line(5, "info", "session", Some(SESSION), "session-5"),
            line(1, "info", "session", Some(SESSION), "session-1"),
        ],
    );
    assert_eq!(
        messages(&home.report(Some(SESSION)), "Session log lines"),
        [
            "session-1",
            "session-5",
            "ask-5",
            "tui-5",
            "tui-5b",
            "session-9"
        ]
    );
}

/// `count` info lines in the session file at `1..=count`.
fn numbered(count: u64) -> Vec<String> {
    (1..=count)
        .map(|at| line(at, "info", "session", Some(SESSION), &at.to_string()))
        .collect()
}

#[test]
fn the_session_cap_holds_2000_lines_and_counts_the_rest() {
    for (count, left_out) in [(1999_u64, 0_u64), (2000, 0), (2001, 1)] {
        let home = Home::new();
        home.put(&format!("logs/session-{SESSION}.log"), &numbered(count));
        let report = home.report(Some(SESSION));
        let kept = messages(&report, "Session log lines");
        assert_eq!(kept.len() as u64, count - left_out, "{count}");
        assert_eq!(kept.last().unwrap(), &count.to_string());
        assert_eq!(kept[0], (left_out + 1).to_string(), "{count}");
        if left_out == 0 {
            assert!(!report.contains("earlier lines left out"), "{count}");
        } else {
            assert!(
                report.contains(&format!("{left_out} earlier lines left out\n")),
                "{report}"
            );
        }
    }
}

#[test]
fn the_session_cap_keeps_every_error_and_warning_before_newer_lines() {
    let home = Home::new();
    let mut lines = vec![
        line(1, "error", "session", Some(SESSION), "old-error"),
        line(2, "warn", "session", Some(SESSION), "old-warn"),
    ];
    lines.extend((100..2100).map(|at| line(at, "info", "session", Some(SESSION), &at.to_string())));
    home.put(&format!("logs/session-{SESSION}.log"), &lines);
    let report = home.report(Some(SESSION));
    let kept = messages(&report, "Session log lines");
    assert_eq!(kept.len(), 2000);
    assert_eq!(&kept[..3], ["old-error", "old-warn", "102"]);
    assert_eq!(kept.last().unwrap(), "2099");
    assert!(report.contains("2 earlier lines left out\n"), "{report}");
}

#[test]
fn errors_and_warnings_over_the_cap_keep_their_newest_2000() {
    let home = Home::new();
    let mut lines: Vec<String> = (1..=2001)
        .map(|at| {
            let level = if at % 2 == 0 { "error" } else { "warn" };
            line(at, level, "session", Some(SESSION), &at.to_string())
        })
        .collect();
    lines.extend((5000..5005).map(|at| line(at, "info", "session", Some(SESSION), "newer-info")));
    home.put(&format!("logs/session-{SESSION}.log"), &lines);
    let report = home.report(Some(SESSION));
    let kept = messages(&report, "Session log lines");
    assert_eq!(kept.len(), 2000);
    assert_eq!(kept[0], "2");
    assert_eq!(kept.last().unwrap(), "2001");
    assert!(!kept.contains(&"newer-info".to_owned()));
    assert!(report.contains("6 earlier lines left out\n"), "{report}");
}

#[test]
fn the_session_cap_breaks_a_tie_at_the_edge_by_file_order() {
    let home = Home::new();
    let same = |process: &str, tag: &str| line(7, "info", process, Some(SESSION), tag);
    home.put(
        &format!("logs/session-{SESSION}.log"),
        &[same("session", "first")],
    );
    home.put(
        &format!("logs/ask-{SESSION}.log"),
        &(0..1000)
            .map(|_| same("ask", "ask"))
            .collect::<Vec<String>>(),
    );
    home.put(
        &format!("logs/tui-{SESSION}.log"),
        &(0..1000)
            .map(|_| same("tui", "tui"))
            .collect::<Vec<String>>(),
    );
    let report = home.report(Some(SESSION));
    let kept = messages(&report, "Session log lines");
    assert_eq!(kept.len(), 2000);
    assert!(!kept.contains(&"first".to_owned()));
    assert!(report.contains("1 earlier lines left out\n"), "{report}");
}

#[test]
fn the_omission_count_ignores_lines_that_were_never_reportable() {
    let home = Home::new();
    let mut lines = numbered(2001);
    lines.extend((0..50).map(|_| "garbage".to_owned()));
    lines.extend((0..50).map(|at| {
        line(at, "info", "session", Some(SESSION), "x").replace("some_code", "extension_log")
    }));
    home.put(&format!("logs/session-{SESSION}.log"), &lines);
    let report = home.report(Some(SESSION));
    assert!(report.contains("1 earlier lines left out\n"), "{report}");
}

#[test]
fn the_hub_window_is_inclusive_at_a_day_old_and_ends_at_now() {
    let home = Home::new();
    let now = now();
    home.put(
        "logs/hub.log",
        &[
            hub(now - DAY_MS - 1, None, "too-old"),
            hub(now - DAY_MS, None, "a-day-old"),
            hub(now, None, "now"),
            hub(now + 1, None, "future"),
        ],
    );
    assert_eq!(
        messages(&home.report(None), "Hub log lines"),
        ["a-day-old", "now"]
    );
}

#[test]
fn a_hub_line_naming_the_session_skips_the_age_window_but_not_the_clock() {
    let home = Home::new();
    let now = now();
    home.put(
        "logs/hub.log",
        &[
            hub(1, Some(SESSION), "ancient-selected"),
            hub(now, Some(SESSION), "now-selected"),
            hub(now + 1, Some(SESSION), "future-selected"),
            hub(now, Some(OTHER), "other-session"),
            hub(1, None, "ancient-hub"),
            hub(now, None, "now-hub"),
        ],
    );
    assert_eq!(
        messages(&home.report(Some(SESSION)), "Hub log lines"),
        ["ancient-selected", "now-selected", "now-hub"]
    );
    // With no session selected, a line naming one is another session's.
    assert_eq!(messages(&home.report(None), "Hub log lines"), ["now-hub"]);
}

#[test]
fn a_hub_line_needs_every_documented_field() {
    let home = Home::new();
    let now = now();
    let good = hub(now, None, "good");
    home.put(
        "logs/hub.log",
        &[
            good.clone(),
            line(now, "info", "session", None, "wrong-process"),
            good.replace("some_code", "extension_log"),
            format!(
                r#"{{"ts":{now}.5,"level":"info","process":"hub","code":"c","message":"float"}}"#
            ),
            r#"{"level":"info","process":"hub","code":"c","message":"no-ts"}"#.to_owned(),
            "{torn".to_owned(),
        ],
    );
    assert_eq!(messages(&home.report(None), "Hub log lines"), ["good"]);
}

#[test]
fn the_hub_stream_reads_the_rotated_file_first_and_breaks_ties_in_stream_order() {
    let home = Home::new();
    let now = now();
    home.put(
        "logs/hub.log.1",
        &[
            hub(now - 10, None, "rotated-a"),
            hub(now - 5, None, "rotated-b"),
        ],
    );
    home.put(
        "logs/hub.log",
        &[
            hub(now - 5, None, "current-a"),
            hub(now - 20, None, "current-old"),
        ],
    );
    assert_eq!(
        messages(&home.report(None), "Hub log lines"),
        ["current-old", "rotated-a", "rotated-b", "current-a"]
    );
}

#[test]
fn the_hub_cap_holds_500_lines_and_drops_the_oldest_whatever_their_level() {
    for (count, kept) in [(499_u64, 499_usize), (500, 500), (501, 500)] {
        let home = Home::new();
        let now = now();
        let mut lines = vec![line(now - count, "error", "hub", None, "oldest-error")];
        lines.extend((1..count).map(|at| hub(now - count + at, None, &at.to_string())));
        home.put("logs/hub.log", &lines);
        let report = home.report(None);
        let found = messages(&report, "Hub log lines");
        assert_eq!(found.len(), kept, "{count}");
        assert_eq!(
            found.contains(&"oldest-error".to_owned()),
            count <= 500,
            "{count}"
        );
        assert_eq!(found.last().unwrap(), &(count - 1).to_string());
        assert!(!report.contains("earlier lines left out"), "{count}");
    }
}

#[test]
fn the_hub_cap_breaks_a_tie_at_the_edge_by_stream_order() {
    let home = Home::new();
    let now = now();
    home.put("logs/hub.log.1", &[hub(now, None, "rotated")]);
    home.put(
        "logs/hub.log",
        &(0..500)
            .map(|_| hub(now, None, "current"))
            .collect::<Vec<String>>(),
    );
    let found = messages(&home.report(None), "Hub log lines");
    assert_eq!(found.len(), 500);
    assert!(!found.contains(&"rotated".to_owned()));
}

#[test]
fn a_crash_report_keeps_the_thread_line_and_the_backtrace_only() {
    let report = "thread 'worker' panicked at crates/x/src/y.rs:3:9:\n\
                  the secret prompt\nover two lines\n\
                  stack backtrace:\n   0: fiber::main\n   1: std::rt\n";
    assert_eq!(
        crash_details(report),
        "thread 'worker' panicked at crates/x/src/y.rs:3:9:\n   0: fiber::main\n   1: std::rt"
    );
}

#[test]
fn a_panic_message_holding_the_marker_never_leaks_past_the_last_one() {
    let report = "thread 'main' panicked at a.rs:1:1:\n\
                  hunter2\nstack backtrace:\nmore hunter2\n\
                  stack backtrace:\n   0: real\n";
    let kept = crash_details(report);
    assert_eq!(kept, "thread 'main' panicked at a.rs:1:1:\n   0: real");
    assert!(!kept.contains("hunter2"));
}

#[test]
fn a_crash_report_with_no_marker_keeps_its_first_line_only() {
    assert_eq!(
        crash_details("thread 'main' panicked at a.rs:1:1:\nhunter2\nno marker here\n"),
        "thread 'main' panicked at a.rs:1:1:"
    );
    assert_eq!(crash_details(""), "");
}

#[test]
fn every_crash_report_of_the_session_is_listed_oldest_first_with_no_cap() {
    let home = Home::new();
    let crash = |tag: &str| {
        vec![
            "thread 'main' panicked at a.rs:1:1:".to_owned(),
            "hunter2".to_owned(),
            "stack backtrace:".to_owned(),
            format!("   0: {tag}"),
        ]
    };
    home.put(&format!("crashes/{SESSION}-100.txt"), &crash("hundred"));
    home.put(&format!("crashes/{SESSION}-20.txt"), &crash("twenty"));
    for at in 200..260 {
        home.put(&format!("crashes/{SESSION}-{at}.txt"), &crash("many"));
    }
    home.put(&format!("crashes/{OTHER}-1.txt"), &crash("other"));
    home.put("crashes/4242-1.txt", &crash("pid"));
    home.put(&format!("crashes/{SESSION}-x.txt"), &crash("not-ms"));
    home.put(&format!("crashes/{SESSION}-1.log"), &crash("not-txt"));
    home.put(&format!("crashes/{SESSION}1-1.txt"), &crash("longer-id"));
    let report = home.report(Some(SESSION));
    let section = report.split("### Crash reports\n\n").nth(1).unwrap();
    let section = section.split("\n### ").next().unwrap();
    assert!(
        section.starts_with(&format!(
            "```\n{SESSION}-20.txt\nthread 'main' panicked at a.rs:1:1:\n   0: twenty\n```\n\n```\n{SESSION}-100.txt\n"
        )),
        "{section}"
    );
    assert_eq!(section.matches("0: many").count(), 60, "{section}");
    for left_out in ["hunter2", "other", "pid", "not-ms", "not-txt", "longer-id"] {
        assert!(!report.contains(left_out), "{left_out}: {report}");
    }
}

// The frame-shapes section: shapes, never glyphs, in Diagnostics only.

use contract::feedback::{FrameShape, ShapeCell, ShapeColor, ShapeKind, ShapeRow, StyleValue};

/// The shapes section for an empty ring.
const EMPTY_SHAPES: &str = "### Frame shapes\n\nNo frames captured on this machine.\n\n";

/// A style with every channel reset: the palette's base entry.
fn base_style() -> StyleValue {
    StyleValue {
        fg: ShapeColor::Reset,
        bg: ShapeColor::Reset,
        ul: ShapeColor::Reset,
        mods: 0,
    }
}

/// A row of `cells`, in column order.
fn row(cells: Vec<ShapeCell>) -> ShapeRow {
    ShapeRow::new(cells)
}

/// Eight cells of one kind, for a width-8 frame.
fn blanks(count: usize) -> Vec<ShapeCell> {
    (0..count)
        .map(|_| ShapeCell::new(ShapeKind::Blank, false, 0))
        .collect()
}

/// A 2-frame snapshot: the first frame's lead cell in red, the second
/// frame's wide lead in blue. The wide lead stands in for a `\u{1f511}`-width
/// cell: its glyph never reaches the section, only its width class.
fn two_frames() -> Vec<FrameShape> {
    let red = StyleValue {
        fg: ShapeColor::Red,
        ..base_style()
    };
    let blue = StyleValue {
        fg: ShapeColor::Blue,
        ..base_style()
    };
    let mut first_row = vec![
        ShapeCell::new(ShapeKind::Content, false, 1),
        ShapeCell::new(ShapeKind::Continuation, false, 1),
    ];
    first_row.extend(blanks(6));
    let mut second_row = vec![
        ShapeCell::new(ShapeKind::Content, true, 1),
        ShapeCell::new(ShapeKind::Continuation, false, 1),
    ];
    second_row.extend(blanks(6));
    let mut third_row = vec![
        ShapeCell::new(ShapeKind::Blank, true, 0),
        ShapeCell::new(ShapeKind::Exempt, false, 0),
    ];
    third_row.extend(blanks(6));
    vec![
        FrameShape {
            width: 8,
            height: 2,
            top: None,
            has_new: false,
            palette: vec![base_style(), red],
            rows: vec![row(first_row), row(blanks(8))],
        },
        FrameShape {
            width: 8,
            height: 3,
            top: Some(12),
            has_new: true,
            palette: vec![base_style(), blue],
            rows: vec![row(second_row), row(third_row), row(blanks(8))],
        },
    ]
}

/// One wire colour name back to its colour.
fn parse_color(name: &str) -> Option<ShapeColor> {
    match name {
        "reset" => Some(ShapeColor::Reset),
        "black" => Some(ShapeColor::Black),
        "red" => Some(ShapeColor::Red),
        "green" => Some(ShapeColor::Green),
        "yellow" => Some(ShapeColor::Yellow),
        "blue" => Some(ShapeColor::Blue),
        "magenta" => Some(ShapeColor::Magenta),
        "cyan" => Some(ShapeColor::Cyan),
        "gray" => Some(ShapeColor::Gray),
        "darkgray" => Some(ShapeColor::DarkGray),
        "lightred" => Some(ShapeColor::LightRed),
        "lightgreen" => Some(ShapeColor::LightGreen),
        "lightyellow" => Some(ShapeColor::LightYellow),
        "lightblue" => Some(ShapeColor::LightBlue),
        "lightmagenta" => Some(ShapeColor::LightMagenta),
        "lightcyan" => Some(ShapeColor::LightCyan),
        "white" => Some(ShapeColor::White),
        indexed if indexed.starts_with("indexed(") => {
            let index = indexed
                .strip_prefix("indexed(")
                .and_then(|rest| rest.strip_suffix(')'))?;
            Some(ShapeColor::Indexed(index.parse().ok()?))
        }
        rgb if rgb.starts_with("rgb(") => {
            let triple = rgb
                .strip_prefix("rgb(")
                .and_then(|rest| rest.strip_suffix(')'))?;
            let mut channels = triple.split(',');
            Some(ShapeColor::Rgb(
                channels.next()?.parse().ok()?,
                channels.next()?.parse().ok()?,
                channels.next()?.parse().ok()?,
            ))
        }
        _ => None,
    }
}

/// One palette entry back to its style: split on the channel prefixes,
/// never on commas, which a truecolour triple holds.
fn parse_entry(entry: &str) -> StyleValue {
    let (_, channels) = entry.split_once(':').unwrap();
    let (channels, mods) = channels.rsplit_once(",mods=").unwrap();
    let (fg, rest) = channels.split_once(",bg=").unwrap();
    let (bg, ul) = rest.split_once(",ul=").unwrap();
    StyleValue {
        fg: parse_color(fg.strip_prefix("fg=").unwrap()).unwrap(),
        bg: parse_color(bg).unwrap(),
        ul: parse_color(ul).unwrap(),
        mods: mods.parse().unwrap(),
    }
}

/// One frame header back to its geometry and scroll state.
fn parse_header(header: &str) -> (u16, u16, Option<usize>, bool) {
    let mut parts = header.split(", ");
    parts.next().unwrap();
    let geometry = parts.next().unwrap();
    let (width, height) = geometry.split_once('x').unwrap();
    let top = parts.next().unwrap().strip_prefix("top=").unwrap();
    let has_new = parts.next().unwrap().strip_prefix("has_new=").unwrap();
    (
        width.parse().unwrap(),
        height.parse().unwrap(),
        if top == "none" {
            None
        } else {
            Some(
                top.strip_prefix("Some(")
                    .and_then(|rest| rest.strip_suffix(')'))
                    .unwrap()
                    .parse()
                    .unwrap(),
            )
        },
        has_new == "true",
    )
}

/// The section back to its frames: one palette plus one `frame i/n`
/// block per frame, one shape line then one style-id line per row,
/// cells in column order.
fn parse_section(section: &str) -> Vec<FrameShape> {
    fn wire(kind: char) -> Option<(ShapeKind, bool)> {
        match kind {
            '.' => Some((ShapeKind::Blank, false)),
            ':' => Some((ShapeKind::Blank, true)),
            '#' => Some((ShapeKind::Content, false)),
            'W' => Some((ShapeKind::Content, true)),
            '>' => Some((ShapeKind::Continuation, false)),
            '~' => Some((ShapeKind::Exempt, false)),
            _ => None,
        }
    }
    let rest = section.split("### Frame shapes\n\n").nth(1).unwrap();
    let mut pieces = rest.split("palette ");
    pieces.next().unwrap();
    let mut frames = Vec::new();
    for piece in pieces {
        let mut lines = piece.lines();
        let palette = lines
            .next()
            .unwrap()
            .split(' ')
            .map(parse_entry)
            .collect::<Vec<_>>();
        let (width, height, top, has_new) = parse_header(lines.next().unwrap());
        let mut rows = Vec::new();
        while let Some(shape) = lines.next() {
            if shape.is_empty() {
                break;
            }
            let shape = shape
                .strip_prefix("shape \"")
                .and_then(|line| line.strip_suffix('"'))
                .unwrap();
            let style = lines
                .next()
                .unwrap()
                .strip_prefix("style \"")
                .and_then(|line| line.strip_suffix('"'))
                .unwrap();
            let cells = shape
                .chars()
                .zip(style.split(','))
                .map(|(glyph, id)| {
                    let (kind, wide) = wire(glyph).unwrap();
                    ShapeCell::new(kind, wide, id.parse().unwrap())
                })
                .collect::<Vec<_>>();
            rows.push(ShapeRow::new(cells));
        }
        frames.push(FrameShape {
            width,
            height,
            top,
            has_new,
            palette,
            rows,
        });
    }
    frames
}

/// The section of `saved` past its `### Frame shapes` heading.
fn section(saved: &str) -> String {
    format!(
        "### Frame shapes{}",
        saved
            .split("### Frame shapes")
            .nth(1)
            .expect("shapes section")
    )
}

#[test]
fn frame_shapes_round_trip_through_write() {
    // `docs/user/reporting.md`, "Diagnostics" (kept frames oldest first, one `frame i/n` block
    // per frame in ring order) plus `docs/invocation.md`, "Commands and flags" (each row lists
    // its cells in column order, left to right; rows run top to bottom; palette entries appear
    // in first-appearance order, numbered from 0): the dump parses back into the seed frames,
    // so the round trip proves the values survive in that documented order, not exact bytes.
    let root = fakes::TempDir::new("fiber-feedback-shapes");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let frames = two_frames();
    let done = write(
        DESCRIPTION,
        None,
        &ctx_frames(
            root.path(),
            clock.as_ref(),
            &doctor,
            &stub_diagnostics,
            &frames,
        ),
    )
    .unwrap();
    let saved = fs::read_to_string(&done.path).unwrap();
    let section = section(&saved);
    assert_eq!(parse_section(&section), frames);
    assert!(section.is_ascii(), "the section carries no glyphs");
    assert!(
        !section.contains("\u{1f511}"),
        "the emoji-width lead leaves no glyph"
    );
}

#[test]
fn empty_snapshot_renders_only_the_notice() {
    let root = fakes::TempDir::new("fiber-feedback-shapes-empty");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let done = write(
        DESCRIPTION,
        None,
        &ctx(root.path(), clock.as_ref(), &doctor),
    )
    .unwrap();
    let saved = fs::read_to_string(&done.path).unwrap();
    assert!(saved.ends_with(EMPTY_SHAPES), "{saved}");
    let section = section(&saved);
    assert_eq!(section, EMPTY_SHAPES);
    assert!(!section.contains("frame 1/"), "{section}");
    assert!(!section.contains("palette "), "{section}");
}

/// `count` frames of one blank cell, each with its own scrolled top.
fn tops(count: usize) -> Vec<FrameShape> {
    (0..count)
        .map(|at| FrameShape {
            width: 1,
            height: 1,
            top: Some(at),
            has_new: false,
            palette: vec![base_style()],
            rows: vec![row(blanks(1))],
        })
        .collect()
}

#[test]
fn frame_cap_keeps_the_newest_twenty() {
    // `docs/user/reporting.md`, "Diagnostics" (at most the newest 20 frame shapes) plus
    // `docs/invocation.md`, "Commands and flags" and docs/tui.md `/feedback` row (last 20 painted
    // frames): the writer keeps the newest 20 and drops the oldest first.
    let root = fakes::TempDir::new("fiber-feedback-shapes-cap");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let written = |frames: &[FrameShape]| {
        let done = write(
            DESCRIPTION,
            None,
            &ctx_frames(
                root.path(),
                clock.as_ref(),
                &doctor,
                &stub_diagnostics,
                frames,
            ),
        )
        .unwrap();
        section(&fs::read_to_string(&done.path).unwrap())
    };
    let one = written(&tops(1));
    assert!(one.contains("1 frame, oldest first"), "{one}");
    assert!(one.contains("frame 1/1, 1x1, top=Some(0)"), "{one}");
    let nineteen = written(&tops(19));
    assert!(nineteen.contains("19 frames, oldest first"), "{nineteen}");
    assert!(
        nineteen.contains("frame 1/19, 1x1, top=Some(0)"),
        "{nineteen}"
    );
    assert!(
        nineteen.contains("frame 19/19, 1x1, top=Some(18)"),
        "{nineteen}"
    );
    let twenty = written(&tops(21 - 1));
    assert!(twenty.contains("20 frames, oldest first"), "{twenty}");
    assert!(twenty.contains("frame 1/20, 1x1, top=Some(0)"), "{twenty}");
    assert!(
        twenty.contains("frame 20/20, 1x1, top=Some(19)"),
        "{twenty}"
    );
    let twenty_one = written(&tops(21));
    assert!(
        twenty_one.contains("20 frames, oldest first"),
        "{twenty_one}"
    );
    assert!(
        twenty_one.contains("frame 1/20, 1x1, top=Some(1)"),
        "the 21st frame drops exactly the first: {twenty_one}"
    );
    assert!(
        twenty_one.contains("frame 20/20, 1x1, top=Some(20)"),
        "{twenty_one}"
    );
}

#[test]
fn the_link_never_carries_shapes() {
    let root = fakes::TempDir::new("fiber-feedback-shapes-link");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    let frames = two_frames();
    let done = write(
        DESCRIPTION,
        None,
        &ctx_frames(
            root.path(),
            clock.as_ref(),
            &doctor,
            &stub_diagnostics,
            &frames,
        ),
    )
    .unwrap();
    let (_, body) = linked(&done.link);
    for marker in ["### Frame shapes", "palette ", "frame 1/", "\u{1f511}"] {
        assert!(!body.contains(marker), "full link carries {marker}: {body}");
    }
    // A report too long for the link falls back to the description, and
    // that form carries no shapes either.
    let long = "a".repeat(9000);
    let done = write(
        &long,
        None,
        &ctx_frames(
            root.path(),
            clock.as_ref(),
            &doctor,
            &stub_diagnostics,
            &frames,
        ),
    )
    .unwrap();
    let (_, body) = linked(&done.link);
    assert!(body.contains("attach the report file"), "{body}");
    for marker in ["### Frame shapes", "palette ", "frame 1/", "\u{1f511}"] {
        assert!(!body.contains(marker), "fallback link carries {marker}");
    }
    assert!(
        fs::read_to_string(&done.path)
            .unwrap()
            .contains("### Frame shapes"),
        "the fallback report still holds the file-only section"
    );
}

#[test]
fn out_of_range_style_ids_fall_back_to_base() {
    let root = fakes::TempDir::new("fiber-feedback-shapes-fallback");
    let clock = FakeClock::new();
    let doctor = || Ok(same(DOCTOR.to_owned()));
    // A hand-built snapshot, never the ring's: its id names no palette
    // entry, so the render falls back to the base slot.
    let frames = vec![FrameShape {
        width: 1,
        height: 1,
        top: None,
        has_new: false,
        palette: Vec::new(),
        rows: vec![row(vec![ShapeCell::new(ShapeKind::Content, false, 7)])],
    }];
    let done = write(
        DESCRIPTION,
        None,
        &ctx_frames(
            root.path(),
            clock.as_ref(),
            &doctor,
            &stub_diagnostics,
            &frames,
        ),
    )
    .unwrap();
    let saved = fs::read_to_string(&done.path).unwrap();
    assert!(section(&saved).contains("style \"0\""), "{saved}");
}
