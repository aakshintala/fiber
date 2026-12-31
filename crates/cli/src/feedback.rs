//! `fiber feedback`: the one code path both doors call. It captures
//! the production `doctor` report into a buffer, builds the Markdown in
//! memory, writes it once under the current directory, and returns the
//! file path with the new-issue link. A failure removes any partial
//! file, and the report never carries session content: only the version,
//! platform, install method, description and doctor output, then the
//! diagnostics the saved file ends with: the content-free lines of
//! `logs/` and the crash reports' thread and backtrace. The issue link
//! never carries the diagnostics.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use contract::feedback::{ATTACH_INSTRUCTION, FrameShape, RING_DEPTH, ShapeColor, ShapeKind};
use contract::shapes::Failure;
use contract::{ErrorCode, SessionId, clock};
use doors::failure;

/// The doctor output in its two forms.
pub struct DoctorText {
    /// As `fiber doctor` prints it, for the saved file.
    pub full: String,
    /// Without credential labels or email addresses, for the issue link,
    /// which is filed publicly.
    pub public: String,
}

/// What the report writer reads: the version text, the directory the
/// report lands in, the clock for the file stamp, and the doctor-output
/// and diagnostics capturers. Tests inject stub capturers; both doors
/// inject the production ones.
pub struct ReportContext<'a> {
    /// The bare version text, as `fiber version` prints after `fiber `.
    pub version: &'a str,
    /// The directory the report file lands in.
    pub cwd: &'a Path,
    /// The clock for the file stamp.
    pub clock: &'a dyn clock::Clock,
    /// The doctor output, or its capture failure.
    pub doctor: &'a dyn Fn() -> Result<DoctorText, FeedbackError>,
    /// The diagnostics section for the selected session, or none.
    pub diagnostics: &'a dyn Fn(Option<&SessionId>) -> String,
    /// The screen's captured frame shapes, oldest first: the ring's
    /// snapshot the TUI hands over, empty on the headless door.
    pub frames: &'a [FrameShape],
}

/// Why a feedback write failed: one sentence the door prints.
#[derive(Debug, thiserror::Error)]
pub enum FeedbackError {
    /// No description reached the writer.
    #[error("No description. Run `fiber feedback \"<description>\"` or `fiber feedback < <file>`.")]
    EmptyDescription,
    /// The doctor output could not be captured.
    #[error("could not capture the `fiber doctor` output: {0}")]
    Doctor(String),
    /// The report file could not be written.
    #[error("could not write {path}: {source}", path = path.display())]
    Write {
        /// The report file that failed.
        path: PathBuf,
        /// Why writing it failed.
        source: io::Error,
    },
}

impl From<FeedbackError> for Failure {
    fn from(error: FeedbackError) -> Self {
        let code = match &error {
            FeedbackError::EmptyDescription => ErrorCode::Usage,
            FeedbackError::Doctor(_) | FeedbackError::Write { .. } => ErrorCode::IoFailed,
        };
        Failure {
            code,
            message: error.to_string(),
            retry_after_ms: None,
            provider: None,
        }
    }
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod tests;

/// The report's five sections in order: the title, the version,
/// platform and install method, the description, then the doctor
/// output verbatim.
pub fn build_report(
    version: &str,
    platform: &str,
    install: &str,
    description: &str,
    doctor: &str,
) -> String {
    format!(
        "# Fiber feedback\n\
         \n\
         - Version: fiber {version}\n\
         - Platform: {platform}\n\
         - Install: {install}\n\
         \n\
         ## What happened\n\
         \n\
         {description}\n\
         \n\
         ## Doctor\n\
         \n\
         {doctor}"
    )
}

/// How Fiber was installed: a release build reports its commit in the
/// version text, and a source build reports none. Only a release binary
/// carries the compile-time marker, so a commit without it is a source
/// build, and a build with no commit names no method either way.
fn install_method(version: &str, release: bool) -> &'static str {
    if !version.contains('(') {
        "unknown"
    } else if release {
        "install.sh"
    } else {
        "source"
    }
}

/// The platform line: the OS and architecture the binary runs on.
fn platform() -> String {
    format!("{}/{}", std::env::consts::OS, std::env::consts::ARCH)
}

/// The issue title: `Feedback: ` plus the description's first line, cut
/// to 120 characters on a character boundary.
fn title(description: &str) -> String {
    let first = description.lines().next().unwrap_or("");
    let title = format!("Feedback: {first}");
    match title.char_indices().nth(120) {
        Some((at, _)) => title[..at].to_owned(),
        None => title,
    }
}

/// The new-issue link for the report, with whether it fell back to the
/// description. At most 6500 characters: at or under it the body carries
/// the full report, over it the body carries the description, clipped
/// only as needed to fit, with the line saying to attach the file
/// instead. The title is always carried. GitHub's edge answers a
/// new-issue link with HTTP 500 somewhere past 6500 characters, so no
/// link goes longer.
fn issue_link(title: &str, report: &str, description: &str) -> (String, bool) {
    const BASE: &str = "https://github.com/aakshintala/fiber/issues/new";
    const LIMIT: usize = 6500;
    let tail = format!("\n\n{ATTACH_INSTRUCTION}");
    let full = format!("{BASE}?title={}&body={}", encode(title), encode(report));
    if full.len() <= LIMIT {
        return (full, false);
    }
    let head = format!("{BASE}?title={}&body=", encode(title));
    // The encoded description's room: the whole URL stays within the
    // cap, so a short description rides whole and only an overlong one
    // is cut.
    let budget = LIMIT.saturating_sub(head.len() + encode(&tail).len());
    let kept = clip_description(description, budget);
    let fallback = format!("{kept}{tail}");
    let link = format!("{head}{}", encode(&fallback));
    debug_assert!(link.len() <= LIMIT);
    (link, true)
}

/// The longest leading part of `description` whose encoding fits
/// `budget`, with whether anything was cut: a kept whole description
/// rides unchanged, and a cut one ends with `…`. The cut lands on a
/// character boundary, so no UTF-8 sequence or `%XX` escape splits.
fn clip_description(description: &str, budget: usize) -> String {
    if encode(description).len() <= budget {
        return description.to_owned();
    }
    const MARKER: &str = "…";
    let marker_len = encode(MARKER).len();
    let mut kept = String::new();
    let mut used = 0usize;
    for ch in description.chars() {
        let width = encode(&ch.to_string()).len();
        if used + width + marker_len > budget {
            break;
        }
        used += width;
        kept.push(ch);
    }
    kept.push_str(MARKER);
    kept
}

/// One `%XX` query component: UTF-8 bytes, leaving only the unreserved
/// set bare.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for byte in text.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// How far back a hub line with no session id is still reported.
const HUB_WINDOW_MS: u64 = 24 * 60 * 60 * 1000;

/// The most hub lines the report holds.
const HUB_LINES: usize = 500;

/// The most session lines the report holds.
const SESSION_LINES: usize = 2000;

/// The diagnostic file kinds one session writes, in the order their lines
/// break a tie.
const SESSION_KINDS: [&str; 3] = ["session", "ask", "tui"];

/// The line a crash report puts between the panic message and the
/// backtrace.
const BACKTRACE_MARKER: &str = "\nstack backtrace:\n";

/// One reportable diagnostic line.
struct Entry {
    ts: u64,
    /// An `error` or `warn` line, which the cap keeps before any other.
    priority: bool,
    session: Option<String>,
    /// The line as recorded.
    text: String,
}

/// `line` as an entry, when it is a diagnostic line of `process` with every
/// documented field in its documented shape (`docs/state.md`, "What each part holds"), including object `data` on debug lines. Anything else is left out,
/// as is an `extension_log` line: it is the extension's own text, which Fiber
/// cannot vouch for.
fn entry(line: &str, process: &str) -> Option<Entry> {
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    let fields = value.as_object()?;
    if fields.get("data").is_some_and(|data| !data.is_object()) {
        return None;
    }
    let ts = fields.get("ts")?.as_u64()?;
    let level = fields.get("level")?.as_str()?;
    if !matches!(level, "error" | "warn" | "info" | "debug") {
        return None;
    }
    if level == "debug" && !fields.get("data").is_some_and(serde_json::Value::is_object) {
        return None;
    }
    if fields.get("process")?.as_str()? != process {
        return None;
    }
    let code = fields.get("code")?.as_str()?;
    fields.get("message")?.as_str()?;
    if code == "extension_log" {
        return None;
    }
    let session = match fields.get("session_id") {
        Some(id) => Some(id.as_str()?.to_owned()),
        None => None,
    };
    Some(Entry {
        ts,
        priority: matches!(level, "error" | "warn"),
        session,
        text: line.trim_end().to_owned(),
    })
}

/// Appends the entries of the file at `path`, in line order. A file that
/// cannot be read holds none.
fn read_entries(path: &Path, process: &str, into: &mut Vec<Entry>) {
    let Ok(bytes) = fs::read(path) else {
        return;
    };
    // Per line, not `read_to_string`: a line torn mid-character by a
    // crash must not hide every line before and after it.
    into.extend(bytes.split(|byte| *byte == b'\n').filter_map(|raw| {
        let line = std::str::from_utf8(raw).ok()?;
        entry(line, process)
    }));
}

/// The newest `limit` entries, oldest first, and how many were dropped.
/// Ties in `ts` keep the order the entries came in. Every `error` and
/// `warn` entry is kept before any other, newest first when they alone
/// pass `limit`.
fn newest(mut entries: Vec<Entry>, limit: usize) -> (Vec<Entry>, usize) {
    entries.sort_by_key(|entry| entry.ts);
    let total = entries.len();
    let priority = entries.iter().filter(|entry| entry.priority).count();
    let mut room_priority = limit;
    let mut room_other = limit.saturating_sub(priority);
    let mut kept = Vec::new();
    for entry in entries.into_iter().rev() {
        let room = if entry.priority {
            &mut room_priority
        } else {
            &mut room_other
        };
        if *room > 0 {
            *room -= 1;
            kept.push(entry);
        }
    }
    kept.reverse();
    let dropped = total - kept.len();
    (kept, dropped)
}

/// The hub's reportable lines: `hub.log.1` then `hub.log`, each with a
/// `ts` no later than `now`, and either no session id and no more than a
/// day old, or the selected session's id at any age.
fn hub_entries(logs: &Path, now: u64, session: Option<&SessionId>) -> Vec<Entry> {
    let mut entries = Vec::new();
    for name in ["hub.log.1", "hub.log"] {
        read_entries(&logs.join(name), "hub", &mut entries);
    }
    let oldest = now.saturating_sub(HUB_WINDOW_MS);
    entries.retain(|entry| {
        entry.ts <= now
            && match (entry.session.as_deref(), session) {
                (None, _) => entry.ts >= oldest,
                (Some(recorded), Some(selected)) => recorded == selected.as_str(),
                (Some(_), None) => false,
            }
    });
    entries
}

/// What a crash report keeps: its first line, which names the thread and
/// the source location, and the backtrace after the last backtrace marker.
/// The panic message between them may hold anything, so it never leaves. A
/// report with no marker keeps the first line only.
fn crash_details(text: &str) -> String {
    let first = text.lines().next().unwrap_or("");
    match text.rfind(BACKTRACE_MARKER) {
        Some(at) => format!(
            "{first}\n{}",
            text[at + BACKTRACE_MARKER.len()..].trim_end()
        ),
        None => first.to_owned(),
    }
}

/// The details of every crash report `crashes/<id>-<ms>.txt` for session
/// `id`, oldest first, each with its file name.
fn crash_reports(home: &Path, id: &SessionId) -> Vec<(String, String)> {
    let Ok(entries) = fs::read_dir(config::crashes_dir(home)) else {
        return Vec::new();
    };
    let mut found: Vec<(u128, String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let ms = name
                .strip_prefix(id.as_str())?
                .strip_prefix('-')?
                .strip_suffix(".txt")?
                .parse()
                .ok()?;
            Some((ms, name, entry.path()))
        })
        .collect();
    found.sort();
    found
        .into_iter()
        .filter_map(|(_, name, path)| {
            let bytes = fs::read(path).ok()?;
            Some((name, crash_details(&String::from_utf8_lossy(&bytes))))
        })
        .collect()
}

/// The session a feedback report carries diagnostics for: `explicit`, which
/// must be a non-delegate session with a log anywhere in Fiber home, or
/// without one the newest session in `workspace`'s project, which may be
/// none.
pub fn select_session(
    home: &Path,
    workspace: &Path,
    explicit: Option<SessionId>,
) -> Result<Option<SessionId>, Failure> {
    let Some(id) = explicit else {
        let project = worktree::project(workspace);
        let in_project = |started: &str| worktree::project(Path::new(started)) == project;
        let latest =
            log::most_recent_in(&log::candidate_sessions_dirs(home, &project), &in_project);
        return Ok(latest);
    };
    let usable = log::find_logged_session(home, &id)
        .is_some_and(|(_, dir)| log::started_first(&dir).is_ok_and(|started| !started.delegate));
    if usable {
        Ok(Some(id))
    } else {
        Err(failure(
            ErrorCode::SessionNotFound,
            format!("No session `{}`.", id.as_str()),
        ))
    }
}

/// One report section: `title`, then each text in a fence, or `None.`.
fn section(out: &mut String, title: &str, texts: &[String]) {
    out.push_str(&format!("### {title}\n\n"));
    if texts.is_empty() {
        out.push_str("None.\n\n");
    }
    for text in texts {
        out.push_str(&format!("```\n{text}\n```\n\n"));
    }
}

/// The report's Diagnostics section (`docs/user/reporting.md`): the
/// content-free lines of `logs/` and the crash reports' thread and
/// backtrace, never a session's events. With a selected session, its id and
/// how to export its log privately, its `session`, `ask` and `tui` lines,
/// its crash reports and the hub lines naming it; without one, the hub's
/// lines from the last day only. Hub lines are capped at 500 and a
/// session's at 2000, both chosen and not measured; the cap says how many
/// session lines it left out.
pub fn diagnostics(home: &Path, clock: &dyn clock::Clock, session: Option<&SessionId>) -> String {
    let now = clock::wall_ms(clock.wall());
    let logs = config::logs_dir(home);
    let mut out = String::from("## Diagnostics\n\n");
    if let Some(session) = session {
        let id = session.as_str();
        out.push_str(&format!(
            "Session: {id}\n\n\
             To share the session's log, run `fiber sessions export {id}` and send the directory privately: it holds your prompts and the model's replies, which this report leaves out.\n\n"
        ));
        let mut lines = Vec::new();
        for kind in SESSION_KINDS {
            read_entries(&logs.join(format!("{kind}-{id}.log")), kind, &mut lines);
        }
        lines.retain(|line| line.session.as_deref() == Some(id));
        if lines.is_empty() {
            out.push_str(&format!(
                "This machine has no diagnostic lines for session {id}.\n\n"
            ));
        }
        let (kept, left_out) = newest(lines, SESSION_LINES);
        if left_out > 0 {
            out.push_str(&format!("{left_out} earlier lines left out\n\n"));
        }
        let texts: Vec<String> = kept.into_iter().map(|line| line.text).collect();
        section(&mut out, "Session log lines", &texts);
        let crashes: Vec<String> = crash_reports(home, session)
            .into_iter()
            .map(|(name, details)| format!("{name}\n{details}"))
            .collect();
        section(&mut out, "Crash reports", &crashes);
    }
    let mut hub = hub_entries(&logs, now, session);
    hub.sort_by_key(|line| line.ts);
    hub.drain(..hub.len().saturating_sub(HUB_LINES));
    let texts: Vec<String> = hub.into_iter().map(|line| line.text).collect();
    section(&mut out, "Hub log lines", &texts);
    out
}

/// One shape colour's wire name: the lowercase ANSI name, an 8-bit
/// index, or a truecolour triple. Two distinct colours never share a
/// name, so Red and Blue can never encode identically.
fn shape_color_name(color: ShapeColor) -> String {
    match color {
        ShapeColor::Reset => "reset".to_owned(),
        ShapeColor::Black => "black".to_owned(),
        ShapeColor::Red => "red".to_owned(),
        ShapeColor::Green => "green".to_owned(),
        ShapeColor::Yellow => "yellow".to_owned(),
        ShapeColor::Blue => "blue".to_owned(),
        ShapeColor::Magenta => "magenta".to_owned(),
        ShapeColor::Cyan => "cyan".to_owned(),
        ShapeColor::Gray => "gray".to_owned(),
        ShapeColor::DarkGray => "darkgray".to_owned(),
        ShapeColor::LightRed => "lightred".to_owned(),
        ShapeColor::LightGreen => "lightgreen".to_owned(),
        ShapeColor::LightYellow => "lightyellow".to_owned(),
        ShapeColor::LightBlue => "lightblue".to_owned(),
        ShapeColor::LightMagenta => "lightmagenta".to_owned(),
        ShapeColor::LightCyan => "lightcyan".to_owned(),
        ShapeColor::White => "white".to_owned(),
        ShapeColor::Indexed(index) => format!("indexed({index})"),
        ShapeColor::Rgb(red, green, blue) => format!("rgb({red},{green},{blue})"),
    }
}

/// One encoded cell's wire character: one glyph-free character per
/// cell over the six-character alphabet.
fn shape_char(kind: ShapeKind, wide: bool) -> char {
    match (kind, wide) {
        (ShapeKind::Blank, false) => '.',
        (ShapeKind::Blank, true) => ':',
        (ShapeKind::Content, false) => '#',
        (ShapeKind::Content, true) => 'W',
        (ShapeKind::Continuation, false) => '>',
        (ShapeKind::Continuation, true) => '>',
        (ShapeKind::Exempt, false) => '~',
        (ShapeKind::Exempt, true) => '~',
    }
}

/// One frame's palette line: each entry's id with its foreground,
/// background, underline colour and modifier bits.
fn palette_line(frame: &FrameShape) -> String {
    let mut line = String::from("palette");
    for (id, style) in frame.palette.iter().enumerate() {
        line.push_str(&format!(
            " {id}:fg={},bg={},ul={},mods={}",
            shape_color_name(style.fg),
            shape_color_name(style.bg),
            shape_color_name(style.ul),
            style.mods,
        ));
    }
    line.push('\n');
    line
}

/// One frame's shape and style lines: one quoted line per row, one
/// glyph-free character and one decimal palette id per cell. An id
/// outside the frame's own palette falls back to the base slot: every
/// id the ring assigns is valid by construction, so the fallback only
/// guards a hand-built snapshot.
fn frame_lines(frame: &FrameShape) -> String {
    let mut out = String::new();
    for row in &frame.rows {
        let mut shape = String::from("shape \"");
        for cell in row.cells() {
            shape.push(shape_char(cell.kind(), cell.wide()));
        }
        shape.push_str("\"\n");
        out.push_str(&shape);
        let ids: Vec<String> = row
            .cells()
            .iter()
            .map(|cell| {
                if frame.palette.get(cell.style()).is_some() {
                    cell.style().to_string()
                } else {
                    0.to_string()
                }
            })
            .collect();
        out.push_str(&format!("style \"{}\"\n", ids.join(",")));
    }
    out
}

/// The report's frame-shapes section, inside Diagnostics after the hub
/// lines: the whole ring oldest first, each frame with its own palette,
/// or the empty-ring notice. Saved file only, never the issue link.
fn shapes_section(frames: &[FrameShape]) -> String {
    let mut out = String::from("### Frame shapes\n\n");
    if frames.is_empty() {
        out.push_str("No frames captured on this machine.\n\n");
        return out;
    }
    let skip = frames.len().saturating_sub(RING_DEPTH);
    let kept: Vec<&FrameShape> = frames.iter().skip(skip).collect();
    let count = kept.len();
    out.push_str(&format!(
        "{} {}, oldest first. One line per row: shape, then style ids. The section is ASCII and carries no glyphs.\n\n",
        count,
        if count == 1 { "frame" } else { "frames" },
    ));
    for (at, frame) in kept.iter().enumerate() {
        out.push_str(&palette_line(frame));
        let top = match frame.top {
            Some(top) => format!("Some({top})"),
            None => "none".to_owned(),
        };
        out.push_str(&format!(
            "frame {}/{count}, {}x{}, top={top}, has_new={}\n",
            at.saturating_add(1),
            frame.width,
            frame.height,
            frame.has_new,
        ));
        out.push_str(&frame_lines(frame));
    }
    out
}

/// Builds the report in memory, writes it once, and returns its path
/// with the issue link. The link carries the report with the public doctor
/// text and without its Diagnostics, which only the file holds. The file is
/// `fiber-feedback-<ms>.md` in the context's directory, bumped with `-2`,
/// `-3` while the name exists, so a same-millisecond rerun never
/// overwrites. A write failure removes any partial file and writes
/// nothing else.
pub fn write(
    description: &str,
    session: Option<&SessionId>,
    ctx: &ReportContext<'_>,
) -> Result<contract::feedback::FeedbackDone, FeedbackError> {
    let description = description.trim();
    if description.is_empty() {
        return Err(FeedbackError::EmptyDescription);
    }
    let doctor = (ctx.doctor)()?;
    let platform = platform();
    let install = install_method(ctx.version, option_env!("FIBER_RELEASE_BUILD").is_some());
    let build = |doctor: &str| build_report(ctx.version, &platform, install, description, doctor);
    let (link, attach) = issue_link(&title(description), &build(&doctor.public), description);
    let report = format!(
        "{}\n{}{}",
        build(&doctor.full),
        (ctx.diagnostics)(session),
        shapes_section(ctx.frames)
    );
    let stamp = clock::wall_ms(ctx.clock.wall());
    let mut path = ctx.cwd.join(format!("fiber-feedback-{stamp}.md"));
    for bump in 2.. {
        if !path.exists() {
            break;
        }
        path = ctx.cwd.join(format!("fiber-feedback-{stamp}-{bump}.md"));
    }
    if let Err(source) = std::fs::write(&path, report.as_bytes()) {
        // Best-effort: the report was built fully in memory, so a
        // failed write leaves at most a partial file; removing it
        // keeps a rerun from seeing one. A failed removal changes
        // nothing: the door prints the write failure either way.
        drop(std::fs::remove_file(&path));
        return Err(FeedbackError::Write { path, source });
    }
    Ok(contract::feedback::FeedbackDone { path, link, attach })
}
