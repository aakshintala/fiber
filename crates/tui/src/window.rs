//! The window of history (`docs/tui.md`, "History and paging"): the cards
//! folded from the pages in the window, over the page index. No event is
//! kept: each is folded into its page's cards and dropped, and a page
//! outside the window keeps only its seq range and its counts. Each turn's
//! totals, which its ▣ line draws, are kept for the whole session.

use contract::events::EventKind;
use std::collections::HashSet;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use contract::events::{JobStarted, TurnCompleted, TurnOutcome, UsageRecorded};
use contract::{Envelope, GenerationId, JobId, Seq, SessionId};
use jiff::tz::TimeZone;
use ratatui::style::Modifier;
use ratatui::text::Line;

use crate::app::{Target, read};
use crate::format::{self, Spend};
use crate::mouse::TargetId;
use crate::pages::{Cut, Index};
use crate::rows::{RowText, Rows};
use crate::surface::Edges;
use crate::theme::{Role, style};
use crate::turn::opened::OPENED_LINES;
use crate::turn::{DrawSummary, Entry, Fold, Recipients, Row, Turn, target_id};

mod images;
mod live;
mod pins;
mod residency;

/// Where folding a page begins: its turn and step, the live fold's
/// continuation state, and descriptions only of earlier pages' jobs that
/// complete orphaned on it. Rendered asides stay in resident pages.
#[derive(Debug, Clone, Default)]
pub(crate) struct Seed {
    /// The summary of the page's first card.
    first: usize,
    /// The step its turn had reached, when the page begins inside a running
    /// turn.
    step: Option<u64>,
    /// The next page begins inside the same turn, with the text that ends
    /// this page's last group.
    cut: bool,
    /// The page's last card piece goes on as the next page's first: it
    /// draws no bottom edge (`docs/tui.md`, "History and paging").
    joins_next: bool,
    /// The page's first card piece goes on from the page before: it draws
    /// no top edge (`docs/tui.md`, "History and paging").
    joins_previous: bool,
    /// The next target id.
    next: usize,
    /// Whether a new group starts with its ledger open.
    ledgers: bool,
    /// The context size an automatic compaction runs at.
    trigger_at: Option<u64>,
    /// The last `fiber_exited` carried `suspended_on`.
    suspended: bool,
    /// Descriptions of jobs that ended stopped or orphaned on this
    /// page, set once the page closes.
    carried: HashMap<String, String>,
    /// Detached job IDs carried into this page from the preceding fold.
    detached: HashSet<String>,
    /// The live durations of the page's groups, in order: a reload folds
    /// the page's durable lines only, without the ephemeral lines that
    /// timed them.
    spans: Vec<(u64, u64)>,
    /// The replies the page streamed that no `text_completed` supplied,
    /// set once the page closes: a reload folds the page's durable lines
    /// only, which hold no deltas, so these put back what was shown.
    streamed: Vec<Streamed>,
}

/// One reply's text as it streamed, with the turn of its page it belongs
/// to: what an interrupted or failed model call showed before it ended.
#[derive(Debug, Clone)]
struct Streamed {
    /// The turn's position among the page's turns.
    turn: usize,
    action: String,
    text: String,
}

impl Seed {
    /// The seed a page opening on `open`'s cards starts from: its turn and
    /// step, and the fold's continuation state.
    fn live(first: usize, step: Option<u64>, open: &Part) -> Self {
        let (next, ledgers, trigger_at, suspended) = open.fold.seed_continuation();
        Self {
            first,
            step,
            cut: false,
            joins_next: false,
            joins_previous: false,
            next,
            ledgers,
            trigger_at,
            suspended,
            carried: HashMap::new(),
            detached: open.fold.detached_jobs(),
            spans: Vec::new(),
            streamed: Vec::new(),
        }
    }
}

/// One page's cards: the turns from summary `first` on.
#[derive(Debug, Clone)]
pub(crate) struct Part {
    first: usize,
    turns: Vec<Turn>,
    fold: Fold,
    aside_start: usize,
    /// The page's last card piece goes on as the next page's first: it
    /// draws no bottom edge (`docs/tui.md`, "History and paging").
    joins_next: bool,
    /// The page's first card piece goes on from the page before: it draws
    /// no top edge (`docs/tui.md`, "History and paging").
    joins_previous: bool,
    /// The streamed replies a reload has yet to put back.
    streamed: Vec<Streamed>,
}

impl Part {
    /// The cards a page seeded with `seed` begins with.
    fn seeded(seed: Seed) -> Self {
        Self {
            first: seed.first,
            turns: seed.step.map(Turn::part).into_iter().collect(),
            fold: Fold::seeded(
                seed.next,
                seed.ledgers,
                seed.trigger_at,
                seed.suspended,
                seed.carried,
                seed.detached,
            ),
            aside_start: 0,
            joins_next: false,
            joins_previous: seed.joins_previous,
            streamed: seed.streamed,
        }
    }

    /// The replies streamed here that no `text_completed` supplied.
    fn streamed_replies(&self) -> Vec<Streamed> {
        let mut out = Vec::new();
        for (turn, card) in self.turns.iter().enumerate() {
            for (action, text) in card.streamed_only() {
                out.push(Streamed { turn, action, text });
            }
        }
        out
    }

    /// Streams the text a reload lacks back into the open turn, before the
    /// line that ends what showed it: `action`'s `assistant_message_completed`,
    /// or with none, the turn's `turn_completed`.
    fn restore_streamed(&mut self, action: Option<&str>) {
        let Some(turn) = self.turns.len().checked_sub(1) else {
            return;
        };
        let (due, rest): (Vec<Streamed>, Vec<Streamed>) = std::mem::take(&mut self.streamed)
            .into_iter()
            .partition(|streamed| {
                streamed.turn == turn && action.is_none_or(|action| streamed.action == action)
            });
        self.streamed = rest;
        for streamed in due {
            if let Some(card) = self.turns.last_mut() {
                card.text_delta(&streamed.action, &streamed.text, &mut self.fold);
            }
        }
    }
}

fn call_paths(part: &Part) -> CallPaths {
    part.turns
        .iter()
        .flat_map(Turn::groups)
        .flat_map(|group| group.calls())
        .filter(|call| matches!(call.name.as_str(), "read" | "edit" | "write"))
        .filter_map(|call| {
            let path = call.arguments.get("path")?.as_str()?;
            Some((Target::Call(call.id), path.to_owned()))
        })
        .collect()
}

/// One turn's totals for its ▣ line, kept for the whole session.
#[derive(Debug, Clone, Default)]
struct Summary {
    started: u64,
    step: u64,
    calls: u64,
    /// Its usage, late lines and delegates' copies included.
    spend: Spend,
    ended: Option<(TurnCompleted, u64)>,
    /// A resume cut the turn short, at the resume's time.
    cut: Option<u64>,
    /// The page holding its `turn_completed`.
    closed_on: usize,
}

impl Summary {
    /// The ▣ line, once the turn has ended.
    fn closing(&self) -> Option<Line<'static>> {
        self.ended.as_ref().map(|(done, ts)| {
            let head = match done.outcome {
                TurnOutcome::Completed => "▣ completed",
                TurnOutcome::Interrupted => "▣ interrupted",
                TurnOutcome::Failed => "▣ failed",
            };
            let ms = ts.saturating_sub(self.started);
            Line::raw(format::closing(head, ms, self.calls, &self.spend.usage()))
        })
    }
}

/// A candidate cut's two outcomes: the open page as it was before the
/// step, and the new page's cards from the step on.
#[derive(Debug)]
struct Pending {
    before: Part,
    next: Part,
    seed: Seed,
}

/// What folding one line into a page's cards did.
#[derive(Debug)]
pub(crate) enum Folded {
    /// Changed no card.
    Nothing,
    /// Changed a card.
    Changed,
    /// `turn_started`: a new card.
    Started,
    /// `step_started` in the running turn.
    Stepped,
    /// `tool_call_requested` joined the running turn.
    Called,
    /// `turn_completed`, and whether it closed the running card.
    Ended(TurnCompleted, bool),
    /// `fiber_started` resumed closed the running card as cut short.
    CutShort,
}

impl Folded {
    /// Whether a card changed.
    fn changed(&self) -> bool {
        match self {
            Self::Changed | Self::Started | Self::Called | Self::CutShort => true,
            Self::Ended(_, closed) => *closed,
            Self::Nothing | Self::Stepped => false,
        }
    }
}

/// What one live line did: whether a card changed, and whether a turn now
/// runs when that changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Applied {
    pub(crate) changed: bool,
    pub(crate) busy: Option<bool>,
}

type TurnRanges = Vec<(usize, Range<usize>)>;
/// File paths of the calls in a page's own fold, keyed by their section target.
pub(crate) type CallPaths = Vec<(Target, String)>;
type DrawData = (Vec<Row>, Vec<RowText>, FocusItems, TurnRanges);

/// The row pinned to the conversation's top row: the header's line as
/// the shown pass drew it, its target and its first wrapped row in the
/// whole conversation (`docs/tui.md`, "Tool groups and the ledger").
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Pin {
    pub(crate) line: Line<'static>,
    pub(crate) target: Target,
    pub(crate) row: usize,
}

/// The lines shown from a row on: the first shown page's first row, each
/// line with its rows and click target, and the turn ranges in those lines.
/// A page not loaded is one blank line of its rows.
#[derive(Debug)]
pub(crate) struct Shown {
    pub(crate) first: usize,
    pub(crate) lines: Vec<(Line<'static>, usize, Option<Target>)>,
    /// Each shown line's row text, one per line: skip, tail, join and
    /// click ranges travel with the cells, so the paint reads drawn text
    /// without rerendering. A page not loaded lends plain rows.
    pub(crate) texts: Vec<RowText>,
    pub(crate) turns: TurnRanges,
    /// The spinning marks drawn, each a line's index and its cell's
    /// column (`docs/tui.md`, "The working line").
    pub(crate) spins: Vec<SpinMark>,
    /// The animated items drawn, each a line's index and its key
    /// (`docs/tui.md`, "Animation"): only lines in range expose tags,
    /// so an offscreen item never marks.
    pub(crate) anims: Vec<AnimMark>,
    /// The pinned header, when the top row sits inside opened content.
    pub(crate) pin: Option<Pin>,
}

/// A spinning mark: a line's index in [`Shown::lines`] and its cell's
/// column in that line.
type SpinMark = (usize, u16);

/// An animated mark: a line's index in [`Shown::lines`] and its item's
/// key in the animation schedule.
type AnimMark = (usize, crate::ext::anim::AnimKey);

/// What a page draws: as shown, or with every section open for the
/// search (`docs/tui.md`, "Search": every match is counted at once).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Draw {
    /// As shown: a closed section draws its own line only.
    Shown,
    /// Count built-in Markdown rows without constructing them.
    Count,
    /// Every collapsible body draws, open or not.
    AllOpen,
}

/// A focus stop's row, height and stable id across paging.
type FocusItems = Vec<(usize, usize, TargetId)>;

/// A `!` or `!!` run's live row: the head it opened with and the newest
/// output it streamed. Once the run ends the row holds its ending and
/// these empty.
#[derive(Debug, Clone)]
struct ShellRun {
    /// The run's slot in [`Pages::shells`].
    slot: usize,
    head: String,
    output: String,
}

impl ShellRun {
    fn new(slot: usize, head: String) -> Self {
        Self {
            slot,
            head,
            output: String::new(),
        }
    }

    /// The row's text while it runs: the head, then the output so far
    /// with trailing whitespace dropped.
    fn text(&self) -> String {
        let output = self.output.trim_end();
        if output.is_empty() {
            self.head.clone()
        } else {
            format!("{}\n{output}", self.head)
        }
    }
}

/// What ending a run's live row did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ended {
    /// The row was running and the ending replaced it.
    Replaced,
    /// The row had already ended; nothing changed.
    Already,
    /// No row has the id; the caller adds one.
    None,
}

/// The conversation: the page index, the cards of the resident pages, each
/// turn's totals and what the person opened.
#[derive(Debug)]
pub(crate) struct Pages {
    index: Index,
    /// One per page.
    seeds: Vec<Seed>,
    /// The closed pages' cards and what the dropped ones wait on.
    residency: residency::Residency,
    /// The open page's cards, always held.
    open: Part,
    pending: Option<Pending>,
    summaries: Vec<Summary>,
    /// The summary keeping each generation's usage, by its id, so a
    /// `usage_recorded` line finds its turn without walking every turn.
    generations: BTreeMap<GenerationId, usize>,
    /// The ledger default, the last Ctrl+O.
    fold: Fold,
    /// Shell output, placed after the number of turns in the page where it ran,
    /// and whether the run shows the output past its cap.
    shells: Vec<(usize, usize, String, bool)>,
    /// Where each page and turn-after keeps its shells, in insertion
    /// order: drawing a turn slot looks up its own bucket instead of
    /// walking every shell the session ever ran.
    shell_index: HashMap<(usize, usize), Vec<usize>>,
    /// The `!` and `!!` runs that have a command id, by id: where each
    /// draws and what it streamed. A row keeps its id after it ends, so a
    /// second ending finds it.
    shell_runs: BTreeMap<String, ShellRun>,
    /// The slots of the runs still running: they draw `running`.
    shells_running: BTreeSet<usize>,
    /// Whether each page's replies hold a Markdown table, `None` until
    /// the page is first counted: tables lay out at the render width, so
    /// their logical lines move with it and the search rescans them
    /// after a width change, while any other page keeps its matches.
    /// The answer survives the page's drop and reload, since dropping
    /// keeps it and counting sets it again.
    table: Vec<Option<bool>>,
    /// Focus stops by page, with row offsets within each page.
    focus: Vec<FocusItems>,
    /// Where each page's pieces start, by page: each row offset at
    /// which a piece drawn from another line's `seq` begins, with that
    /// `seq`. A row with no source, an edge or a gap, belongs to the
    /// piece above, and the first piece starts at the page's first row.
    /// Counting sets it with the rows, so it keeps their width.
    row_seqs: Vec<Vec<(usize, Seq)>>,
    /// A held landing's top, its segment's session with its `seq`
    /// and offset as [`Pages::seq_row`] takes them, kept while a
    /// dropped page waits to be counted at the width: its rows and
    /// pieces keep the old width until it loads, so each load finds
    /// the top again.
    anchor: Option<(SessionId, Seq, usize)>,
    /// What the person opened or closed since, by target.
    overrides: BTreeMap<Target, bool>,
    /// The session's images, one id per path (`docs/tui.md`, "Images").
    images: crate::image::Layout,
    width: u16,
    /// The zone the time of day under a prompt bubble shows
    /// (`docs/tui.md`, "Turns").
    pub(crate) zone: TimeZone,
    /// The rows of the open page's lines too wide for one row, by text, so
    /// counting it again after each line wraps only what changed.
    wrapped: HashMap<String, usize>,
    /// Whether the open page's recount waits for the batch's end, and
    /// whether one waits: a batch folds many lines, and its end counts
    /// the page once, not once per changed line.
    held: bool,
    dirty: bool,
    /// How many pages were counted again (tests only: whether a line
    /// re-counted its page).
    #[cfg(test)]
    pub(crate) recounts: usize,
    /// The renderer seam's shared state: the installed renderer, the
    /// pages' caches, and whether the screen reader drops every style.
    pub(crate) ext: crate::ext::Ext,
    halves: BTreeMap<SessionId, BTreeMap<String, String>>,
    /// Actual names currently known for senders in this conversation.
    session_names: Arc<HashMap<SessionId, String>>,
    /// The description of each job the stream started, as the latest
    /// `job_started` folded gave it: what a `delegate_message` row names.
    delegates: Delegates,
}

/// What a message call's recipient resolves against while a history page
/// folds: the held session names and the held delegate descriptions.
pub(crate) struct Resolve<'a> {
    pub(crate) sessions: &'a HashMap<SessionId, String>,
    pub(crate) held: &'a Delegates,
}

/// Each job's description and the stream position of the `job_started`
/// that gave it: the line's segment session and its `seq`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Delegates(HashMap<JobId, (String, SessionId, Option<Seq>)>);

impl Delegates {
    /// The `job_started` `envelope` carries, if it is one that parses.
    fn start(envelope: &Envelope) -> Option<JobStarted> {
        if envelope.kind() != EventKind::JobStarted {
            return None;
        }
        read!(envelope, JobStarted)
    }

    /// Notes a live line: a `job_started` replaces the held entry.
    fn note_live(&mut self, envelope: &Envelope) {
        if let Some(started) = Self::start(envelope) {
            self.0.insert(
                started.job_id,
                (
                    started.description,
                    envelope.session_id.clone(),
                    envelope.seq,
                ),
            );
        }
    }

    /// Notes a history line into this page-local overlay: a start with a
    /// `seq` is recorded when `held` has no entry for its job, or when
    /// `held`'s entry comes from the same segment with a lower `seq`. A
    /// held entry from another segment, or one with no `seq`, is never
    /// overtaken: folding goes newest segment first, so an entry already
    /// held is the newer one. A later line on the page replaces the
    /// overlay's own entry.
    fn note_page(&mut self, envelope: &Envelope, held: &Delegates) {
        let Some(seq) = envelope.seq else {
            return;
        };
        let Some(started) = Self::start(envelope) else {
            return;
        };
        let newer = held.0.get(&started.job_id).is_none_or(|(_, session, at)| {
            *session == envelope.session_id && at.is_some_and(|at| at < seq)
        });
        if newer {
            self.0.insert(
                started.job_id,
                (started.description, envelope.session_id.clone(), Some(seq)),
            );
        }
    }

    /// Keeps a kept page's overlay: each entry already passed the stream
    /// order rule, so it replaces the held one.
    fn merge(&mut self, page: Delegates) {
        self.0.extend(page.0);
    }

    /// Takes each of `older`'s entries this holds none for. The work is
    /// one step per entry of `older`.
    #[allow(
        clippy::iter_over_hash_type,
        reason = "insert-if-absent per key gives the same map in any order, and no order reaches a request"
    )]
    fn fill_from(&mut self, older: &Delegates) {
        for (job, entry) in &older.0 {
            self.0.entry(job.clone()).or_insert_with(|| entry.clone());
        }
    }

    /// The description held for `job`.
    pub(crate) fn get(&self, job: &JobId) -> Option<&str> {
        self.0
            .get(job)
            .map(|(description, _, _)| description.as_str())
    }
}

impl Pages {
    /// An empty conversation at `width`.
    pub(crate) fn new(width: u16) -> Self {
        let seed = Seed::default();
        Self {
            index: Index::default(),
            seeds: vec![seed.clone()],
            residency: residency::Residency::default(),
            open: Part::seeded(seed),
            pending: None,
            summaries: Vec::new(),
            generations: BTreeMap::new(),
            fold: Fold::default(),
            shells: Vec::new(),
            shell_index: HashMap::new(),
            shell_runs: BTreeMap::new(),
            shells_running: BTreeSet::new(),
            table: vec![None],
            focus: vec![Vec::new()],
            row_seqs: Vec::new(),
            anchor: None,
            overrides: BTreeMap::new(),
            images: crate::image::Layout::default(),
            width,
            zone: TimeZone::UTC,
            wrapped: HashMap::new(),
            held: false,
            dirty: false,
            #[cfg(test)]
            recounts: 0,
            ext: crate::ext::Ext::default(),
            halves: BTreeMap::new(),
            session_names: Arc::new(HashMap::new()),
            delegates: Delegates::default(),
        }
    }

    /// Empties the conversation; the ledger default and the zone stay.
    /// The image sizing stays too, while its ids go with the session.
    pub(crate) fn clear(&mut self) {
        let ledgers = self.fold.ledgers;
        let zone = self.zone.clone();
        let sizing = self.images.sizing;
        let handle = self.ext.handle;
        let flat = self.ext.flat;
        let session_names = Arc::clone(&self.session_names);
        *self = Self::new(self.width);
        self.session_names = session_names;
        self.fold.ledgers = ledgers;
        self.open.fold.ledgers = ledgers;
        self.zone = zone;
        self.images.sizing = sizing;
        // The install slot and the flag survive a clear; the cache
        // starts empty with the new pages.
        self.ext.handle = handle;
        self.ext.flat = flat;
    }

    /// Folds one live line into the open page and the turn's totals,
    /// cutting a page where the index says.
    pub(crate) fn apply(&mut self, envelope: &Envelope) -> Applied {
        self.note_images(envelope);
        let kind = envelope.kind();
        let action = envelope.action_id.as_ref();
        // A turn, step or session cut is decided before its line is
        // folded; the others once the fold says whether the line
        // showed. The session cut must come first, so a new segment's
        // first line never folds into the closed ancestor part.
        let early = matches!(
            kind,
            EventKind::TurnStarted | EventKind::StepStarted | EventKind::SessionStarted
        );
        let mut cut = Cut::None;
        // Before the cut closes the old session's page: it holds the line.
        if kind == EventKind::SessionStarted
            && envelope
                .payload
                .get("rewind")
                .is_some_and(|rewind| !rewind.is_null())
            && crate::turn::crash::drop_rewound_line(
                &mut self.open.turns,
                &mut self.open.fold,
                &envelope.session_id.0,
            )
        {
            self.index.invalidate(self.residency.len());
            self.count(self.residency.len());
        }
        if early && let Some(seq) = envelope.seq {
            cut = self
                .index
                .push(&envelope.session_id, seq, &kind, action, true);
            match cut {
                Cut::Here => self.close(),
                Cut::Candidate => self.pending = Some(self.candidate()),
                Cut::None | Cut::AtCandidate => {}
            }
        }
        self.delegates.note_live(envelope);
        let recipients = Recipients {
            sessions: &self.session_names,
            delegates: &self.delegates,
            page: None,
        };
        let mut pending_folded = None;
        if let Some(pending) = &mut self.pending {
            pending_folded = Some(fold(&mut pending.next, envelope, &recipients));
        }
        let folded = fold(&mut self.open, envelope, &recipients);
        if kind == EventKind::UsageRecorded {
            self.usage(envelope);
        }
        let folded = pending_folded
            .filter(|_| matches!(folded, Folded::Nothing))
            .unwrap_or(folded);
        let changed = folded.changed();
        if !early && let Some(seq) = envelope.seq {
            cut = self
                .index
                .push(&envelope.session_id, seq, &kind, action, changed);
        }
        if cut == Cut::AtCandidate {
            self.confirm();
        } else if !self.index.pending() {
            self.pending = None;
        }
        self.summarise(folded, envelope.ts);
        // Whether a turn runs is what the open card says: a resume closes
        // the card as cut short without a `turn_completed`, which the
        // totals below only learn through `CutShort`.
        let busy = Some(self.open.turns.last().is_some_and(Turn::is_open));
        // A folded line changes the open page's search text, whatever
        // follows: closing moves its cards, but the line stays on the
        // new open page. Counting may wait for the batch's end, but the
        // revision moves now, so a search never trusts a stale scan.
        if changed && kind != EventKind::UsageRecorded {
            self.index.invalidate(self.residency.len());
        }
        // A usage line counts the page holding its turn's ▣ line itself.
        if (changed && kind != EventKind::UsageRecorded) || cut != Cut::None {
            if self.held {
                // A batch folds many lines before it counts: the page is
                // marked, and the batch's end counts it once.
                self.dirty = true;
            } else {
                self.count(self.residency.len());
            }
        }
        self.rejoin();
        Applied { changed, busy }
    }

    /// Holds the open page's recount while a batch of hub lines folds.
    /// Closed pages still count at once: only the open page is
    /// recounted per line.
    pub(crate) fn hold(&mut self) {
        self.held = true;
    }

    /// Counts the open page once for the batch that folded, if one of
    /// its lines marked it, and releases the hold.
    pub(crate) fn flush(&mut self) {
        self.held = false;
        if self.dirty {
            self.dirty = false;
            self.count(self.residency.len());
        }
    }

    /// Whether the open page's recount waits for the batch's end.
    pub(crate) fn holding(&self) -> bool {
        self.held
    }

    /// The running turn's summary, if a turn runs: the last one while it
    /// has neither completed nor been cut short by a crash.
    fn running(&self) -> Option<usize> {
        let last = self.summaries.len().checked_sub(1)?;
        self.summaries
            .get(last)
            .filter(|summary| summary.ended.is_none() && summary.cut.is_none())
            .map(|_| last)
    }

    /// Keeps a live line's totals.
    fn summarise(&mut self, folded: Folded, ts: u64) {
        let at = self.residency.len();
        let running = self.running().and_then(|at| self.summaries.get_mut(at));
        match (folded, running) {
            (Folded::Started, _) => self.summaries.push(Summary {
                started: ts,
                ..Summary::default()
            }),
            (Folded::Stepped, Some(summary)) => summary.step = summary.step.saturating_add(1),
            (Folded::Called, Some(summary)) => summary.calls = summary.calls.saturating_add(1),
            (Folded::Ended(done, true), Some(summary)) => {
                summary.ended = Some((done, ts));
                summary.closed_on = at;
            }
            (Folded::CutShort, Some(summary)) => {
                summary.cut = Some(ts);
                summary.closed_on = at;
            }
            (
                Folded::Nothing
                | Folded::Changed
                | Folded::Stepped
                | Folded::Called
                | Folded::Ended(..)
                | Folded::CutShort,
                _,
            ) => {}
        }
    }

    /// `usage_recorded`: the turn holding its generation, else the running
    /// one, keeps it. A late line moves no row but its ▣ line's. The open
    /// page is counted again, at the batch's end while one folds; a closed
    /// page holding its cards only when that line's rows change, and
    /// otherwise, as a dropped page, it adds the difference.
    fn usage(&mut self, envelope: &Envelope) -> Folded {
        let Some(line) = read!(envelope, UsageRecorded) else {
            return Folded::Nothing;
        };
        crate::work::add(|work| work.usage_summaries += 1);
        let Some(at) = self
            .generations
            .get(&line.generation_id)
            .copied()
            .or_else(|| self.running())
        else {
            return Folded::Nothing;
        };
        let Some(summary) = self.summaries.get_mut(at) else {
            return Folded::Nothing;
        };
        let width = self.width;
        // The ▣ line draws at the card's inner width, split by the same
        // rule, so its count and its rows cannot drift apart
        // (`docs/tui.md`, "Turns"). The lines themselves compare, not
        // only their counts: a late line with equal rows still moves the
        // search revision when its text changed.
        let before = summary.closing();
        let generation = line.generation_id.clone();
        summary.spend.record(None, line);
        let after = summary.closing();
        let rows = |line: Option<&Line<'static>>| {
            line.map(|line| crate::rows::fitted(line, crate::surface::inset(width)))
        };
        let page = summary.closed_on;
        self.generations.insert(generation, at);
        if before != after {
            self.index.invalidate(page);
        }
        if let (Some(before), Some(after)) = (before, after) {
            let before_rows = rows(Some(&before));
            let after_rows = rows(Some(&after));
            let open = page == self.residency.len();
            if open && self.held {
                self.dirty = true;
            } else if (open || before_rows != after_rows) && self.part(page).is_some() {
                self.count(page);
            } else if let Some(held) = self.index.pages().get(page).map(|page| page.rows) {
                let rows = held
                    .saturating_sub(before_rows.unwrap_or(0))
                    .saturating_add(after_rows.unwrap_or(0));
                self.index.set_rows(page, rows);
            }
        }
        Folded::Changed
    }

    /// Closes the open page at a `turn_started`.
    fn close(&mut self) {
        let seed = Seed::live(self.summaries.len(), None, &self.open);
        self.pending = None;
        let at = self.residency.len();
        let mut part = std::mem::replace(&mut self.open, Part::seeded(seed.clone()));
        self.open.fold.carry_from(&mut part.fold);
        let spans = group_spans(&part);
        let streamed = part.streamed_replies();
        if let Some(closing) = self.seeds.get_mut(at) {
            closing.spans = spans;
            closing.streamed = streamed;
            closing.carried = part.fold.take_carried();
        }
        self.residency.push(part);
        self.seeds.push(seed);
        self.focus.push(Vec::new());
        self.table.push(None);
        // Closing moves the carried descriptions off the page, so its
        // text may differ from what the search scanned: it scans again.
        self.index.invalidate(at);
        self.count(at);
    }

    /// A candidate cut at a `step_started` not yet folded.
    fn candidate(&self) -> Pending {
        let seed = match self.running() {
            Some(at) => Seed::live(
                at,
                self.summaries.get(at).map(|summary| summary.step),
                &self.open,
            ),
            None => Seed::live(self.summaries.len(), None, &self.open),
        };
        let mut next = Part::seeded(seed.clone());
        next.fold.carry_copy(&self.open.fold);
        Pending {
            before: self.open.clone(),
            next,
            seed,
        }
    }

    /// The candidate's step opened with text: the open page as it was
    /// before the step closes, and the step's cards open the next.
    fn confirm(&mut self) {
        let Some(Pending {
            mut before,
            mut next,
            mut seed,
        }) = self.pending.take()
        else {
            return;
        };
        if let Some(card) = before.turns.last_mut() {
            card.end_group();
        }
        let at = self.residency.len();
        let spans = group_spans(&before);
        // Whether the cut card's pieces drew, from the rows the pieces
        // draw, never from entries: an entry can draw nothing
        // (`docs/tui.md`, "History and paging"). The page before the cut
        // is closed and never folds another line, so whether its last
        // piece drew is final here.
        let before_drew = before.turns.last().map(|card| {
            let mut scratch = Rows::count_only();
            card.rows(
                self.wrap_width(),
                &self.zone,
                Edges::BOTH,
                &self.images,
                &mut scratch,
            )
            .last
        });
        let next_drew = next.turns.first().map(|card| {
            let mut scratch = Rows::count_only();
            card.rows(
                self.wrap_width(),
                &self.zone,
                Edges::BOTH,
                &self.images,
                &mut scratch,
            )
            .first
        });
        let joins = before_drew.unwrap_or(false) && next_drew.unwrap_or(false);
        next.joins_previous = before_drew.unwrap_or(false);
        seed.joins_previous = before_drew.unwrap_or(false);
        before.joins_next = joins;
        if let Some(closing) = self.seeds.get_mut(at) {
            closing.cut = true;
            closing.spans = spans;
            closing.streamed = before.streamed_replies();
            closing.carried = before.fold.take_carried();
            closing.joins_next = joins;
        }
        // The next page took its copy of the open jobs at the candidate:
        // the closed page keeps none of their descriptions.
        Fold::default().carry_from(&mut before.fold);
        self.residency.push(before);
        self.seeds.push(seed);
        self.focus.push(Vec::new());
        self.table.push(None);
        self.open = next;
        self.fold.ledgers = self.open.fold.ledgers;
        // Ending the cut group, joining the edges and moving the carried
        // descriptions may all change the closed page's text: it scans
        // again, while the new open page is fresh and unscanned.
        self.index.invalidate(at);
        self.count(at);
    }

    /// While the open page goes on from the page before and that page
    /// still draws its bottom edge, draws the open page's first turn
    /// again: once its first piece draws, the edge comes off, so the
    /// pages joined draw what one fold draws (`docs/tui.md`, "History
    /// and paging"). A piece never goes from rows back to none, so the
    /// flag only ever turns true once.
    fn rejoin(&mut self) {
        let open = self.residency.len();
        if !self.open.joins_previous {
            return;
        }
        let Some(before) = open.checked_sub(1) else {
            return;
        };
        if self.seeds.get(before).is_some_and(|seed| seed.joins_next) {
            return;
        }
        let drew = self.open.turns.first().map(|card| {
            let mut scratch = Rows::count_only();
            card.rows(
                self.wrap_width(),
                &self.zone,
                Edges::BOTH,
                &self.images,
                &mut scratch,
            )
            .first
        });
        if !drew.unwrap_or(false) {
            return;
        }
        if let Some(seed) = self.seeds.get_mut(before) {
            seed.joins_next = true;
        }
        if let Some(part) = self.residency.slot_mut(before) {
            part.joins_next = true;
            self.count(before);
        } else if let Some(rows) = self.index.pages().get(before).map(|page| page.rows) {
            self.index.set_rows(before, rows.saturating_sub(1));
        }
    }

    /// Folds fetched durable lines into the closed pages that hold them,
    /// each window's lines into its own segment's pages, from each page's
    /// seed, and counts their rows: every line in a page shares its
    /// session, and no page spans a continuation point. The open page is
    /// never folded again: it holds the live fold. Session state is the
    /// app's, so nothing here touches it.
    pub(crate) fn load(&mut self, session: &SessionId, lines: &[Envelope]) {
        let mut folding: Option<(usize, Vec<&Envelope>)> = None;
        for line in lines {
            self.note_images(line);
            let Some(at) = line.seq.and_then(|seq| self.index.page_of(session, seq)) else {
                continue;
            };
            if at >= self.residency.len() {
                continue;
            }
            if folding.as_ref().is_none_or(|(page, _)| *page != at) {
                if let Some((page, group)) = folding.take()
                    && let Some(overlay) = self.residency.load(
                        page,
                        &group,
                        &self.seeds,
                        &self.overrides,
                        &Resolve {
                            sessions: &self.session_names,
                            held: &self.delegates,
                        },
                    )
                {
                    self.delegates.merge(overlay);
                    self.count(page);
                }
                folding = Some((at, Vec::new()));
            }
            if let Some((_, group)) = &mut folding {
                group.push(line);
            }
        }
        if let Some((page, group)) = folding.take()
            && let Some(overlay) = self.residency.load(
                page,
                &group,
                &self.seeds,
                &self.overrides,
                &Resolve {
                    sessions: &self.session_names,
                    held: &self.delegates,
                },
            )
        {
            self.delegates.merge(overlay);
            self.count(page);
        }
    }

    /// Closed page `at` folded from its seed and drawn with every section
    /// open, kept nowhere: what the search scans on a dropped page
    /// (`docs/tui.md`, "History and paging": search renders each page
    /// to text and keeps only its matches). `None` for the open page,
    /// which holds the live fold, and for an unknown one.
    #[cfg(test)]
    pub(crate) fn fold_text(
        &self,
        at: usize,
        lines: &[Envelope],
    ) -> Option<(Vec<Row>, Vec<RowText>)> {
        self.fold_text_turns(at, lines)
            .map(|(rows, texts, _, _)| (rows, texts))
    }

    /// A scratch draw and its turn ranges from the same draw.
    pub(crate) fn fold_text_turns(
        &self,
        at: usize,
        lines: &[Envelope],
    ) -> Option<(Vec<Row>, Vec<RowText>, TurnRanges, CallPaths)> {
        let part = self.residency.refold(
            at,
            lines,
            &self.seeds,
            &self.overrides,
            &Resolve {
                sessions: &self.session_names,
                held: &self.delegates,
            },
        )?;
        let (rows, texts, _, turns) = self.draw_data(at, &part, Draw::AllOpen);
        Some((rows, texts, turns, call_paths(&part)))
    }

    /// The page holding exactly `range` of `session` could not be
    /// loaded: it is not asked for again until the width changes. The
    /// seq lookup misses a page whose bounds the seq no longer falls
    /// in, while the range always resolves to the page `needs`
    /// yields.
    pub(crate) fn fail_range(&mut self, session: &SessionId, range: &RangeInclusive<Seq>) {
        self.residency.fail_range(session, range, &self.index);
    }

    /// The seq ranges to load, in order, each with its segment's session:
    /// the window's pages not resident, then the pages whose row counts
    /// are stale, then the pages a pending copy asked for. A page may be
    /// listed twice; once loaded, it is no longer needed.
    pub(crate) fn needs(&self, top: usize, height: usize) -> Vec<(SessionId, RangeInclusive<Seq>)> {
        self.residency.needs(top, height, &self.index)
    }

    /// Drops the cards of every closed page outside the window, keeping
    /// the pages a pending copy asked for until it runs.
    pub(crate) fn trim(&mut self, top: usize, height: usize) {
        let evicted = self.residency.trim(top, height, &self.index);
        for (at, session) in evicted {
            self.ext
                .cache
                .drop_page(crate::ext::cache::PageKey { session, index: at });
        }
    }

    /// How many pages the conversation holds, the open one included.
    pub(crate) fn page_count(&self) -> usize {
        self.seeds.len()
    }

    /// The first turn page `at` holds, if it holds one.
    pub(crate) fn page_first(&self, at: usize) -> Option<usize> {
        self.seeds.get(at).map(|seed| seed.first)
    }

    /// Whether the next page begins inside the same turn.
    pub(crate) fn page_cut(&self, at: usize) -> bool {
        self.seeds.get(at).is_some_and(|seed| seed.cut)
    }

    /// Keeps page `at` resident for one more pending copy.
    pub(crate) fn want(&mut self, at: usize) {
        self.residency.want(at);
    }

    /// One pending copy lets page `at` go; it drops with the window once
    /// no copy keeps it.
    pub(crate) fn unwant(&mut self, at: usize) {
        self.residency.unwant(at);
    }

    /// The width rows wrap at.
    pub(crate) fn wrap_width(&self) -> u16 {
        self.width
    }

    /// Whether page `at`'s load failed since the width last changed.
    /// Only a closed page can fail: the open page holds the live fold
    /// and never loads, and an unknown page holds nothing.
    pub(crate) fn page_failed(&self, at: usize) -> bool {
        if at >= self.residency.len() {
            return false;
        }
        self.residency.page_failed(at)
    }

    /// A resident page's rows and their texts as drawn now; `None` while
    /// it is dropped.
    pub(crate) fn page_text(&self, at: usize) -> Option<(Vec<Row>, Vec<RowText>)> {
        let part = self.part(at)?;
        let (rows, texts, _, _) = self.draw_data(at, part, Draw::Shown);
        Some((rows, texts))
    }

    /// A resident page's rows and texts drawn with every section open;
    /// `None` while it is dropped.
    #[cfg(test)]
    pub(crate) fn page_text_open(&self, at: usize) -> Option<(Vec<Row>, Vec<RowText>)> {
        self.page_text_open_turns(at)
            .map(|(rows, texts, _, _)| (rows, texts))
    }

    /// A resident all-open draw and its turn ranges from the same draw.
    pub(crate) fn page_text_open_turns(
        &self,
        at: usize,
    ) -> Option<(Vec<Row>, Vec<RowText>, TurnRanges, CallPaths)> {
        let part = self.part(at)?;
        let (rows, texts, _, turns) = self.draw_data(at, part, Draw::AllOpen);
        Some((rows, texts, turns, call_paths(part)))
    }

    /// Re-counts every page at `width`: a resident page in place, a dropped
    /// one once it is loaded again. A page whose replies hold a table, or
    /// whose sensitivity is still unknown, scans again: tables lay out at
    /// the render width, so their logical lines move with it. Any other
    /// page keeps the matches the search already holds.
    pub(crate) fn set_width(&mut self, width: u16) {
        if width == self.width {
            return;
        }
        // Every entry was validated at the old width: a changed page
        // width changes every derived row width with it.
        self.ext.cache.drop_entries();
        self.width = width;
        self.wrapped.clear();
        self.residency.on_width_change();
        for at in 0..=self.residency.len() {
            if self.table.get(at).copied().flatten().unwrap_or(true) {
                self.index.invalidate(at);
            }
        }
        self.recount();
    }

    /// Counts every resident page again, and marks every dropped one stale.
    pub(crate) fn recount(&mut self) {
        for at in 0..=self.residency.len() {
            if self.part(at).is_some() {
                self.count(at);
            } else {
                self.residency.mark_stale(at);
            }
        }
    }

    /// The session-half map the frame's notice seam reads, if loaded.
    pub(crate) fn halves_for(&self, session: &SessionId) -> Option<BTreeMap<String, String>> {
        self.halves.get(session).cloned()
    }

    /// Retains the latest complete half map and updates only its session's pages.
    pub(crate) fn record_halves(&mut self, session: &SessionId, halves: BTreeMap<String, String>) {
        self.halves.insert(session.clone(), halves);
        let matching: Vec<_> = self
            .index
            .pages()
            .iter()
            .enumerate()
            .filter_map(|(at, page)| (&page.session == session).then_some(at))
            .collect();
        for at in matching {
            if self.part(at).is_some() {
                self.count(at);
            } else {
                self.residency.mark_stale(at);
            }
        }
    }

    /// Records the event without interpreting eligibility in the terminal.
    pub(crate) fn record_extensions(&mut self, envelope: &Envelope) {
        if envelope.kind() == EventKind::ExtensionsLoaded
            && let Some(loaded) = envelope
                .payload
                .get("extensions")
                .and_then(serde_json::Value::as_array)
        {
            let halves = loaded
                .iter()
                .filter_map(|half| {
                    Some((
                        half.get("name")?.as_str()?.to_owned(),
                        half.get("version")?.as_str()?.to_owned(),
                    ))
                })
                .collect();
            self.record_halves(&envelope.session_id, halves);
        }
    }

    /// Whether the screen reader drops every style from the returned
    /// spans. No production caller yet: the screen-reader ticket wires
    /// it.
    #[allow(
        dead_code,
        reason = "no production caller until the screen-reader ticket wires it"
    )]
    pub(crate) fn set_flat(&mut self, flat: bool) {
        self.ext.flat = flat;
    }

    /// Opens or closes what `target` names on a resident page; false when
    /// none holds it. It stays so when its page is dropped and loaded.
    pub(crate) fn open(&mut self, target: &Target) -> bool {
        let at = self.residency.len();
        let resident = self
            .residency
            .resident_mut()
            .chain(std::iter::once((at, &mut self.open)));
        let mut found = None;
        for (at, part) in resident {
            let state = part
                .turns
                .iter_mut()
                .find_map(|card| card.toggle(*target))
                .or_else(|| {
                    part.fold
                        .asides
                        .iter_mut()
                        .map(|(_, aside)| aside)
                        .find_map(|aside| aside.toggle(*target))
                });
            if let Some(open) = state {
                found = Some((at, open));
                break;
            }
        }
        let Some((at, open)) = found else {
            return self.toggle_shell(target);
        };
        self.record(target, open, at);
        true
    }

    /// The slot of the run whose more row `target` names.
    fn shell_slot(&self, target: &Target) -> Option<usize> {
        let Target::Shell(slot) = target else {
            return None;
        };
        (*slot < self.shells.len()).then_some(*slot)
    }

    /// Opens a run's output past the cap, or closes it. The state lives
    /// with the run, never in the overrides: a dropped page loads it
    /// again as the run holds it. False when no run is named.
    fn toggle_shell(&mut self, target: &Target) -> bool {
        let Some(slot) = self.shell_slot(target) else {
            return false;
        };
        let Some((_, _, _, open)) = self.shells.get(slot) else {
            return false;
        };
        let open = !*open;
        self.set_shell(slot, open);
        true
    }

    /// Sets run `slot` open or closed, and recounts the page it drew on.
    fn set_shell(&mut self, slot: usize, open: bool) {
        let Some((page, _, _, state)) = self.shells.get_mut(slot) else {
            return;
        };
        *state = open;
        let page = *page;
        // The run's more row reads differently open, so the page's search
        // text changed with it.
        self.index.invalidate(page);
        self.count(page);
    }

    /// Opens what `target` names on resident pages and the pending parts,
    /// as [`Pages::open`] does but never closing: a search expanding the
    /// sections around its current match (`docs/tui.md`, "Search"). The
    /// override is recorded so a dropped page loads it open, and whether
    /// anything changed.
    pub(crate) fn force_open(&mut self, target: &Target) -> bool {
        let last = self.residency.len();
        let mut changed = false;
        for at in 0..=last {
            let found = if at == last {
                set(&mut self.open, target, true)
            } else {
                self.residency
                    .slot_mut(at)
                    .is_some_and(|part| set(part, target, true))
            };
            if found {
                self.record(target, true, at);
                changed = true;
            }
        }
        if !changed && let Some(slot) = self.shell_slot(target) {
            // A run's state lives with the run, so a dropped page loads
            // it open without an override.
            let closed = self.shells.get(slot).is_some_and(|(_, _, _, open)| !open);
            if closed {
                self.set_shell(slot, true);
            }
            return closed;
        }
        if !changed {
            // Nothing resident holds it, but a dropped page may: the
            // override still loads it open.
            self.overrides.insert(*target, true);
            if let Some(pending) = &mut self.pending {
                set(&mut pending.before, target, true);
                set(&mut pending.next, target, true);
            }
        }
        changed
    }

    /// Records what `target` names as `open`, sets it on the pending
    /// parts, and counts page `at`: what [`Pages::open`] and
    /// [`Pages::force_open`] share.
    fn record(&mut self, target: &Target, open: bool, at: usize) {
        self.overrides.insert(*target, open);
        if let Some(pending) = &mut self.pending {
            set(&mut pending.before, target, open);
            set(&mut pending.next, target, open);
        }
        self.count(at);
    }

    /// An empty conversation at this one's wrap width, zone, ledger
    /// default and image sizing; nothing else: no overrides, shells or
    /// summaries, and the open page's recount not held.
    pub(crate) fn fresh(&self) -> Pages {
        let mut fresh = Pages::new(self.width);
        fresh.fold.ledgers = self.fold.ledgers;
        fresh.open.fold.ledgers = self.fold.ledgers;
        fresh.zone = self.zone.clone();
        fresh.images.sizing = self.images.sizing;
        // The copy draws through the same install, with an empty cache
        // and the same flag.
        fresh.ext.handle = self.ext.handle;
        fresh.ext.flat = self.ext.flat;
        fresh.ext.cache = Arc::new(self.ext.cache.scratch_sharing_pending());
        fresh.halves = self.halves.clone();
        fresh.session_names = Arc::clone(&self.session_names);
        fresh.delegates = self.delegates.clone();
        fresh
    }

    /// Replaces sender labels and recounts resident pages whose visible text can change.
    pub(crate) fn set_session_labels(&mut self, names: Arc<HashMap<SessionId, String>>) {
        if *self.session_names == *names {
            return;
        }
        self.session_names = names;
        for at in 0..=self.residency.len() {
            self.index.invalidate(at);
        }
        self.recount();
    }

    /// What `target` names on the fold, by the identity that survives a
    /// refold: calls key on the call id, groups and thoughts on the
    /// action that made them, copy targets on their reply's ordinal
    /// with the block kept, images on their path, and `Login` as is. A
    /// target the fold lacks is dropped: notes, orphaned-job lines and
    /// rewind summaries carry no identity the fold can match, so they never
    /// carry.
    pub(crate) fn same_target(&self, target: Target, fold: &Pages) -> Option<Target> {
        match target {
            Target::Call(id) => self
                .call_action(id)
                .and_then(|action| fold.find_call(&action))
                .map(Target::Call),
            Target::CallView(id) => self
                .call_action(id)
                .and_then(|action| fold.find_call(&action))
                .map(Target::CallView),
            Target::Group(id) => self
                .group_key(id)
                .and_then(|key| fold.find_group(&key))
                .map(Target::Group),
            Target::Thought(id) => self
                .thought_action(id)
                .and_then(|action| fold.find_thought(&action))
                .map(Target::Thought),
            Target::Copy { reply, block } => self
                .reply_ordinal(reply)
                .and_then(|at| fold.reply_at(at))
                .map(|id| Target::Copy { reply: id, block }),
            Target::Image(id) => self
                .image(id)
                .and_then(|part| {
                    fold.images
                        .ids
                        .get(&(part.session.clone(), part.path.clone()))
                        .copied()
                })
                .map(Target::Image),
            Target::Shell(slot) => self.find_shell(slot, fold).map(Target::Shell),
            Target::Login => Some(Target::Login),
            Target::Note(_) | Target::Orphans(_) | Target::Summary(_) => None,
        }
    }

    /// The slot the fold gives run `slot`: the run with the same page,
    /// turn-after and text, counting equal runs in order. A slot moves
    /// when `carry_chain` prepends runs, so the number is no identity.
    fn find_shell(&self, slot: usize, fold: &Pages) -> Option<usize> {
        let key = |run: &(usize, usize, String, bool)| (run.0, run.1, run.2.clone());
        let run = key(self.shells.get(slot)?);
        let nth = self
            .shells
            .iter()
            .take(slot)
            .filter(|other| key(other) == run)
            .count();
        fold.shells
            .iter()
            .enumerate()
            .filter(|(_, other)| key(other) == run)
            .nth(nth)
            .map(|(at, _)| at)
    }

    /// Carries the preview's closed ancestor-segment runs into the fold
    /// front beside `carry_opens`: the index runs, their seeds and their
    /// resident cards move, and every position-keyed set shifts by the
    /// carried count. A dropped ancestor page loads again under its own
    /// session; the fold's own runs keep their keys and keep folding
    /// own-log lines after land. No page spans a continuation point. A
    /// preview with no ancestor runs carries nothing.
    pub(crate) fn carry_chain(&self, fold: &mut Pages) {
        let Some(attached) = self.index.pages().last().map(|page| page.session.clone()) else {
            return;
        };
        let len = self
            .index
            .pages()
            .iter()
            .take(self.residency.len())
            .take_while(|page| page.session != attached)
            .count();
        if len == 0 {
            return;
        }
        fold.delegates.fill_from(&self.delegates);
        // The summaries the carried pages draw: every summary a carried
        // seed or card names. Summaries are pushed in fold order, so the
        // carried ones are the prefix ending here.
        let mut summaries = 0;
        for at in 0..len {
            if let Some(seed) = self.seeds.get(at) {
                summaries = summaries.max(seed.first.saturating_add(1));
            }
            if let Some(part) = self.residency.part(at) {
                summaries = summaries.max(part.first.saturating_add(part.turns.len().max(1)));
            }
        }
        let summaries = summaries.min(self.summaries.len());
        fold.index.prepend_from(&self.index, len);
        fold.seeds.splice(..0, self.seeds.iter().take(len).cloned());
        for (_, part) in fold.residency.resident_mut() {
            part.first = part.first.saturating_add(summaries);
        }
        self.residency.carry_prefix_into(&mut fold.residency, len);
        fold.table.splice(..0, self.table.iter().take(len).cloned());
        fold.focus.splice(..0, self.focus.iter().take(len).cloned());
        fold.row_seqs
            .splice(..0, self.row_seqs.iter().take(len).cloned());
        for seed in fold.seeds.iter_mut().skip(len) {
            seed.first = seed.first.saturating_add(summaries);
        }
        fold.open.first = fold.open.first.saturating_add(summaries);
        if let Some(pending) = fold.pending.as_mut() {
            pending.before.first = pending.before.first.saturating_add(summaries);
            pending.next.first = pending.next.first.saturating_add(summaries);
        }
        fold.summaries
            .splice(..0, self.summaries.iter().take(summaries).cloned());
        for summary in fold.summaries.iter_mut().skip(summaries) {
            summary.closed_on = summary.closed_on.saturating_add(len);
        }
        for id in fold.generations.values_mut() {
            *id = id.saturating_add(summaries);
        }
        for (generation, id) in &self.generations {
            if *id < summaries {
                fold.generations.entry(generation.clone()).or_insert(*id);
            }
        }
        let mut shells: Vec<(usize, usize, String, bool)> = self
            .shells
            .iter()
            .filter(|(page, _, _, _)| *page < len)
            .cloned()
            .collect();
        // The carried runs keep their ids and their running state under
        // their new slots, and the fold's follow them. An id the carried
        // pages hold already stays theirs alone: its row in the fold does
        // not run, so one id never draws as running twice.
        let mut slots = HashMap::new();
        let mut carried = 0;
        for (at, (page, ..)) in self.shells.iter().enumerate() {
            if *page < len {
                slots.insert(at, carried);
                carried += 1;
            }
        }
        let mut runs: BTreeMap<String, ShellRun> = BTreeMap::new();
        let mut running: BTreeSet<usize> = BTreeSet::new();
        for (id, run) in &self.shell_runs {
            if let Some(slot) = slots.get(&run.slot) {
                runs.insert(
                    id.clone(),
                    ShellRun {
                        slot: *slot,
                        ..run.clone()
                    },
                );
                if self.shells_running.contains(&run.slot) {
                    running.insert(*slot);
                }
            }
        }
        for (id, run) in &fold.shell_runs {
            if !runs.contains_key(id) {
                let slot = run.slot.saturating_add(carried);
                runs.insert(
                    id.clone(),
                    ShellRun {
                        slot,
                        ..run.clone()
                    },
                );
                if fold.shells_running.contains(&run.slot) {
                    running.insert(slot);
                }
            }
        }
        fold.shell_runs = runs;
        fold.shells_running = running;
        shells.extend(fold.shells.iter().map(|(page, after, text, open)| {
            (
                page.saturating_add(len),
                after.saturating_add(summaries),
                text.clone(),
                *open,
            )
        }));
        fold.shell_index.clear();
        for (slot, (page, after, _, _)) in shells.iter().enumerate() {
            fold.shell_index
                .entry((*page, *after))
                .or_default()
                .push(slot);
        }
        fold.shells = shells;
        // Asides queue behind their turn, so their turn-after moves with
        // the summaries: the open and pending folds only, since a reload
        // seeds a closed page's fold without any.
        for (turn, _) in fold.open.fold.asides.iter_mut() {
            *turn = turn.saturating_add(summaries);
        }
        if let Some(pending) = fold.pending.as_mut() {
            for (turn, _) in pending.before.fold.asides.iter_mut() {
                *turn = turn.saturating_add(summaries);
            }
            for (turn, _) in pending.next.fold.asides.iter_mut() {
                *turn = turn.saturating_add(summaries);
            }
        }
        // The chain keeps one id per `(session, path)`: each carried
        // part re-notes under its own segment, so the same path in two
        // segments keeps two ids.
        for part in self.images.parts.values() {
            fold.images.note(part);
        }
    }

    /// Carries what the person opened into the fold before the swap: the
    /// ledger default, then each override the fold resolves. A target
    /// the fold lacks is dropped, and the fold counts once at the end.
    pub(crate) fn carry_opens(&self, fold: &mut Pages) {
        if self.fold.ledgers != fold.fold.ledgers {
            fold.set_ledgers(self.fold.ledgers);
        }
        for (target, open) in &self.overrides {
            let Some(resolved) = self.same_target(*target, fold) else {
                continue;
            };
            for part in fold.resident_mut() {
                set(part, &resolved, *open);
            }
            fold.overrides.insert(resolved, *open);
        }
        fold.recount();
    }

    /// Every resident part and the pending pair, for opening what
    /// `carry_opens` resolved.
    fn resident_mut(&mut self) -> impl Iterator<Item = &mut Part> {
        let pending = self
            .pending
            .iter_mut()
            .flat_map(|pending| [&mut pending.before, &mut pending.next]);
        self.residency
            .resident_mut()
            .map(|(_, part)| part)
            .chain(std::iter::once(&mut self.open))
            .chain(pending)
    }

    /// The call id of the call `id` names, anywhere resident.
    fn call_action(&self, id: usize) -> Option<String> {
        self.calls()
            .find(|(at, _)| *at == id)
            .map(|(_, action)| action)
    }

    /// The id the fold gives the call `action` names, if it folds it.
    fn find_call(&self, action: &str) -> Option<usize> {
        self.calls()
            .find(|(_, name)| name == action)
            .map(|(id, _)| id)
    }

    /// Every resident call's id and call id.
    fn calls(&self) -> impl Iterator<Item = (usize, String)> {
        self.turns().flat_map(|turn| {
            turn.groups().flat_map(|group| {
                group.sections.iter().flat_map(|section| {
                    section
                        .calls
                        .iter()
                        .map(|call| (call.id, call.action.clone()))
                })
            })
        })
    }

    /// The key of the group `id` names, anywhere resident.
    fn group_key(&self, id: usize) -> Option<String> {
        self.turns()
            .flat_map(Turn::groups)
            .filter_map(|group| group.key.clone())
            .find(|key| target_id(key) == id)
    }

    /// The id the fold gives the group `key` names, if it folds it.
    fn find_group(&self, key: &str) -> Option<usize> {
        self.turns()
            .flat_map(Turn::groups)
            .filter_map(|group| group.key.as_deref())
            .find(|name| *name == key)
            .map(target_id)
    }

    /// Every resident thought's id and action, in fold order.
    fn thoughts(&self) -> impl Iterator<Item = (usize, String)> {
        self.turns()
            .flat_map(Turn::groups)
            .flat_map(|group| {
                group
                    .sections
                    .iter()
                    .flat_map(|section| section.thoughts.iter())
            })
            .map(|thought| (thought.id, thought.action.clone()))
    }

    /// The action of the thought `id` names, anywhere resident.
    fn thought_action(&self, id: usize) -> Option<String> {
        self.thoughts()
            .find(|(at, _)| *at == id)
            .map(|(_, action)| action)
    }

    /// The id the fold gives the thought `action` names, if it folds it.
    fn find_thought(&self, action: &str) -> Option<usize> {
        self.thoughts()
            .find(|(_, name)| name == action)
            .map(|(id, _)| id)
    }

    /// The ordinal of the reply `id` names among the resident replies.
    fn reply_ordinal(&self, id: usize) -> Option<usize> {
        self.replies().position(|at| at == id)
    }

    /// The id of the `at`th resident reply, if one folds that far.
    fn reply_at(&self, at: usize) -> Option<usize> {
        self.replies().nth(at)
    }

    /// Every resident reply's copy-target id, in fold order.
    fn replies(&self) -> impl Iterator<Item = usize> {
        self.turns().flat_map(|turn| {
            turn.entries.iter().filter_map(|entry| match entry {
                Entry::Reply { reply, .. } => Some(reply.id()),
                Entry::Steer(_)
                | Entry::Group(_)
                | Entry::Aside(_)
                | Entry::Band(_)
                | Entry::Answers(_)
                | Entry::Message(_) => None,
            })
        })
    }

    /// The path of the image `id` names, if it drew.
    /// Every resident turn, closed pages first.
    fn turns(&self) -> impl Iterator<Item = &Turn> {
        let pending = self
            .pending
            .as_ref()
            .into_iter()
            .flat_map(|pending| [&pending.before, &pending.next]);
        self.residency
            .resident()
            .map(|(_, part)| part)
            .chain(std::iter::once(&self.open))
            .chain(pending)
            .flat_map(|part| part.turns.iter())
    }

    /// Ctrl+O: closes every ledger when all on the resident pages are open,
    /// else opens them all, and sets the default the dropped pages and
    /// groups made later take. The dropped pages are counted again.
    pub(crate) fn toggle_ledgers(&mut self) {
        let open = {
            let mut ledgers = self
                .residency
                .resident()
                .map(|(_, part)| part)
                .chain(std::iter::once(&self.open))
                .flat_map(|part| part.turns.iter())
                .flat_map(Turn::groups)
                .filter(|group| group.has_ledger())
                .peekable();
            if ledgers.peek().is_none() {
                !self.fold.ledgers
            } else {
                !ledgers.all(|group| group.open)
            }
        };
        self.set_ledgers(open);
    }

    /// Sets the ledger default, the dropped seeds and every resident
    /// group, dropping group overrides; the dropped pages take it on
    /// load. Counts every resident page again.
    fn set_ledgers(&mut self, open: bool) {
        self.fold.ledgers = open;
        self.open.fold.ledgers = open;
        for seed in &mut self.seeds {
            seed.ledgers = open;
        }
        if let Some(pending) = &mut self.pending {
            pending.seed.ledgers = open;
        }
        self.overrides
            .retain(|target, _| !matches!(target, Target::Group(_)));
        let pending = self
            .pending
            .iter_mut()
            .flat_map(|pending| [&mut pending.before, &mut pending.next]);
        for part in self
            .residency
            .resident_mut()
            .map(|(_, part)| part)
            .chain(std::iter::once(&mut self.open))
            .chain(pending)
        {
            part.fold.ledgers = open;
            for group in part.turns.iter_mut().flat_map(Turn::groups_mut) {
                if group.has_ledger() {
                    group.open = open;
                }
            }
        }
        self.recount();
    }

    /// The lines drawing rows `[top, top + height)`, from the first page
    /// that draws one.
    pub(crate) fn shown(&self, top: usize, height: usize) -> Shown {
        let end = top.saturating_add(height);
        let mut first = None;
        let mut lines = Vec::new();
        let mut texts = Vec::new();
        let mut turns = Vec::new();
        let mut spins = Vec::new();
        let mut anims = Vec::new();
        let mut pin: Option<Pin> = None;
        let mut pin_done = false;
        let mut start = 0usize;
        for (at, page) in self.index.pages().iter().enumerate() {
            if start >= end {
                break;
            }
            let next = start.saturating_add(page.rows);
            if next > top {
                first.get_or_insert(start);
                // The first page drawing a visible row holds the top
                // row: every page before it ends at or before `top`,
                // and every later one starts past it. The pin is read
                // once, from that page alone.
                let top_page = !pin_done;
                pin_done = true;
                match self.part(at) {
                    Some(part) => {
                        let (rows, row_texts, _, page_turns) =
                            self.draw_data(at, part, Draw::Shown);
                        if top_page {
                            pin = self.pin_on_page(part, &rows, &row_texts, start, top);
                        }
                        let base = lines.len();
                        for (at, text) in row_texts.iter().enumerate() {
                            if let Some(col) = text.spin {
                                spins.push((base.saturating_add(at), col));
                            }
                        }
                        lines.extend(rows.into_iter().map(|(line, target)| {
                            let count = crate::view::rows(&line, self.width);
                            (line, count, target)
                        }));
                        // A line past the viewport exposes no tag: its
                        // item is off screen, so it never advances or
                        // asks.
                        let mut off = start;
                        for (at, text) in row_texts.iter().enumerate() {
                            let count = lines
                                .get(base.saturating_add(at))
                                .map(|(_, count, _)| *count)
                                .unwrap_or(0);
                            if off.saturating_add(count) > top
                                && off < end
                                && let Some(key) = text.anim.clone()
                            {
                                anims.push((base.saturating_add(at), key));
                            }
                            off = off.saturating_add(count);
                        }
                        texts.extend(row_texts);
                        turns.extend(
                            page_turns
                                .into_iter()
                                .map(|(turn, range)| (turn, base + range.start..base + range.end)),
                        );
                    }
                    None => {
                        // A page not loaded draws one blank line for its
                        // rows, with plain metadata: no click, no text.
                        lines.push((Line::default(), page.rows, None));
                        texts.push(RowText::plain());
                    }
                }
            }
            start = next;
        }
        Shown {
            first: first.unwrap_or(start),
            lines,
            texts,
            turns,
            spins,
            anims,
            pin,
        }
    }

    /// The pin for the top row on page `part`: the innermost `Group` or
    /// `Call` scope of the top row's own text. A `Group` pins only while
    /// its ledger is open; a `Call` pins exactly while its rows exist.
    /// The header is the first line on the page with the pin's target;
    /// none when the page is dropped or the header is not on it. A found
    /// header always sits above the top row: a section's header draws
    /// before its body ever opens its scope.
    fn pin_on_page(
        &self,
        part: &Part,
        rows: &[Row],
        texts: &[RowText],
        page_start: usize,
        top: usize,
    ) -> Option<Pin> {
        let mut offset = top.saturating_sub(page_start);
        let mut line_at = None;
        for (at, (line, _)) in rows.iter().enumerate() {
            let count = crate::view::rows(line, self.width);
            if offset < count {
                line_at = Some(at);
                break;
            }
            offset = offset.saturating_sub(count);
        }
        let at = line_at?;
        let scopes = texts.get(at)?.scopes.as_slice();
        let target = scopes
            .iter()
            .rev()
            .find(|target| {
                matches!(
                    target,
                    crate::app::Target::Group(_) | crate::app::Target::Call(_)
                )
            })
            .copied()?;
        if let crate::app::Target::Group(id) = target {
            let open = part
                .turns
                .iter()
                .flat_map(crate::turn::Turn::groups)
                .filter_map(|group| group.key.as_deref().map(|key| (key, group.open)))
                .any(|(key, open)| crate::turn::target_id(key) == id && open);
            if !open {
                return None;
            }
        }
        let mut header = None;
        for (at, (line, line_target)) in rows.iter().enumerate() {
            if *line_target == Some(target) {
                header = Some((at, line.clone()));
                break;
            }
        }
        let (header_at, line) = header?;
        let mut row = page_start;
        for (line, _) in rows.iter().take(header_at) {
            row = row.saturating_add(crate::view::rows(line, self.width));
        }
        Some(Pin { line, target, row })
    }

    /// Focus stops across the indexed conversation, even on dropped pages.
    pub(crate) fn focus_items(&self) -> FocusItems {
        let mut out = Vec::new();
        let mut start = 0usize;
        for (at, page) in self.index.pages().iter().enumerate() {
            if let Some(items) = self.focus.get(at) {
                out.extend(
                    items
                        .iter()
                        .map(|(row, height, id)| (start.saturating_add(*row), *height, *id)),
                );
            }
            start = start.saturating_add(page.rows);
        }
        out
    }

    /// The text of a turn's un-targeted rows on resident pages.
    pub(crate) fn turn_text(&self, turn: usize) -> Option<String> {
        let mut text = Vec::new();
        for (at, part) in self
            .residency
            .resident()
            .chain(std::iter::once((self.residency.len(), &self.open)))
        {
            let (rows, texts, _, turns) = self.draw_data(at, part, Draw::Shown);
            for (_, range) in turns.into_iter().filter(|(id, _)| *id == turn) {
                if let (Some(turn_rows), Some(turn_texts)) =
                    (rows.get(range.clone()), texts.get(range))
                {
                    // The rows with no target of their own, in logical
                    // text: decoration adds nothing, and a wrapped row
                    // joins its line (`docs/tui.md`, "Selection and
                    // copy"). A row with a target copies through its own
                    // stop.
                    let (kept, kept_texts): (Vec<Row>, Vec<RowText>) = turn_rows
                        .iter()
                        .zip(turn_texts)
                        .filter(|((_, target), _)| target.is_none())
                        .map(|(row, text)| (row.clone(), text.clone()))
                        .unzip();
                    text.extend(
                        crate::logical::logical(&kept, &kept_texts)
                            .into_iter()
                            .map(|logical| logical.text),
                    );
                }
            }
        }
        (!text.is_empty()).then(|| text.join("\n"))
    }

    /// The resident pages' lines, in order.
    pub(crate) fn rows(&self) -> Vec<Row> {
        let mut out = Rows::default();
        out.session_names = Arc::clone(&self.session_names);
        for (at, part) in self
            .residency
            .resident()
            .chain(std::iter::once((self.residency.len(), &self.open)))
        {
            self.draw(at, part, &mut out);
        }
        out.into_parts().0
    }

    /// The segment session and `seq` of the line whose piece draws
    /// conversation row `row`, and the row's offset in that piece: the
    /// piece starting at or above it on its page, else the page's first
    /// `seq` at offset 0. `None` past the last row or on a page with no
    /// line.
    pub(crate) fn row_seq(&self, row: usize) -> Option<(SessionId, Seq, usize)> {
        let (at, offset) = self.index.locate(row)?;
        let page = self.index.pages().get(at).filter(|page| page.lines > 0)?;
        let runs = self.row_seqs.get(at).map_or(&[][..], Vec::as_slice);
        let before = runs.partition_point(|(start, _)| *start <= offset);
        let (seq, off) = before
            .checked_sub(1)
            .and_then(|run| runs.get(run))
            .map_or((page.first_seq, 0), |(start, seq)| {
                (*seq, offset.saturating_sub(*start))
            });
        Some((page.session.clone(), seq, off))
    }

    /// The conversation row `offset` rows into the piece drawn from
    /// segment `session`'s `seq`'s line, kept within the piece; else the
    /// first row of the first piece after it on its page, else the
    /// page's first row. `None` when no page of the segment holds
    /// `seq`: ancestor and descendant logs both start at `Seq(0)`, so
    /// the row names its segment.
    /// No test pins `>` against `>=`
    /// below: the exact arm takes every `seq` a run starts at, so where
    /// the search runs `>=` matches `>` on every input.
    #[cfg_attr(false, mutants::skip)]
    pub(crate) fn seq_row(&self, session: &SessionId, seq: Seq, offset: usize) -> Option<usize> {
        let at = self.index.page_of(session, seq)?;
        let runs = self.row_seqs.get(at).map_or(&[][..], Vec::as_slice);
        let rows = self.index.pages().get(at).map_or(0, |page| page.rows);
        let exact = runs.iter().position(|(_, from)| *from == seq);
        let within = match exact {
            Some(run) => runs.get(run).map_or(0, |(start, _)| {
                let end = runs
                    .get(run.saturating_add(1))
                    .map_or(rows, |(end, _)| *end);
                start.saturating_add(offset.min(end.saturating_sub(start.saturating_add(1))))
            }),
            None => runs
                .iter()
                .find(|(_, from)| *from > seq)
                .map_or(0, |(start, _)| *start),
        };
        Some(self.index.start(at).saturating_add(within))
    }

    /// Holds a landing's top at its segment's session with its `seq`
    /// and `offset` until no dropped page waits to be counted at the
    /// width: [`Pages::anchored_row`] finds it again after each load.
    pub(crate) fn hold_anchor(&mut self, session: &SessionId, seq: Seq, offset: usize) {
        self.anchor = Some((session.clone(), seq, offset));
    }

    /// Releases the held pass's landing position.
    pub(crate) fn clear_anchor(&mut self) {
        self.anchor = None;
    }

    /// Whether a dropped page still waits to be counted at the width:
    /// the pass stays live while one is owed.
    pub(crate) fn stale_owed(&self) -> bool {
        self.residency.stale_owed()
    }

    /// The held anchor's row as the pages count now, as
    /// [`Pages::seq_row`] finds it under its segment's session; `None`
    /// with no anchor held. The anchor lets go once every stale page is
    /// counted again or failed, since then its row no longer moves.
    pub(crate) fn anchored_row(&mut self) -> Option<usize> {
        let (session, seq, offset) = self.anchor.clone()?;
        if !self.stale_owed() {
            self.anchor = None;
        }
        self.seq_row(&session, seq, offset)
    }

    /// The page index.
    pub(crate) fn index(&self) -> &Index {
        &self.index
    }

    /// The code block target in a resident page, when it is still held:
    /// the block rendered at the width the pages wrap at.
    pub(crate) fn copy_target(&self, target: Target) -> Option<crate::markdown::CopyTarget> {
        self.residency
            .resident()
            .map(|(_, part)| part)
            .chain(std::iter::once(&self.open))
            .find_map(|part| crate::app::copy::copy_target(&part.turns, target, self.wrap_width()))
    }

    /// Adds shell output to the page where it ran.
    pub(crate) fn add_shell(&mut self, item: Option<String>) -> bool {
        let Some(item) = item else {
            return false;
        };
        self.push_shell(item);
        true
    }

    /// Adds a run's row to the page where it ran and returns its slot.
    fn push_shell(&mut self, item: String) -> usize {
        let page = self.residency.len();
        let after = self.summaries.len();
        let slot = self.shells.len();
        self.shell_index
            .entry((page, after))
            .or_default()
            .push(slot);
        self.shells.push((page, after, item, false));
        // Shell output draws on the page, so its search text changed.
        self.index.invalidate(page);
        self.count(page);
        slot
    }

    /// Sets run `slot`'s text and recounts the page it draws on.
    fn set_shell_text(&mut self, slot: usize, text: String) {
        let Some(run) = self.shells.get_mut(slot) else {
            return;
        };
        run.2 = text;
        let page = run.0;
        self.index.invalidate(page);
        self.count(page);
    }

    /// Adds the row of the run `command_id` that has started, with its
    /// `head` (`crate::shell::live_head`); it draws `running` until it
    /// ends. False when a row has the id already, so one id never draws
    /// twice.
    pub(crate) fn start_shell(&mut self, command_id: &str, head: String) -> bool {
        if self.shell_runs.contains_key(command_id) {
            return false;
        }
        let slot = self.push_shell(head.clone());
        self.shell_runs
            .insert(command_id.to_owned(), ShellRun::new(slot, head));
        self.shells_running.insert(slot);
        true
    }

    /// Adds streamed `text` to the running row of `command_id`, keeping
    /// the newest 64 KiB (`support::pace::HELD_MAX`), so a command running
    /// for hours holds a bounded amount. False when no row of that id is
    /// running.
    pub(crate) fn stream_shell(&mut self, command_id: &str, text: &str) -> bool {
        let Some(run) = self.shell_runs.get_mut(command_id) else {
            return false;
        };
        if !self.shells_running.contains(&run.slot) {
            return false;
        }
        run.output.push_str(text);
        support::pace::cap_held(&mut run.output);
        let (slot, text) = (run.slot, run.text());
        self.set_shell_text(slot, text);
        true
    }

    /// Ends the running row of `command_id` with its final `item`, for a
    /// `shell_command` or a `!!` answer. A row that already ended keeps
    /// what it holds, and an id with no row is the caller's to add.
    pub(crate) fn end_live_shell(&mut self, command_id: &str, item: String) -> Ended {
        let Some(slot) = self.shell_runs.get(command_id).map(|run| run.slot) else {
            return Ended::None;
        };
        if !self.shells_running.contains(&slot) {
            return Ended::Already;
        }
        self.finish_shell(command_id, slot, item);
        Ended::Replaced
    }

    /// Ends the row of `command_id`, running or not, with the `item` a
    /// refusal draws: the sender's error wins over an ending that arrived
    /// first. False when no row has the id.
    pub(crate) fn end_shell(&mut self, command_id: &str, item: String) -> bool {
        let Some(slot) = self.shell_runs.get(command_id).map(|run| run.slot) else {
            return false;
        };
        self.finish_shell(command_id, slot, item);
        true
    }

    /// Replaces run `slot`'s row with `item` and stops it running.
    fn finish_shell(&mut self, command_id: &str, slot: usize, item: String) {
        self.shells_running.remove(&slot);
        if let Some(run) = self.shell_runs.get_mut(command_id) {
            run.head = String::new();
            run.output = String::new();
        }
        self.set_shell_text(slot, item);
    }

    /// Stops every running row, keeping the output it has: its session
    /// ended before the ending was written. False when none was running.
    pub(crate) fn settle_shells(&mut self) -> bool {
        let running = std::mem::take(&mut self.shells_running);
        for slot in &running {
            if let Some(run) = self.shells.get(*slot) {
                let page = run.0;
                self.index.invalidate(page);
                self.count(page);
            }
        }
        !running.is_empty()
    }

    /// Each page's turns, the open page first and then back through
    /// the closed ones; `None` for a page the window dropped.
    pub(crate) fn newest_first(&self) -> impl Iterator<Item = Option<&[Turn]>> {
        std::iter::once(Some(self.open.turns.as_slice())).chain(
            (0..self.residency.len())
                .rev()
                .map(|at| self.residency.part(at).map(|part| part.turns.as_slice())),
        )
    }

    /// How many pages hold cards, the open one included.
    pub(crate) fn resident(&self) -> usize {
        self.residency.resident().count().saturating_add(1)
    }

    /// Page `at`'s cards, while it holds them.
    pub(crate) fn part(&self, at: usize) -> Option<&Part> {
        if at == self.residency.len() {
            return Some(&self.open);
        }
        self.residency.part(at)
    }

    /// Whether page `at`'s replies hold a Markdown table: unknown
    /// pages answer sensitively, so the search never trusts an old
    /// table layout for them.
    pub(crate) fn page_table(&self, at: usize) -> bool {
        self.table.get(at).copied().flatten().unwrap_or(true)
    }

    /// A page's lines: each card's, and the ▣ line of each card that ends
    /// on it, drawn from its turn's totals.
    fn draw(&self, page: usize, part: &Part, out: &mut Rows) {
        let (rows, texts, _, _) = self.draw_data(page, part, Draw::Shown);
        for (row, text) in rows.into_iter().zip(texts) {
            out.push_text(row, text);
        }
    }

    /// A page's lines, their turn ranges, and stable focus stops.
    fn draw_data(&self, page: usize, part: &Part, mode: Draw) -> DrawData {
        self.draw_sourced(page, part, mode).0
    }

    /// [`Pages::draw_data`], and each line's source `seq`.
    fn draw_sourced(&self, page: usize, part: &Part, mode: Draw) -> (DrawData, Vec<Option<Seq>>) {
        // A scratch draw of a dropped page must not store entries under
        // that page's index: the window only drops resident pages, so
        // those entries would leak. It binds a throwaway cache instead,
        // which serves repeats inside the draw and is dropped with it.
        let session = self
            .index
            .pages()
            .get(page)
            .map(|page| page.session.clone())
            .unwrap_or_else(|| SessionId(String::new()));
        let ctx = crate::ext::SessionCtx {
            session_id: Some(session.clone()),
            halves: self.halves.get(&session).cloned(),
        };
        let key = crate::ext::cache::PageKey {
            session,
            index: page,
        };
        let seam = if self.part(page).is_none() {
            crate::ext::Ext {
                handle: self.ext.handle,
                cache: Arc::new(self.ext.cache.scratch_sharing_pending()),
                flat: self.ext.flat,
                wall_ms: self.ext.wall_ms,
            }
            .bind(key, ctx)
        } else {
            self.ext.bind(key, ctx)
        };
        let mut out = match mode {
            Draw::Shown => Rows::default(),
            Draw::Count => Rows::count_only(),
            Draw::AllOpen => Rows::all_open(),
        }
        .with_seam(seam);
        out.session_names = Arc::clone(&self.session_names);
        let mut turns = Vec::new();
        let mut asides = part
            .fold
            .asides
            .iter()
            .enumerate()
            .skip(part.aside_start)
            .peekable();
        for at in 0..=part.turns.len() {
            let after = part.first.saturating_add(at);
            while let Some((_, (_, aside))) = asides.next_if(|(_, (turns, _))| *turns <= after) {
                aside.rows(crate::surface::inset(self.wrap_width()), &mut out);
            }
            // Shell output lives in the page and turn-after bucket it ran
            // in: only those candidates are examined, in the order they
            // ran, never every shell the session ever ran.
            if let Some(bucket) = self.shell_index.get(&(page, after)) {
                crate::work::add(|work| work.shell_visits += bucket.len());
                for slot in bucket {
                    if let Some((_, _, text, open)) = self.shells.get(*slot) {
                        let running = self.shells_running.contains(slot);
                        shell_rows(text, *open, *slot, running, &mut out);
                    }
                }
            }
            let Some(card) = part.turns.get(at) else {
                continue;
            };
            let summary = self
                .summaries
                .get(after)
                .filter(|summary| summary.closed_on == page);
            let first = out.len();
            let edges = Edges {
                top: !(at == 0 && part.joins_previous),
                bottom: !(at + 1 == part.turns.len() && part.joins_next),
            };
            card.rows_with_summary(
                self.wrap_width(),
                &self.zone,
                edges,
                &self.images,
                summary.map(|summary| DrawSummary {
                    started: summary.started,
                    calls: summary.calls,
                    spend: &summary.spend,
                    ended: summary.ended.as_ref(),
                }),
                &mut out,
            );
            if first < out.len() {
                turns.push((after, first..out.len()));
            }
        }
        let mut starts = Vec::with_capacity(out.len());
        let mut row = 0usize;
        for (line, _) in out.iter() {
            starts.push(row);
            row = row.saturating_add(crate::view::rows(line, self.width));
        }
        let mut focus: FocusItems = turns
            .iter()
            .filter_map(|(turn, range)| {
                let line = range.start;
                Some((
                    *starts.get(line)?,
                    crate::view::rows(&out.get(line)?.0, self.width),
                    TargetId::Turn(*turn),
                ))
            })
            .collect();
        focus.extend(out.iter().enumerate().filter_map(|(line, (_, target))| {
            let target = (*target)?;
            Some((
                *starts.get(line)?,
                crate::view::rows(&out.get(line)?.0, self.width),
                TargetId::Line(target),
            ))
        }));
        let (rows, texts, sources) = out.into_sourced_parts();
        ((rows, texts, focus, turns), sources)
    }

    /// Recounts resident pages whose animated renderer changed its line
    /// count during the last paint. Closed draws hit the stored frame and
    /// never invoke or advance it.
    pub(crate) fn recount_animated(&mut self) {
        for page in self.ext.cache.take_changed_pages() {
            let at = page.index;
            let belongs = self
                .index
                .pages()
                .get(at)
                .is_some_and(|current| current.session == page.session);
            if belongs && self.part(at).is_some() {
                self.count(at);
            }
        }
    }

    /// Counts page `at`'s rows and focus stops from its cards, while it holds them.
    /// No test pins the `!open || narrow` cache gate below against `&&`,
    /// `open`, or `>`: both arms compute the same count through
    /// `crate::view::rows` at one width (`set_width` clears `wrapped`, which
    /// only this function reads), so those mutants only choose whether to
    /// memoize, never the rows a consumer sees.
    #[cfg_attr(false, mutants::skip)]
    fn count(&mut self, at: usize) {
        crate::work::add(|work| work.page_counts += 1);
        let Some(part) = self.part(at) else {
            return;
        };
        // Counting sees the page's current replies, so it refreshes the
        // table answer too: a reply that gained or lost a table flips
        // the page with it, and a dropped page keeps its answer until
        // its reload counts it again. Every reply source visited counts,
        // so no session-size-dependent walk hides here.
        let (page_table, sources) = classify(part);
        crate::work::add(|work| work.search_order_pages += sources);
        let ((lines, _, focus, _), sources) = self.draw_sourced(at, part, Draw::Count);
        let width = self.width;
        let open = at == self.residency.len();
        let mut wrapped = HashMap::new();
        let mut rows = 0usize;
        let mut runs: Vec<(usize, Seq)> = Vec::new();
        for ((line, _), source) in lines.iter().zip(sources) {
            if let Some(seq) = source
                && runs.last().is_none_or(|(_, last)| *last != seq)
            {
                // Rows above the page's first piece, edges and gaps,
                // belong to it.
                runs.push((if runs.is_empty() { 0 } else { rows }, seq));
            }
            let count = if !open || line.width() <= usize::from(width) {
                crate::view::rows(line, width)
            } else {
                let text = line.to_string();
                let count = self
                    .wrapped
                    .get(&text)
                    .copied()
                    .unwrap_or_else(|| crate::view::rows(line, width));
                wrapped.insert(text, count);
                count
            };
            rows = rows.saturating_add(count);
        }
        if open {
            self.wrapped = wrapped;
        }
        #[cfg(test)]
        {
            self.recounts = self.recounts.saturating_add(1);
        }
        self.index.set_rows(at, rows);
        // The table answer grows with the pages, never shrinks: the
        // maximum holds the capacity without a guard left to mutate.
        self.table
            .resize(self.table.len().max(at.saturating_add(1)), None);
        if let Some(slot) = self.table.get_mut(at) {
            *slot = Some(page_table);
        }
        if at >= self.row_seqs.len() {
            self.row_seqs.resize_with(at.saturating_add(1), Vec::new);
        }
        if let Some(slot) = self.row_seqs.get_mut(at) {
            *slot = runs;
        }
        if at >= self.focus.len() {
            self.focus.resize_with(at, Vec::new);
            self.focus.push(focus);
        } else if let Some(items) = self.focus.get_mut(at) {
            *items = focus;
        }
    }
}

/// What clicking run `slot`'s more row opens.
fn shell_target(slot: usize) -> Target {
    Target::Shell(slot)
}

/// The note line of a `!` or `!!` run's row (`crate::shell::row`).
const SHELL_NOTES: [&str; 2] = ["sent with your next prompt", "only you see this"];

/// Whether `line` is how a run ended: `exit N` or `signal S`.
fn shell_ending(line: &str) -> bool {
    if let Some(code) = line.strip_prefix("exit ") {
        let digits = code.strip_prefix('-').unwrap_or(code);
        return !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    }
    line.strip_prefix("signal ")
        .is_some_and(|signal| !signal.is_empty() && !signal.contains(char::is_whitespace))
}

/// One run's lines. A run's row (head, kind note, output, ending) shows
/// at most [`OPENED_LINES`] logical lines of output, then a dim more row
/// that opens the rest in place and, open, reads "show less". Anything
/// else, such as a cannot-start error row, draws whole. A run still
/// running ends with a dim `running` line in `attention`, after the more
/// row.
fn shell_rows(text: &str, open: bool, slot: usize, running: bool, out: &mut Rows) {
    let lines: Vec<&str> = text.split('\n').collect();
    let plain = |line: &&str| ((*line).to_owned(), None);
    let row = |(line, target): (String, Option<Target>)| (Line::raw(line), target);
    if !lines.get(1).is_some_and(|note| SHELL_NOTES.contains(note)) {
        out.extend(lines.iter().map(plain).map(row));
        return;
    }
    let (head, rest) = lines.split_at(2);
    let ending = usize::from(rest.last().is_some_and(|line| shell_ending(line)));
    let (output, tail) = rest.split_at(rest.len().saturating_sub(ending));
    let (shown, past) = output.split_at(output.len().min(OPENED_LINES));
    out.extend(head.iter().chain(shown).map(plain).map(row));
    if !past.is_empty() {
        let target = shell_target(slot);
        if out.open_scope(target, open) {
            out.extend(past.iter().map(plain).map(row));
        }
        out.end_scope();
        let more = if open {
            "show less".to_owned()
        } else {
            let left = u64::try_from(past.len()).unwrap_or(u64::MAX);
            format::count(left, "more line", "more lines")
        };
        out.push((format::dim(more), Some(target)));
    }
    out.extend(tail.iter().map(plain).map(row));
    if running {
        // Where the ending will go.
        out.push((
            Line::styled(
                "running",
                style(Role::Attention).add_modifier(Modifier::DIM),
            ),
            None,
        ));
    }
}

/// Whether `part`'s replies hold a Markdown table, and how many reply
/// sources were visited to tell: only replies render through the
/// table layout, so only they can make a page table-sensitive. The
/// reply caches its own answer per text, shared by its clones, so a
/// recount revisits sources without reparsing them.
fn classify(part: &Part) -> (bool, usize) {
    let mut sources = 0usize;
    for turn in &part.turns {
        for entry in &turn.entries {
            if let Entry::Reply { reply, .. } = entry {
                sources = sources.saturating_add(1);
                if reply.has_table() {
                    return (true, sources);
                }
            }
        }
    }
    (false, sources)
}

/// The live durations of `part`'s groups, in order.
fn group_spans(part: &Part) -> Vec<(u64, u64)> {
    part.turns
        .iter()
        .flat_map(Turn::groups)
        .map(|group| (group.first, group.last))
        .collect()
}

/// Restores `spans` onto a refolded page's groups, pair by pair: the same
/// durable lines fold the same groups in the same order, so the reload
/// draws the live durations without the ephemeral lines that timed them.
fn restore_spans(part: &mut Part, spans: &[(u64, u64)]) {
    let mut spans = spans.iter();
    for card in &mut part.turns {
        for group in card.groups_mut() {
            if let Some(&(first, last)) = spans.next() {
                group.first = first;
                group.last = last;
            }
        }
    }
}

/// Sets what `target` names in `part` to `open`; whether it holds it.
fn set(part: &mut Part, target: &Target, open: bool) -> bool {
    part.turns
        .iter_mut()
        .any(|card| card.set_open(target, open))
        || part
            .fold
            .asides
            .iter_mut()
            .map(|(_, aside)| aside)
            .any(|aside| aside.set_open(target, open))
}

/// Folds one line into a page's cards and fold state using the turn's
/// current rendering path.
pub(crate) fn fold(part: &mut Part, envelope: &Envelope, recipients: &Recipients<'_>) -> Folded {
    let kind = envelope.kind();
    // A reload has no deltas: the line that ends a reply's call, or its
    // turn, is where the text it streamed goes back.
    if !part.streamed.is_empty() {
        if kind == EventKind::AssistantMessageCompleted
            && let Some(action) = &envelope.action_id
        {
            part.restore_streamed(Some(&action.0));
        } else if kind == EventKind::TurnCompleted {
            part.restore_streamed(None);
        }
    }
    let was_open = part.turns.last().is_some_and(Turn::is_open);
    let changed = crate::turn::fold_line(&mut part.turns, &mut part.fold, envelope, recipients);
    if let Some(turn) = part.turns.last_mut() {
        turn.note_seq(envelope.seq);
    }
    match kind {
        EventKind::TurnStarted if changed => Folded::Started,
        // Only a resume that cuts an open turn changes the card.
        EventKind::FiberStarted if changed => Folded::CutShort,
        // `changed` is redundant here: a completed line that folded
        // nothing re-reads as nothing below, so openness alone decides.
        EventKind::TurnCompleted if was_open => {
            read!(envelope, TurnCompleted).map_or(Folded::Nothing, |done| Folded::Ended(done, true))
        }
        EventKind::StepStarted if was_open => Folded::Stepped,
        EventKind::ToolCallRequested if changed => Folded::Called,
        EventKind::ReviewerDisabled => Folded::Nothing,
        EventKind::FiberStarted
        | EventKind::FiberExited
        | EventKind::SessionStarted
        | EventKind::Rewound
        | EventKind::Moved
        | EventKind::TurnStarted
        | EventKind::StepStarted
        | EventKind::TurnCompleted
        | EventKind::SteeringApplied
        | EventKind::SteeringQueue
        | EventKind::ShellCommand
        | EventKind::ShellCommandStarted
        | EventKind::ShellCommandDelta
        | EventKind::DirectoryAdded
        | EventKind::SessionNamed
        | EventKind::Archived
        | EventKind::Clients
        | EventKind::SessionStatus
        | EventKind::ContextAdded
        | EventKind::AssistantMessageStarted
        | EventKind::AssistantMessageDelta
        | EventKind::AssistantMessageCompleted
        | EventKind::TextCompleted
        | EventKind::ToolCallArgumentsDelta
        | EventKind::ReasoningStarted
        | EventKind::ReasoningDelta
        | EventKind::ReasoningCompleted
        | EventKind::ToolCallRequested
        | EventKind::ToolCallStarted
        | EventKind::ToolCallDelta
        | EventKind::ToolCallCompleted
        | EventKind::PermissionRequested
        | EventKind::PermissionResolved
        | EventKind::InteractionRequested
        | EventKind::InteractionResolved
        | EventKind::RepositoryCodeOffered
        | EventKind::RepositoryCodeResolved
        | EventKind::UsageRecorded
        | EventKind::QuotaNoticed
        | EventKind::QuotaRearmed
        | EventKind::RetryScheduled
        | EventKind::Notice
        | EventKind::PreambleBuilt
        | EventKind::ModelChanged
        | EventKind::OpeningMessage
        | EventKind::InstructionFile
        | EventKind::DateChanged
        | EventKind::SkillsChanged
        | EventKind::CompactionStarted
        | EventKind::CompactionCompleted
        | EventKind::SkillsResent
        | EventKind::ContextNudged
        | EventKind::ReviewerKept
        | EventKind::McpServerFailed
        | EventKind::McpServerReady
        | EventKind::Reloaded
        | EventKind::ExtensionsLoaded
        | EventKind::ExtensionStateSet
        | EventKind::ExtensionStateUnset
        | EventKind::ExtensionUi
        | EventKind::ExtensionMessage
        | EventKind::ExtensionLog
        | EventKind::ExtensionExec
        | EventKind::ExtensionHello
        | EventKind::ExtensionRequest
        | EventKind::JobStarted
        | EventKind::DelegateStarted
        | EventKind::JobDelta
        | EventKind::JobLine
        | EventKind::DelegateFinished
        | EventKind::JobCompleted
        | EventKind::JobsPendingNotified
        | EventKind::KeeperStarted
        | EventKind::KeeperBound
        | EventKind::CommandAccepted
        | EventKind::CommandRejected
        | EventKind::Unknown(_)
            if changed =>
        {
            Folded::Changed
        }
        EventKind::FiberStarted
        | EventKind::FiberExited
        | EventKind::SessionStarted
        | EventKind::Rewound
        | EventKind::Moved
        | EventKind::TurnStarted
        | EventKind::StepStarted
        | EventKind::TurnCompleted
        | EventKind::SteeringApplied
        | EventKind::SteeringQueue
        | EventKind::ShellCommand
        | EventKind::ShellCommandStarted
        | EventKind::ShellCommandDelta
        | EventKind::DirectoryAdded
        | EventKind::SessionNamed
        | EventKind::Archived
        | EventKind::Clients
        | EventKind::SessionStatus
        | EventKind::ContextAdded
        | EventKind::AssistantMessageStarted
        | EventKind::AssistantMessageDelta
        | EventKind::AssistantMessageCompleted
        | EventKind::TextCompleted
        | EventKind::ToolCallArgumentsDelta
        | EventKind::ReasoningStarted
        | EventKind::ReasoningDelta
        | EventKind::ReasoningCompleted
        | EventKind::ToolCallRequested
        | EventKind::ToolCallStarted
        | EventKind::ToolCallDelta
        | EventKind::ToolCallCompleted
        | EventKind::PermissionRequested
        | EventKind::PermissionResolved
        | EventKind::InteractionRequested
        | EventKind::InteractionResolved
        | EventKind::RepositoryCodeOffered
        | EventKind::RepositoryCodeResolved
        | EventKind::UsageRecorded
        | EventKind::QuotaNoticed
        | EventKind::QuotaRearmed
        | EventKind::RetryScheduled
        | EventKind::Notice
        | EventKind::PreambleBuilt
        | EventKind::ModelChanged
        | EventKind::OpeningMessage
        | EventKind::InstructionFile
        | EventKind::DateChanged
        | EventKind::SkillsChanged
        | EventKind::CompactionStarted
        | EventKind::CompactionCompleted
        | EventKind::SkillsResent
        | EventKind::ContextNudged
        | EventKind::ReviewerKept
        | EventKind::McpServerFailed
        | EventKind::McpServerReady
        | EventKind::Reloaded
        | EventKind::ExtensionsLoaded
        | EventKind::ExtensionStateSet
        | EventKind::ExtensionStateUnset
        | EventKind::ExtensionUi
        | EventKind::ExtensionMessage
        | EventKind::ExtensionLog
        | EventKind::ExtensionExec
        | EventKind::ExtensionHello
        | EventKind::ExtensionRequest
        | EventKind::JobStarted
        | EventKind::DelegateStarted
        | EventKind::JobDelta
        | EventKind::JobLine
        | EventKind::DelegateFinished
        | EventKind::JobCompleted
        | EventKind::JobsPendingNotified
        | EventKind::KeeperStarted
        | EventKind::KeeperBound
        | EventKind::CommandAccepted
        | EventKind::CommandRejected
        | EventKind::WorkspaceIdentified
        | EventKind::Unknown(_) => Folded::Nothing,
    }
}

#[cfg(test)]
#[path = "paging_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "window/usage_tests.rs"]
mod usage_tests;
