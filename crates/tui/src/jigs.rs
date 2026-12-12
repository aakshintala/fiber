//! The jigs' entry points: draw and hover frames from an events file (`docs/testing.md`, "Jigs").

use contract::events::EventKind;
use std::io;
use std::sync::Arc;
use std::time::Duration;

use contract::clock::Clock;
use contract::{Envelope, Seq};
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;

use crate::app::{App, Effect};
use crate::event_loop::batch::HUB_BATCH;
use crate::keys::Key;
use crate::link::Line;
use crate::screen::{self, Screen};
use crate::view;

/// Folds `events`, one envelope per line as one session's stream, and
/// draws them at `width` by `height`. Returns the screen as text, each row
/// trimmed of trailing spaces. An unreadable line is an error naming its
/// number. The `draw` jig prints it (`docs/testing.md`, "Jigs").
pub fn draw(events: &str, width: u16, height: u16) -> Result<String, String> {
    let app = fold(events, width, height)?;
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    view::render(&app, area, &mut buf, None);
    Ok(view::text(&buf))
}

/// Folds `events` as [`draw`] does and puts the request the panel shows
/// aside, so it waits on the badge, a click target. Then draws them at
/// `width` by `height` through the loop's screen, and moves the pointer to
/// each of `pointer` in turn, drawing after each as the loop does for a
/// motion report. Returns the badge row, the row whose drawn text holds
/// [`App::badge`], with the bytes each report wrote. The `hover` jig
/// times it (`docs/tui.md`, "Mouse and hover").
pub fn hover_frames(
    events: &str,
    width: u16,
    height: u16,
    pointer: &[(u16, u16)],
) -> Result<(u16, Vec<usize>), String> {
    let mut app = fold(events, width, height)?;
    app.put_aside();
    let row = badge_row(&app, width, height)?;
    let written = Counter::default();
    let mut screen = Screen::new(screen::backend(written.clone()), width, height)
        .map_err(|error| error.to_string())?;
    screen
        .draw(&mut app, None)
        .map_err(|error| error.to_string())?;
    let mut bytes = Vec::with_capacity(pointer.len());
    for at in pointer {
        let before = written.0.get();
        screen
            .draw(&mut app, Some(*at))
            .map_err(|error| error.to_string())?;
        bytes.push(written.0.get().saturating_sub(before));
    }
    Ok((row, bytes))
}

/// The first row whose drawn text holds the badge, drawn as [`draw`]
/// draws it. An error when no badge is shown or the badge is on no row.
fn badge_row(app: &App, width: u16, height: u16) -> Result<u16, String> {
    let badge = app.badge().ok_or_else(|| "no badge is shown".to_owned())?;
    let area = Rect::new(0, 0, width, height);
    let mut buf = Buffer::empty(area);
    view::render(app, area, &mut buf, None);
    view::text(&buf)
        .lines()
        .enumerate()
        .find(|(_, line)| line.contains(badge.as_str()))
        .and_then(|(at, _)| u16::try_from(at).ok())
        .ok_or_else(|| "the badge is on no row".to_owned())
}

/// Counts the bytes written through it.
#[derive(Clone, Default)]
struct Counter(std::rc::Rc<std::cell::Cell<usize>>);

impl io::Write for Counter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.0.set(self.0.get().saturating_add(bytes.len()));
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// An app at `width` by `height` with `events` folded, one envelope per
/// line as one session's stream. An unreadable line is an error naming
/// its number.
fn fold(events: &str, width: u16, height: u16) -> Result<App, String> {
    let mut app = App::new(None);
    app.set_size(width, height);
    for (at, line) in events.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let envelope: Envelope = serde_json::from_str(line)
            .map_err(|error| format!("line {}: {error}", at.saturating_add(1)))?;
        if app.session().is_none() {
            app.attach(envelope.session_id.clone());
        }
        app.on_line(Line::Session(envelope));
    }
    Ok(app)
}

/// What reopening `events` costs, split into stages: parsing each line,
/// folding it into the app, and drawing frames through the loop's screen.
/// The bench prints these beside the terminal's attach time
/// (`docs/performance.md`, "Measuring").
#[derive(Debug)]
pub struct OpenStages {
    /// Time in `serde_json::from_str`, one line at a time.
    pub parse: Duration,
    /// Time folding batches: `begin_batch`, one `App::on_line` per line,
    /// `end_batch`.
    pub fold: Duration,
    /// The frames drawn: one after every `frame_every` lines, and one at
    /// the end, which the last periodic frame covers when the count lands
    /// on it.
    pub frames: usize,
    /// Time in `Screen::draw` across those frames.
    pub frame_time: Duration,
    /// The work the last batch's fold did.
    pub fold_work: crate::work::Work,
    /// The work the last frame's draw did.
    pub frame_work: crate::work::Work,
}

/// Reopens `events`, one envelope per line as one session's stream, at
/// `width` by `height` through the loop's screen: each line is parsed as
/// [`draw`] parses it, and lines are folded in batches, as the loop folds
/// a batch of hub lines before one frame: `begin_batch` at the batch's
/// start, `end_batch` after its last line, then a frame after every
/// `frame_every` lines and once at the end. A batch never crosses the
/// frame boundary its frame draws on, and never holds more than the
/// loop's batch, so it holds at most the lines left to the next frame
/// boundary or `HUB_BATCH`, whichever holds fewer. `usize::MAX` draws
/// the single final frame, though batches still end every `HUB_BATCH`
/// lines. An unreadable line
/// is an error naming its number, as [`draw`] names it. Only the bench
/// calls this; the shipped event loop never does.
pub fn measure_open(
    events: &str,
    width: u16,
    height: u16,
    frame_every: usize,
    clock: Arc<dyn Clock>,
) -> Result<OpenStages, String> {
    let mut app = App::new(None);
    app.set_size(width, height);
    let mut screen = Screen::new(screen::backend(Counter::default()), width, height)
        .map_err(|error| error.to_string())?;
    let mut stages = OpenStages {
        parse: Duration::ZERO,
        fold: Duration::ZERO,
        frames: 0,
        frame_time: Duration::ZERO,
        fold_work: crate::work::Work::default(),
        frame_work: crate::work::Work::default(),
    };
    crate::work::take();
    let mut since_frame = 0usize;
    // A batch never crosses a frame boundary, and the loop never folds
    // more than HUB_BATCH lines before a frame; a `frame_every` of zero
    // frames every line, so its batches hold one.
    let mut pending: Vec<Envelope> = Vec::with_capacity(frame_every.clamp(1, HUB_BATCH));
    for (at, line) in events.lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let started = clock.now();
        let envelope: Envelope = serde_json::from_str(line)
            .map_err(|error| format!("line {}: {error}", at.saturating_add(1)))?;
        stages.parse = stages
            .parse
            .saturating_add(clock.now().saturating_duration_since(started));
        if app.session().is_none() {
            app.attach(envelope.session_id.clone());
            // The loop settles after the input that attached, so the first
            // batch counts its pages at the width the attached screen keeps.
            app.settle();
        }
        pending.push(envelope);
        // The batch ends at the frame boundary or the loop's batch,
        // whichever comes first: fixed-size batches would cross the
        // boundary when `frame_every` exceeds and outruns HUB_BATCH.
        let limit = HUB_BATCH.min(frame_every.saturating_sub(since_frame).max(1));
        if pending.len() >= limit {
            fold_batch(
                &mut app,
                &mut screen,
                &mut stages,
                &mut since_frame,
                frame_every,
                &mut pending,
                &clock,
            )?;
        }
    }
    if !pending.is_empty() {
        fold_batch(
            &mut app,
            &mut screen,
            &mut stages,
            &mut since_frame,
            frame_every,
            &mut pending,
            &clock,
        )?;
    }
    // The final frame, unless the last periodic draw already drew it; an
    // empty log still draws once.
    if stages.frames == 0 || since_frame > 0 {
        stages.frame_time =
            stages
                .frame_time
                .saturating_add(draw_frame(&mut screen, &mut app, &clock)?);
        stages.frames = stages.frames.saturating_add(1);
        stages.frame_work = crate::work::take();
    }
    Ok(stages)
}

/// One batch folded as the loop folds it: `begin_batch` at the batch's
/// start, one `App::on_line` per line, `end_batch` after its last line,
/// all inside the fold time; then a frame when the batch reaches the
/// frame boundary. The batch never crosses that boundary, so one frame
/// per batch at most.
fn fold_batch(
    app: &mut App,
    screen: &mut Screen<screen::FrameBackend<Counter>>,
    stages: &mut OpenStages,
    since_frame: &mut usize,
    frame_every: usize,
    pending: &mut Vec<Envelope>,
    clock: &Arc<dyn Clock>,
) -> Result<(), String> {
    let started = clock.now();
    app.begin_batch();
    let folded = pending.len();
    for envelope in pending.drain(..) {
        app.on_line(Line::Session(envelope));
    }
    app.end_batch();
    stages.fold = stages
        .fold
        .saturating_add(clock.now().saturating_duration_since(started));
    stages.fold_work = crate::work::take();
    *since_frame = since_frame.saturating_add(folded);
    if *since_frame >= frame_every {
        stages.frame_time = stages
            .frame_time
            .saturating_add(draw_frame(screen, app, clock)?);
        stages.frames = stages.frames.saturating_add(1);
        stages.frame_work = crate::work::take();
        *since_frame = 0;
    }
    Ok(())
}

/// One frame through the loop's screen, and how long it took.
fn draw_frame(
    screen: &mut Screen<screen::FrameBackend<Counter>>,
    app: &mut App,
    clock: &Arc<dyn Clock>,
) -> Result<Duration, String> {
    let started = clock.now();
    screen.draw(app, None).map_err(|error| error.to_string())?;
    Ok(clock.now().saturating_duration_since(started))
}

/// Opens `events`, one envelope per line as one session's stream, at
/// `width` by `height` through the terminal's own paging, with `history`
/// answered from the events in memory as the hub answers from the log. The
/// lines after the last `turn_completed` are a turn still running: the
/// rest is opened in one pass, then the jig pages to the top, jumps across
/// the session, changes the width, and appends the running turn one line a
/// frame, and reports what it measured. The `paging` jig prints it
/// (`docs/testing.md`, "Jigs").
pub fn measure_paging(
    events: &str,
    width: u16,
    height: u16,
    clock: Arc<dyn Clock>,
) -> Result<String, String> {
    const JUMPS: usize = 20;
    let started = clock.now();
    // The running turn follows the last `turn_completed`, by non-empty line.
    let running = events
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
        .filter_map(|(at, line)| {
            line.contains(r#""kind":"turn_completed""#)
                .then_some(at.saturating_add(1))
        })
        .last()
        .unwrap_or(0);
    let mut paging = Paging {
        app: App::new(None),
        log: Vec::new(),
        area: Rect::new(0, 0, width, height),
        clock: Arc::clone(&clock),
        most: 0,
    };
    paging.app.set_size(width, height);
    let (mut turns, mut calls) = (0usize, 0usize);
    let mut tail = Vec::new();
    for (at, line) in events
        .lines()
        .filter(|line| !line.trim().is_empty())
        .enumerate()
    {
        let envelope: Envelope = serde_json::from_str(line)
            .map_err(|error| format!("line {}: {error}", at.saturating_add(1)))?;
        if let Some(seq) = envelope.seq {
            paging.log.push((seq, line));
        }
        if at >= running {
            tail.push(envelope);
            continue;
        }
        if paging.app.session().is_none() {
            paging.app.attach(envelope.session_id.clone());
        }
        turns = turns.saturating_add(usize::from(envelope.kind() == EventKind::TurnStarted));
        calls = calls.saturating_add(usize::from(envelope.kind() == EventKind::ToolCallRequested));
        paging.app.on_line(Line::Session(envelope));
        paging.most = paging.most.max(paging.app.pages().resident());
    }
    paging.frame()?;
    let open = clock.now().saturating_duration_since(started);
    let (mut loads, mut slowest_load) = (0usize, Duration::ZERO);
    while paging.app.scroll().0 > 0 {
        paging.app.on_key(Key::PageUp, clock.now());
        let (took, loaded) = paging.frame()?;
        if loaded {
            loads = loads.saturating_add(1);
            slowest_load = slowest_load.max(took);
        }
    }
    let total = paging.app.scroll().1;
    let mut slowest_jump = Duration::ZERO;
    // The furthest row jumped to: the jump targets reach the report, so
    // the spread across the session is pinned, not just its timing.
    let mut jumped = 0usize;
    for at in 0..JUMPS {
        jumped = total.saturating_mul(at) / JUMPS;
        paging.app.jump(jumped);
        slowest_jump = slowest_jump.max(paging.frame()?.0);
    }
    // No session lines, no search: an empty log still reports, with
    // both searches at zero, rather than failing the smoke run.
    let connected = paging.app.session().is_some();
    let (search_took, search_matches) = if connected {
        // The scan fetches dropped pages with `history`, so the jig
        // connects once first: the answers come from the log, as the
        // hub's would. Later searches reuse the connection.
        paging.app.on_line(Line::Hub(contract::HubLine {
            kind: contract::HubEventKind::HubHello,
            ts: 0,
            schema_version: contract::SCHEMA_VERSION,
            payload: serde_json::Map::new(),
        }));
        paging.search("shell")?
    } else {
        (Duration::ZERO, 0)
    };
    // The resize, timed from before `set_size` through the frame it
    // draws: recounting, settling, loading and drawing all count.
    let mut slowest_width = Duration::ZERO;
    for wide in [width.saturating_sub(1), width] {
        let resize_started = clock.now();
        paging.app.set_size(wide, height);
        paging.frame()?;
        slowest_width = slowest_width.max(clock.now().saturating_duration_since(resize_started));
    }
    // A fresh absent search after the resize: the prior search closes
    // first, so its matches never answer for the new query. With no
    // session there is nothing to search, as above.
    let absent_took = if connected {
        paging.search_absent()?
    } else {
        Duration::ZERO
    };
    paging.app.on_key(Key::End, clock.now());
    paging.frame()?;
    let pages_before = paging.app.pages().index().pages().len();
    paging.most = 0;
    let mut slowest_append = Duration::ZERO;
    let appended = tail.len();
    for envelope in tail.drain(..) {
        paging.app.on_line(Line::Session(envelope));
        slowest_append = slowest_append.max(paging.frame()?.0);
    }
    let ms = |took: Duration| took.as_secs_f64() * 1000.0;
    Ok(format!(
        "lines: {}\nturns: {turns}\ncalls: {calls}\npages: {pages_before}\nrows: {total}\n\
         open pass and first frame: {:.2} ms\n\
         slowest frame that loaded pages: {:.2} ms, of {loads} paging up\n\
         slowest jump frame: {:.2} ms, of {JUMPS} to row {jumped}\n\
         search of the whole log: {:.2} ms, {search_matches} matches\n\
         slowest re-count at a new width: {:.2} ms\n\
         search of the whole log with no match: {:.2} ms, 0 matches\n\
         slowest append frame: {:.2} ms, of {appended}; pages while appending: {} to {}, \
         most resident {}\n",
        paging.log.len(),
        ms(open),
        ms(slowest_load),
        ms(slowest_jump),
        ms(search_took),
        ms(slowest_width),
        ms(absent_took),
        ms(slowest_append),
        pages_before,
        paging.app.pages().index().pages().len(),
        paging.most,
    ))
}

#[cfg(test)]
#[path = "jigs_tests.rs"]
mod tests;

/// The paging jig's terminal: the app, and the session's durable lines as
/// the hub's log holds them, by `seq`.
struct Paging<'a> {
    app: App,
    log: Vec<(Seq, &'a str)>,
    area: Rect,
    clock: Arc<dyn Clock>,
    /// The most pages resident after any frame.
    most: usize,
}

impl Paging<'_> {
    /// Types `query` into a fresh search bar and answers its `history`
    /// commands from the log until the count stops scanning. The prior
    /// search closes first, and the query's generation comes from the
    /// keystrokes' own effects, never from its length, so repeated
    /// searches never share one. Returns how long the scan took and how
    /// many matches it kept (`docs/tui.md`, "History and paging":
    /// search of the whole log).
    // Mutants `<=` to `>` in the first-window bound and `==` to `!=` in the
    // empty-log check change only the first window: an emptied window still
    // settles the search through later `from_seq` fetches, so no consumer
    // sees them.
    #[cfg_attr(false, mutants::skip)]
    fn search(&mut self, query: &str) -> Result<(Duration, usize), String> {
        if self.app.find_bar().is_some() {
            let now = self.clock.now();
            self.app.on_key(Key::Esc, now);
        }
        let now = self.clock.now();
        self.app.on_key(Key::CtrlF, now);
        if self.app.find_bar().is_none() {
            return Err("the log holds no session to search".to_owned());
        }
        let mut generation = 0u64;
        for ch in query.chars() {
            if let Effect::FindPause { generation: g, .. } = self.app.on_key(Key::Char(ch), now) {
                generation = g;
            }
        }
        let started = self.clock.now();
        let mut outgoing = self.app.find_due(generation);
        let bound = self
            .app
            .pages()
            .page_count()
            .saturating_mul(2)
            .saturating_add(2);
        for _ in 0..bound {
            if outgoing.is_empty() {
                break;
            }
            let line = outgoing.remove(0);
            let command: serde_json::Value =
                serde_json::from_str(&line).map_err(|error| error.to_string())?;
            let id = command
                .get("id")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let args = command.get("args");
            let from_opt = args
                .and_then(|args| args.get("from_seq"))
                .and_then(serde_json::Value::as_u64);
            let to = args
                .and_then(|args| args.get("to_seq"))
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(u64::MAX);
            // Without `from_seq` the doors answer the last lines up to
            // `to_seq`, or up to the latest, at most 256; on an empty
            // log, with none.
            let held = match from_opt {
                Some(from) => self.range_lines(from, to)?,
                None => {
                    let end = self.log.partition_point(|(seq, _)| seq.0 <= to);
                    // An empty log holds no window; otherwise the window
                    // starts at the first of the last 256 lines at or
                    // below `to`.
                    if end == 0 {
                        Vec::new()
                    } else if let Some((first, _)) = self.log.get(end.saturating_sub(256)) {
                        self.range_lines(first.0, to)?
                    } else {
                        Vec::new()
                    }
                }
            };
            let answer = contract::Envelope {
                kind: EventKind::CommandAccepted,
                session_id: self
                    .app
                    .session()
                    .cloned()
                    .unwrap_or(contract::SessionId(String::new())),
                ts: 0,
                schema_version: contract::SCHEMA_VERSION,
                turn_id: None,
                action_id: None,
                seq: None,
                payload: serde_json::json!({"command_id": id, "result": {"lines": held}})
                    .as_object()
                    .cloned()
                    .unwrap_or_default(),
            };
            outgoing = self.app.on_line(Line::Session(answer));
            // The settle after the answer queues its own fetch into the
            // search's unsent lines, past what `on_line` returns: drain
            // them too, or an orphaned fetch blocks the wire forever.
            // With the scan due this drains alone and settles nothing.
            outgoing.extend(self.app.find_due(generation));
        }
        if outgoing.into_iter().next().is_some() {
            return Err("the search never settled".to_owned());
        }
        Ok((
            self.clock.now().saturating_duration_since(started),
            self.app.find_matches(),
        ))
    }

    /// A fresh absent search after the resize: the query matches nothing
    /// in any generated session, so a match, a cap, a failed fetch or
    /// an unsettled scan is an error, never a fast sample. Returns how
    /// long the complete zero-match scan took.
    fn search_absent(&mut self) -> Result<Duration, String> {
        const ABSENT: &str = "qqq-no-such-match";
        let (took, matches) = self.search(ABSENT)?;
        if matches != 0 {
            return Err(format!("the absent query matched {matches} times"));
        }
        match self.app.find_bar() {
            Some(bar) if bar.count == "no matches" => Ok(took),
            bar => Err(format!(
                "the absent search never completed: {:?}",
                bar.map(|bar| bar.count)
            )),
        }
    }

    /// The log's lines from `from_seq` to `to_seq`, both ends included:
    /// the fetch's inclusive range, found with `partition_point`, never
    /// by walking each log prefix. Sparse seqs are fine: entries below
    /// `from` are skipped and entries past `to` end the take.
    fn range_lines(&self, from: u64, to: u64) -> Result<Vec<Envelope>, String> {
        let start = self.log.partition_point(|(seq, _)| seq.0 < from);
        let mut held: Vec<Envelope> = Vec::new();
        for (_, line) in self
            .log
            .iter()
            .skip(start)
            .take_while(|(seq, _)| seq.0 <= to)
        {
            held.push(serde_json::from_str(line).map_err(|error| error.to_string())?);
        }
        Ok(held)
    }

    /// One frame: loads what it needs from the log and draws. Returns how
    /// long it took and whether it loaded a page. The frame lists what it
    /// needs once: each load settles and trims, so re-listing after every
    /// page would walk the whole stale set once per page. Loading from the
    /// snapshot settles the same pages in the same order; a load never
    /// needs a page the snapshot lacks. Each range loads under its own
    /// segment's session: ancestor and descendant logs share their seqs.
    fn frame(&mut self) -> Result<(Duration, bool), String> {
        let started = self.clock.now();
        let wanted = self.app.needs();
        let mut loaded = false;
        for (session, range) in &wanted {
            let from = self.log.partition_point(|(seq, _)| seq < range.start());
            let mut lines = Vec::new();
            for (_, line) in self
                .log
                .iter()
                .skip(from)
                .take_while(|(seq, _)| range.contains(seq))
            {
                let envelope: Envelope =
                    serde_json::from_str(line).map_err(|error| error.to_string())?;
                if envelope.session_id == *session {
                    lines.push(envelope);
                }
            }
            if lines.is_empty() {
                return Err(format!(
                    "the log holds no lines {}..={} for {}",
                    range.start().0,
                    range.end().0,
                    session.0
                ));
            }
            self.app.load(session, lines);
            loaded = true;
        }
        let mut buf = Buffer::empty(self.area);
        view::render(&self.app, self.area, &mut buf, None);
        self.most = self.most.max(self.app.pages().resident());
        Ok((self.clock.now().saturating_duration_since(started), loaded))
    }
}
