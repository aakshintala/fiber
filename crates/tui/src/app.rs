//! Terminal state: the draft, the attach phase, the folded stream, the
//! approval queue and the repository offer (`docs/tui.md`, "Turns",
//! "Steering", "Quit", "Approvals and questions", "Approving what a
//! repository ships").

use std::collections::{BTreeSet, HashMap};
use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use contract::events::{
    ApprovalKind, CommandAccepted, CommandAcknowledgement, CommandRejected, CommandResult,
    EventKind, FiberExited, Notice, Section, SessionNamed, SessionStatus, ShellCommand,
    ShellCommandDelta, ShellCommandStarted, SteeringQueue, TurnStarted,
};
use contract::shapes::ContentPart;
use contract::{CommandId, Envelope, ErrorCode, HubEventKind, HubLine, Seq, SessionId};
use jiff::tz::TimeZone;
use ratatui::layout::Rect;
use serde_json::{Map, Value};

use crate::approvals::{self, Panel, Queue};
use crate::ext::{Handle, Renderer, SessionCtx};
use crate::import_report::ImportReport;
use crate::input::Draft;
use crate::install_worker::HooksJob;
use crate::keys::Edit;
use crate::keys::Key;
use crate::link::Line;
use crate::shell;
use crate::window::{Applied, Ended, Pages};
use contract::commands::SubscribeLevel;
use home::{refusal, refusal_code};
use notices::Notices;
use overlay::Overlay;
use steering::Steering;

#[cfg(test)]
pub(crate) use notices::FADE;
pub(crate) use notices::NoticeLine;
pub(crate) use notices::STATUS;

#[path = "notices.rs"]
mod notices;
#[path = "steering.rs"]
mod steering;

mod answer;
mod attach_fold;
mod attention;
mod call_view;
mod call_view_pages;
mod call_view_rows;
mod chain;
mod change_workspace;
mod chrome;
mod clear;
pub(crate) mod commands;
mod completion;
mod config_views;
#[path = "copy.rs"]
pub(crate) mod copy;
mod delegates;
pub(crate) mod doctor_view;
mod drag;
mod extension_surface;
mod find;
#[path = "app_focus.rs"]
mod focus;
mod form;
#[path = "history.rs"]
mod history;
mod home;
pub(crate) mod hooks_view;
mod hub_version;
mod images;
#[cfg(test)]
mod interrupt_tests;
pub(crate) mod items;
mod keyboard;
mod launch_hold;
mod links;
pub(crate) mod model_picker;
#[path = "app_mouse.rs"]
mod mouse;
mod moving;
mod offer;
mod outbox;
pub(crate) use outbox::Waiting;
mod overlay;
pub(crate) mod panel;
mod paste;
pub(crate) mod rail;
mod reconnect;
pub(crate) mod results;
mod rewind;
mod screen;
mod select;

mod session_views;
mod status_rows;
mod switching;
#[cfg(test)]
pub(crate) mod testkit;
mod top;

use screen::Screen;

pub(crate) use config_views::ConfigView;
pub(crate) use find::{FindBar, Snippet};
pub(crate) use outbox::{Kind, Link, Phase, history_args, hub_line, session_line};
pub(crate) use select::SurfaceId;
pub(crate) use select::{NotedSurface, SpanRow};
pub(crate) use session_views::SessionView;
pub(crate) use top::{Frame, Surface};

/// A line's payload as `$kind`; `None` when it does not parse, and the
/// line is skipped.
macro_rules! read {
    ($envelope:expr, $kind:ty) => {
        $crate::app::read_ref::<$kind>(&$envelope.payload)
    };
}
pub(crate) use read;

/// A line's payload as `T`, borrowed from the envelope's map: no clone
/// and no `Value` tree. It returns `Some` exactly when the decoded
/// payload parses as `T`.
pub(crate) fn read_ref<'de, T>(payload: &'de Map<String, Value>) -> Option<T>
where
    T: serde::Deserialize<'de>,
{
    #[cfg(test)]
    DECODE_COUNT.with(|count| count.set(count.get().saturating_add(1)));
    T::deserialize(payload).ok()
}

// Borrowed decodes on the calling thread: the counted-work test reads
// it on the folding thread, since one fold's decodes never leave it.
// Test-only; non-test builds carry no counter.
#[cfg(test)]
thread_local! {
    static DECODE_COUNT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How many borrowed decodes the calling thread has made
/// (`docs/testing.md`, "Testing"). The counted-work test reads it on the folding thread.
#[cfg(test)]
pub(crate) fn decode_count() -> usize {
    DECODE_COUNT.with(|count| count.get())
}

/// How long the second Ctrl+C waits for the first.
pub(crate) const QUIT_WINDOW: Duration = Duration::from_secs(1);

/// What the quit hint says.
pub(crate) const QUIT_HINT: &str = "Press Ctrl+C again to quit";

/// What the notice says the first time in a session the reviewer blocks a
/// call while both layers of the notes are empty: the skill that sets them
/// up (`docs/permissions.md`, "Setting up the notes").
const FIRST_BLOCK_NOTICE: &str = "The reviewer blocked a call while both layers of the notes are empty. Set them up with the reviewer-setup skill: run /reviewer-setup.";

/// A hub command line with its command id carried alongside: the loop
/// sends the line and settles a failed write by the carried id, never
/// by parsing the id back out of the line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Sent {
    /// The command's id, as the hub answers it as `command_id`.
    pub(crate) id: CommandId,
    /// The line as written, with the same id under `id`.
    pub(crate) line: String,
}

/// What a key does.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Effect {
    /// Nothing to send.
    None,
    /// Send these command lines to the hub.
    Send(Vec<String>),
    /// Send these hub command lines to the hub, settling a failed
    /// write by each carried id.
    SendTracked(Vec<Sent>),
    /// Quit the terminal.
    Quit,
    /// Send these hub command lines, then quit.
    ExitTracked(Vec<Sent>),
    /// Start the `@` panel's search worker on a listing of the workspace's
    /// files, searching for an empty query at the current generation.
    ListFiles,
    /// Search the listed files for `query`, the text after the `@`.
    Search {
        /// The generation the result is tagged with.
        generation: u64,
        /// The query.
        query: String,
    },
    /// Open `text` in the editor; its text goes back to `target`.
    Editor {
        /// Where the edited text goes.
        target: crate::editor::Target,
        /// What the editor opens.
        text: String,
    },
    /// Copy this text to the clipboard.
    Copy(String),
    /// The search's pause after `generation`'s keystroke passed: start its
    /// scan (`docs/tui.md`, "History and paging").
    FindPause {
        /// The generation whose pause passed.
        generation: u64,
        /// How long the pause waited.
        after: Duration,
    },
    /// Open this URL with the link opener (`docs/tui.md`, "Links").
    OpenLink(String),
    /// Read an image from the clipboard for this ticket, off the loop
    /// thread: the worker posts the base64 or the notice to show.
    ReadImage(u64),
    /// Write a feedback report for `description`, for the workspace and
    /// session on screen when there is one, with the screen's captured frame
    /// shapes, and post the path with the issue link or the notice saying
    /// why there is none.
    Feedback {
        /// The description `/feedback` ran with.
        description: String,
        /// The workspace when `/feedback` was submitted, or none when no workspace is available.
        workspace: Option<PathBuf>,
    },
    /// Open this file in the editor (`docs/tui.md`, "Swapped views").
    OpenFile(crate::editor::OpenFile),
}

/// What clicking a line, or Enter on it, opens, keyed by an id that stays
/// with the item when a page is folded again.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum Target {
    /// A tool group's ledger.
    Group(usize),
    /// A call's diff, output or error.
    Call(usize),
    /// A call's whole view, opened from its more row.
    CallView(usize),
    /// A `!` or `!!` run's output past the row cap, opened from its more
    /// row. The number is the run's slot among its page's runs.
    Shell(usize),
    /// A thinking block's text.
    Thought(usize),
    /// The login a failed turn offers.
    Login,
    /// A compaction's note.
    Note(usize),
    /// An image's line: clicking it, or Enter on it while focused,
    /// opens it in the system viewer (`docs/tui.md`, "Images").
    Image(u32),
    /// The jobs a resumed process marked orphaned.
    Orphans(usize),
    /// A rewound session's summary, opened from its ⟲ line.
    Summary(usize),
    /// A reply's `block`th code block's `copy` cells: they copy its code.
    Copy { reply: usize, block: usize },
}

/// An opening pass awaiting its reopening line or final sequence.
enum Pass {
    Pending,
    Until(Seq),
}

/// The terminal's state.
pub(crate) struct App {
    /// Sessions whose opening passes hold history requests.
    passes: Vec<(SessionId, Pass)>,
    /// What an open holds over the attached screen.
    overlay: overlay::Overlay,
    /// The visible run folded once while the tail read fills: the
    /// install moves it into the screen instead of refolding the run.
    preview: Option<overlay::Preview>,
    /// The tail read the preview left behind: older own-segment windows
    /// and ancestors the post-frame count reads before the raise.
    count: Option<chain::ChainRun>,
    /// The installed candidate's oldest folded line: the count folds
    /// only ancestor lines strictly older than it, so already-displayed
    /// preview lines never refold.
    installed_floor: Option<(SessionId, Seq)>,
    /// Home's state: `App::new` seeds it and `set_home` replaces it with
    /// the launch's.
    home: home::Home,
    /// The validated client home directory used by configuration views.
    home_path: Option<PathBuf>,
    /// On a remote hub, a link owes the ask for the hub's home until the
    /// next outgoing pass: then the command id of the ask, and the home
    /// once it answers. A `~/` file link copies under it.
    remote_home_owed: bool,
    remote_home_ask: Option<CommandId>,
    remote_home: Option<PathBuf>,
    draft: Draft,
    /// The last `/feedback` submission's full draft text, while its
    /// report write is pending: completion clears the draft only when it
    /// still holds this text, so text typed meanwhile survives.
    feedback_submitted: Option<String>,
    /// The successful `/feedback` result, while its overlay is open.
    pub(crate) feedback_overlay: Option<crate::feedback_view::Feedback>,
    /// The one clipboard image read at a time, and its ticket.
    paste: paste::Paste,
    phase: Phase,
    /// The commands moving the terminal to another session, with the
    /// message held for it.
    switching: switching::Switching,
    /// The launch's session while it opens, with the message held for it.
    launch_hold: launch_hold::LaunchHold,
    /// The commands waiting for their answer, with the link they go out
    /// on, the lines held until the hub connects, and the written lines
    /// a reconnect sends again.
    pub(crate) outbox: outbox::Outbox,
    /// The accepted-import report, while open on home or over a
    /// session (`docs/tui.md`, "Notices").
    pub(crate) import_report: Option<ImportReport>,
    /// The attached session's image fetches and queued viewer opens
    /// (`docs/tui.md`, "Images").
    images: images::Images,
    /// The notices floating over the conversation.
    pub(crate) notices: Notices,
    /// The conversation's size, scroll and pages (`docs/tui.md`, "History
    /// and paging").
    screen: Screen,
    /// The installed ledger renderer, if any: shared with the screen's
    /// pages, so one install reaches every page they draw.
    handle: Handle,
    /// Every extension and slot already named by the fallback notice:
    /// each reports once, until the reload command clears the set again.
    renderer_reported: BTreeSet<(String, String)>,
    /// The first Ctrl+C, waiting for the second. Its hint shows while set.
    armed_at: Option<Instant>,
    /// Whether detection saw kitty's keyboard flags.
    kitty: bool,
    /// Whether detection saw kitty's graphics protocol: the probe's
    /// answer, which never delays the first frame (`docs/tui.md`,
    /// "Images").
    graphics: bool,
    /// Whether detection saw an iTerm2-family version reply: `iTerm2 `
    /// or `WezTerm ` starts the XTVERSION text (`docs/tui.md`,
    /// "The logo").
    iterm: bool,
    /// Whether detection saw the Sixel bit with a measured cell inside
    /// the logo's bound: out-of-bound or unmeasured cells keep the
    /// pixel logo (`docs/tui.md`, "The logo").
    sixel: bool,
    /// Whether `TMUX` or `STY` was set at startup: a multiplexer answers
    /// the Sixel bit for itself, so it never arms Sixel (`docs/tui.md`,
    /// "The logo").
    multiplexed: bool,
    /// The measured cell in pixels, while the tty reports one: Sixel
    /// sizes from it, never from the fallback (`docs/tui.md`,
    /// "The logo").
    measured_cell: Option<(u16, u16)>,
    /// The depth the current look was resolved at: without colour the
    /// pixel logo stays (`docs/tui.md`, "The logo").
    logo_depth: crate::look::Depth,
    /// Whether the logo's kitty transmit was rejected: the pixel logo
    /// stays for the session, with no retry (`docs/tui.md`, "The logo").
    logo_rejected: bool,
    /// Whether the measured cell passed the logo's bound when Sixel
    /// was detected: re-gated on every resize while Sixel is set, so a
    /// failed session never re-asks and a later session inherits the
    /// terminal's own answer (`docs/tui.md`, "The logo").
    logo_cell_ok: bool,
    /// One cell's size in pixels, for the placeholder grid: the tty's
    /// pixel size over its cell counts, the fallback while unknown
    /// (`docs/tui.md`, "Images").
    cell: (u16, u16),
    /// Approval requests from every session.
    queue: Queue,
    /// The attached session's offer of its repository's code.
    offer: crate::offer::Offer,
    /// The steering queue the input box shows: the attached session's, or
    /// the open fiber delegate's while its view is swapped in, the attached
    /// session's queue parked in the open item meanwhile.
    steering: Steering,
    /// The session's name, from the latest `session_named`.
    name: Option<String>,
    /// Actual names learned from each session's latest status.
    session_names: Arc<HashMap<SessionId, String>>,
    /// The `/` and `@` panels.
    completion: completion::Completion,
    /// Prompt recall and the Ctrl+R panel.
    history: history::History,
    /// "Copied" shows, from a click on `copy` to the next key or click.
    copied: bool,
    /// A `/copy` waiting for the opening pass to end (`docs/tui.md`,
    /// "Selection and copy").
    copy_owed: bool,
    /// A width the opening pass owes the pages: a resize records it
    /// instead of recounting, and the pass end recounts once at the
    /// width in force then (`docs/tui.md`, "History and paging").
    recount_owed: Option<u16>,
    /// A `/pwd` waiting for the attached session's `session_started` to
    /// fold (`docs/tui.md`, "Slash commands").
    pwd_pending: bool,
    /// A whole-turn copy waiting on dropped pages (`docs/tui.md`,
    /// "History and paging").
    pending_turn: Option<crate::turn_text::PendingTurn>,
    /// The focused click target in navigate mode; None while the input
    /// box has focus.
    focus: Option<crate::mouse::TargetId>,
    /// The last frame's click targets: what focus steps through.
    stops: Vec<crate::mouse::Target>,
    /// Where the panel and the rail are drawn.
    regions: crate::focus::Regions,
    /// What the person chose to show: the panel's hide.
    chrome: chrome::Chrome,
    /// The drag resizing the rail or the panel, and the shares waiting
    /// to be saved.
    drag: drag::DragState,
    /// The narrow layout's rows below the conversation.
    status_rows: status_rows::StatusRowsState,
    /// The attached session's folded panel data (`docs/tui.md`, "The panel").
    panel_state: panel::PanelState,
    /// Test-only order seam: the last `rejected` call's snapshot of
    /// whether the panel still held its asked id, so a test pins the
    /// generic refusal settling before the panel's. Non-test builds
    /// carry no field.
    #[cfg(test)]
    pub(crate) rejected_saw_panel_asked: bool,
    /// Each delegate's latest `session_status`, by session: what the
    /// Delegates card draws while its `summary` subscription lives
    /// (`docs/tui.md`, "The panel").
    delegate_rows: HashMap<SessionId, crate::home::Row>,
    /// The session rail's numbers and wall time (`docs/tui.md`, "The rail").
    rail_state: rail::RailState,
    /// The drag selecting conversation text, and a copy waiting on dropped
    /// pages (`docs/tui.md`, "Selection and copy").
    select: select::Selection,
    /// Conversation search (`docs/tui.md`, "Search").
    find: find::Find,
    /// The effective bindings (`docs/tui.md`, "Bindings").
    keyboard: keyboard::Keyboard,
    /// The model picker: the installed models and the reads it owes.
    model_picker: crate::model_picker::ModelPicker,
    /// Startup is waiting for the first catalogue's credential status.
    first_run_pending: bool,
    /// The first catalogue established that no installed provider has a key.
    first_run_no_credential: bool,
    /// Whether a link opener is on `PATH` (`docs/tui.md`, "Links").
    opener: bool,
    /// What the hub's `attention` lines queued (`docs/tui.md`, "Getting
    /// the person's attention").
    attention: attention::State,
    /// The configuration views (`docs/tui.md`, "Swapped views").
    config_views: config_views::ConfigViews,
    /// The attached session's views (`docs/tui.md`, "Swapped views").
    session_views: session_views::SessionViews,
    /// The one extension-owned view or overlay opened by a TUI handler.
    extension_surface: extension_surface::State,
    /// The `/rewind` view's state (`docs/tui.md`, "Rewind").
    rewind: rewind::Rewind,
    /// The open delegate or job view and the per-job fold (`docs/tui.md`,
    /// "Swapped views").
    items: items::Items,
    /// Failures since the hub was last reached (`docs/tui.md`, "A dropped
    /// connection").
    reconnect: reconnect::Reconnect,
    /// Bare `fiber`'s `--model` and `-c`, normalized into the per-run
    /// layer: each `start` carries them in `overrides`
    /// (`docs/invocation.md`, "Commands and flags").
    launch_overrides: Vec<String>,
    /// The `/clear` start and close correlations (`docs/tui.md`,
    /// "Clearing").
    clear: clear::Clear,
    /// The hooks install offer's worker ticket source: each refused
    /// start the offer holds takes the next one, so a late result for
    /// an older ticket never folds.
    hooks_ticket: u64,
    /// The offer's worker job the loop has not started yet, once: the
    /// names query the refusal queued, or the install Enter committed.
    hooks_job: Option<HooksJob>,
    /// The completed hooks install failure's notice, while it stands:
    /// its code and identity, so a dropped connection upgrades it to
    /// the connection-loss text instead of leaving the worker's raw
    /// error beside the link's own notice.
    hooks_failed: Option<(ErrorCode, String)>,
    /// What moves on screen, and when it next moves (`docs/tui.md`,
    /// "The working line").
    motion: crate::motion::Motion,
    /// The slabs the last frame drew for its framed surfaces.
    frames: top::Frames,
    /// Sessions whose first-block notice showed or whose notes were
    /// found, by id: the notes are fixed for the session, so neither is
    /// read again (`docs/permissions.md`, "Setting up the notes"). Held
    /// in memory only.
    first_block_notice_done: BTreeSet<SessionId>,
}

impl App {
    /// An empty app in `workspace`, sized 80x24 until the loop sets it.
    /// `None` means a remote home with no local workspace; an empty path
    /// maps to none at the boundary, so no empty-path sentinel remains.
    pub(crate) fn new(workspace: impl Into<Option<PathBuf>>) -> Self {
        Self::new_with_home(workspace, None)
    }

    /// Builds an app with the client home path validated at construction.
    pub(crate) fn new_with_home(
        workspace: impl Into<Option<PathBuf>>,
        home_path: Option<PathBuf>,
    ) -> Self {
        // An empty launch directory is no workspace: the default launch
        // carries an empty `Local` path, and a remote home carries none.
        let workspace = workspace.into().filter(|path| !path.as_os_str().is_empty());
        let seed = crate::home::Launch {
            location: crate::home::LaunchLocation::Local {
                workspace: workspace.unwrap_or_default(),
                project: String::new(),
                git: false,
            },
            reviewer_enabled: true,
            ..Default::default()
        };
        let mut app = Self {
            passes: Vec::new(),
            overlay: overlay::Overlay::None,
            preview: None,
            count: None,
            installed_floor: None,
            home: home::Home::new(seed),
            home_path,
            remote_home_owed: false,
            remote_home_ask: None,
            remote_home: None,
            draft: Draft::default(),
            feedback_submitted: None,
            feedback_overlay: None,
            paste: paste::Paste::default(),
            phase: Phase::Starting,
            outbox: outbox::Outbox::default(),
            images: images::Images::default(),
            import_report: None,
            notices: Notices::default(),
            screen: Screen::new(),
            handle: Handle::default(),
            renderer_reported: BTreeSet::new(),
            armed_at: None,
            kitty: false,
            graphics: false,
            iterm: false,
            sixel: false,
            multiplexed: false,
            measured_cell: None,
            logo_depth: crate::look::Depth::True,
            logo_rejected: false,
            logo_cell_ok: false,
            cell: crate::term::FALLBACK_CELL,
            queue: Queue::default(),
            offer: crate::offer::Offer::default(),
            steering: Steering::default(),
            name: None,
            session_names: Arc::new(HashMap::new()),
            completion: completion::Completion::default(),
            history: history::History::default(),
            copied: false,
            copy_owed: false,
            recount_owed: None,
            pwd_pending: false,
            pending_turn: None,
            focus: None,
            stops: Vec::new(),
            regions: crate::focus::Regions::default(),
            chrome: chrome::Chrome::default(),
            drag: drag::DragState::default(),
            status_rows: status_rows::StatusRowsState::default(),
            panel_state: panel::PanelState::default(),
            #[cfg(test)]
            rejected_saw_panel_asked: false,
            delegate_rows: HashMap::new(),
            rail_state: rail::RailState::default(),
            switching: switching::Switching::default(),
            launch_hold: launch_hold::LaunchHold::default(),
            select: select::Selection::default(),
            find: find::Find::default(),
            keyboard: keyboard::Keyboard::default(),
            model_picker: crate::model_picker::ModelPicker::default(),
            first_run_pending: false,
            first_run_no_credential: false,
            opener: false,
            attention: attention::State::default(),
            config_views: config_views::ConfigViews::default(),
            session_views: session_views::SessionViews::default(),
            extension_surface: extension_surface::State::default(),
            rewind: rewind::Rewind::default(),
            items: items::Items::default(),
            reconnect: reconnect::Reconnect::default(),
            launch_overrides: Vec::new(),
            clear: clear::Clear::default(),
            hooks_ticket: 0,
            hooks_job: None,
            hooks_failed: None,
            motion: crate::motion::Motion::default(),
            frames: top::Frames::default(),
            first_block_notice_done: BTreeSet::new(),
        };
        // One install reaches every page the screen draws.
        app.screen.pages_mut().ext.handle = app.handle;
        app.screen
            .pages_mut()
            .set_image_ids(app.images.id_allocator.clone());
        app.apply_launch();
        app
    }

    /// Attaches straight to `session`. The `draw` jig uses it: an events
    /// file is one session's stream.
    pub(crate) fn attach(&mut self, session: SessionId) {
        if let Some(previous) = self.session().cloned() {
            self.end_mcp_progress(&previous);
        }
        self.end_overlay();
        // A `/copy` waiting on a pass was for the screen before this one.
        self.copy_owed = false;
        // A recount owed mid-pass was for the screen before this one.
        self.recount_owed = None;
        // A `/pwd` waiting on the old session's root ends with the
        // switch: the new session's fold answers only its own wait.
        self.pwd_pending = false;
        self.switch_session(&session);
        self.switch_moved_to(Some(&session));
        // Another session's stale rows end with the attachment; the open
        // session's own notice stands until `stream_reopened` ends it.
        self.notices
            .clear_code_except(ErrorCode::StreamClosed, &session.0);
        // A fresh attachment supersedes an exit that arrived after the
        // last one: opening resumes the session, and its live update has
        // yet to land.
        if self.home.left_after_attach.as_ref() == Some(&session) {
            self.home.left_after_attach = None;
        }
        self.phase = Phase::Attached {
            session,
            busy: false,
        };
        self.panel_state.attached();
        // A new attachment re-asks quota from `Due`: the old query's
        // answer folds nowhere.
        self.outbox.forget(&outbox::Waiting::Quota);
        // A new attachment folds no old rewind state: the next open
        // pages the new session's chain from its tip.
        self.outbox.forget(&outbox::Waiting::RewindHistory);
        self.outbox.forget(&outbox::Waiting::RewindSend);
        self.rewind = rewind::Rewind::default();
        // A new session's images start over: a late answer or viewer
        // completion from the last one is dropped.
        self.forget_images();
        // Attachment changes the halves the TUI commands gate on:
        // refresh their eligibility before anything re-queries.
        self.refresh_tui_commands();
    }

    /// Hands one key to the surfaces on top, topmost first
    /// ([`Surface`]): the first that handles it wins, and a key none of
    /// them takes reaches the input box. Home's own screen keys, Ctrl+C
    /// and the rail's keys sit between the surfaces they always have.
    fn route_key(&mut self, key: Key, now: Option<Instant>) -> Effect {
        self.copied = false;
        let order = self.top_surfaces();
        // The import report owns its keys while it is on top, ahead of
        // every other key path: Esc closes it, arrows and pages scroll
        // it, Ctrl+C passes through to quit, and anything else is
        // swallowed so nothing reaches the draft, list or conversation
        // behind it. It runs ahead of the anchor reset, so report
        // keys never discard the conversation's held position.
        if order.first() == Some(&Surface::Report)
            && let Some(effect) = self.report_key(&key)
        {
            return effect;
        }
        // A `/copy` waiting on a pass copies only what was on screen
        // when it was asked: the next key drops it, and the Enter that
        // runs `/copy` sets it again below.
        self.copy_owed = false;
        if matches!(
            key,
            Key::PageUp
                | Key::PageDown
                | Key::End
                | Key::Up
                | Key::Down
                | Key::Tab
                | Key::BackTab
                | Key::Esc
                | Key::CtrlL
                | Key::CtrlR
        ) {
            self.screen.pages_mut().clear_anchor();
        }
        // The key map opens above the picker: Esc closes whatever is
        // on top, so its keys never reach the picker underneath.
        if let Some(effect) = self.route_to(top::between(&order, None, Some(Surface::Picker)), &key)
        {
            return effect;
        }
        // `/keys` takes Escape before the input route, matching the path
        // used by its physical stroke and by a footer click.
        if key == Key::Esc && self.top_surface() == Surface::KeysScreen {
            return self.keys_screen_esc();
        }
        // Ctrl+L opens the picker ahead of the views and home.
        if key == Key::CtrlL {
            return self.open_model_picker(crate::model_picker::Mode::Choose);
        }
        let modals = top::between(
            &order,
            Some(Surface::Picker),
            Some(Surface::WorkspacePicker),
        );
        if let Some(effect) = self.route_to(modals, &key) {
            return effect;
        }
        // Home's question and picker swallow every key but Ctrl+C, which
        // home's own screen leaves alone, so these keys reach it only
        // with neither open.
        if let Some(effect) = self.home_screen_key(&key) {
            return effect;
        }
        if key == Key::CtrlC {
            return now.map_or(Effect::None, |now| self.on_ctrl_c(now));
        }
        self.armed_at = None;
        if let Some(effect) = self.rail_key(&key) {
            return effect;
        }
        let panels = top::between(&order, Some(Surface::WorkspacePicker), Some(Surface::Offer));
        if let Some(effect) = self.route_to(panels, &key) {
            return effect;
        }
        // Recall's keys sit at the search panel's place: the panel while
        // it is open, else ↑ ↓ through a recalled entry.
        if let Some(effect) = self.history_key(&key) {
            return effect;
        }
        let views = top::between(&order, Some(Surface::Search), Some(Surface::Results));
        if let Some(effect) = self.route_to(views, &key) {
            return effect;
        }
        // The search bar sits at its own place whether or not it is open:
        // Ctrl+F opens it.
        let bar = if order.contains(&Surface::Find) {
            self.route_to(&[Surface::Find], &key)
        } else {
            self.find_key(&key)
        };
        if let Some(effect) = bar {
            return effect;
        }
        if let Some(effect) = self.selection_esc(&key) {
            return effect;
        }
        if let Some(effect) = self.route_to(
            top::between(&order, Some(Surface::Find), Some(Surface::Focus)),
            &key,
        ) {
            return effect;
        }
        // The completion panels sit at their place whether or not a row
        // shows: an `@` search open before its results arrive takes Esc.
        if let Some(effect) = self.completion_key(&key) {
            return effect;
        }
        // A running `tty` job's view types into the job ahead of the
        // input box, behind every overlay above.
        self.route_to(top::between(&order, Some(Surface::Completion), None), &key)
            .unwrap_or(Effect::None)
    }

    /// A key no surface above the input box took: the box's own keys,
    /// then the ones that act on the screen as a whole.
    fn input_key(&mut self, key: &Key) -> Effect {
        if let Some(effect) = self.draft_key(key) {
            return effect;
        }
        match key {
            Key::Enter => self.on_enter(),
            // Esc with a queued row selected puts the draft back, and
            // interrupts nothing.
            Key::Esc if self.steering.is_selected() => {
                self.steering.clear(&mut self.draft);
                Effect::None
            }
            Key::Esc if self.item_open() => self.item_esc(),
            Key::Esc => self.on_esc(),
            Key::PageUp | Key::PageDown => {
                self.page_inner(*key == Key::PageUp);
                Effect::None
            }
            Key::CtrlO => {
                self.toggle_ledgers_inner();
                Effect::None
            }
            // End moves to the line's end in the input editor, where
            // typing would reach it, then jumps to the conversation's
            // end as before (`docs/tui.md`, "Selection and copy"). The
            // guard keeps every other context on the arm below: End
            // outside the input editor only jumps to the end.
            Key::End
                if matches!(
                    self.key_context(),
                    crate::keyset::Context::Input
                        | crate::keyset::Context::Steering
                        | crate::keyset::Context::Conversation
                ) =>
            {
                crate::input::route(Edit::LineEnd, &mut self.draft, &mut self.queue);
                self.screen.follow();
                Effect::None
            }
            Key::End | Key::CtrlC => {
                self.screen.follow();
                Effect::None
            }
            Key::F1 => self.open_keymap(),
            Key::Char(_) | Key::Backspace | Key::Up | Key::Down | Key::Tab => Effect::None,
            Key::ShiftUp | Key::ShiftDown => Effect::None,
            Key::BackTab if self.completions().is_none() => self.navigate(),
            Key::BackTab => Effect::None,
            Key::AltA => self.next_request(),
            Key::AltP => self.toggle_panel(),
            Key::AltR | Key::AltDigit(_) => Effect::None,
            Key::CtrlR => self.open_search(),
            Key::CtrlV => self.paste.press(self.draft.serial()),
            Key::CtrlF => Effect::None,
            // Ctrl+L opens the picker ahead of every view, so it never
            // reaches here.
            Key::CtrlL => Effect::None,
            Key::CtrlG => self.open_in_editor(),
            Key::AltUp | Key::AltDown | Key::AltX => self.steering_key(key),
        }
    }

    /// Folds one line from the hub, returning command lines to send. An
    /// answer releases the line kept for resending as it folds.
    pub(crate) fn on_line(&mut self, line: Line) -> Vec<String> {
        let mut lines = self.on_line_inner(line);
        lines.extend(self.settle_and_find_outgoing());
        lines
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn on_line_inner(&mut self, line: Line) -> Vec<String> {
        let answer = answer::Answer::of(&line, &self.outbox);
        if let Some(answer) = &answer {
            self.note_remote_home(answer);
        }
        if let Line::Session(envelope) = &line {
            // The attached session's last live process boundary decides
            // whether a drop that follows is an explicit stop (`docs/tui.md`,
            // "A dropped connection"). A live exit also retires the requests
            // its process raised and the questions about it; an exit the
            // opening fold replays from the log changes neither.
            let replayed = envelope.seq.is_some() && self.until_waited(&envelope.session_id);
            let kind = envelope.kind();
            let attached = self.session() == Some(&envelope.session_id);
            if matches!(kind, EventKind::FiberExited) && !replayed {
                self.queue.retire_session(&envelope.session_id);
                if attached {
                    self.retire_gone_prompt(&envelope.session_id);
                    self.note_stopped();
                }
            } else if matches!(kind, EventKind::FiberStarted) && attached {
                self.note_started();
            }
            self.observe_session_status(envelope);
        }
        if self.pass_line(&line, answer.as_ref()) {
            return Vec::new();
        }
        let mut lines = match self.home_answer(&line, answer.as_ref()) {
            Some(consumed) => consumed,
            None => match &line {
                Line::Hub(hub) => self.on_hub(hub, answer.as_ref()),
                Line::PreSessionExit(exit) => {
                    if let Some(session) = self
                        .outbox
                        .startup_mcp
                        .as_ref()
                        .map(|progress| progress.session.clone())
                    {
                        self.startup_failure(&session, exit.payload.error.clone());
                    }
                    Vec::new()
                }
                Line::Session(envelope) => self.on_session(envelope, answer.as_ref()),
            },
        };
        // A turn's end lets a message held on an account switch go.
        lines.extend(self.credential_idle());
        lines.extend(self.home_outgoing());
        // The `sessions` snapshot cruises the fold: its id rides
        // paired, so a failed write settles by the carried id.
        for sent in self.sessions_outgoing() {
            lines.push(self.outbox.fold_line(sent));
        }
        self.reconcile_attention();
        if matches!(&self.overlay, Overlay::Folding { landing: true, .. }) {
            if let Overlay::Folding { landing, .. } = &mut self.overlay {
                *landing = false;
            }
            self.land_pass();
        }
        lines.extend(self.launch_settled());
        lines
    }

    /// Settles the startup error before a generic subscribe or prompt
    /// refusal can consume the first prompt's draft.
    fn startup_failure(&mut self, session: &SessionId, error: contract::shapes::Failure) {
        let subscribe_ids: Vec<String> = self
            .outbox
            .tags()
            .filter_map(|(id, waiting)| {
                if let Waiting::Subscribe {
                    session: subscribed,
                    ..
                } = waiting
                    && subscribed == session
                {
                    Some(id.to_owned())
                } else {
                    None
                }
            })
            .collect();
        for id in subscribe_ids {
            self.outbox.settled(&id);
            self.outbox.answered(&id);
        }
        let prompt_id = self
            .outbox
            .pending
            .iter()
            .find_map(|(id, (kind, _))| (*kind == Kind::Prompt).then(|| id.clone()));
        if let Some(id) = prompt_id {
            self.rejected_session(&id, error.code, error.message, Some(session.clone()), None);
        } else {
            self.notices.push(error.code, error.message);
        }
        self.end_mcp_progress(session);
    }

    /// Settles the app and returns search commands only while the hub is up.
    pub(crate) fn settle_and_find_outgoing_if_up(&mut self) -> Vec<String> {
        self.settle();
        let mut outgoing = if self.outbox.is_up() {
            self.find_outgoing()
        } else {
            Vec::new()
        };
        outgoing.extend(self.poll_mcp_progress());
        outgoing.extend(self.poll_login_url());
        outgoing
    }

    /// Settles the app and returns any search commands the settle queued.
    pub(crate) fn settle_and_find_outgoing(&mut self) -> Vec<String> {
        self.settle();
        let mut outgoing = self.find_outgoing();
        outgoing.extend(self.poll_mcp_progress());
        outgoing.extend(self.poll_login_url());
        outgoing
    }

    /// Whether `name` changes the visible label for `id`: a repeated
    /// same-name status changes no rendered label, so the check only
    /// skips a redundant copy-on-write update and label refresh.
    // A same-name status redraws nothing: `Pages::set_session_labels`
    // returns when the name maps are equal, so always refreshing would
    // draw the same rows.
    #[cfg_attr(false, mutants::skip)]
    fn label_changed(names: &HashMap<SessionId, String>, id: &SessionId, name: &str) -> bool {
        names.get(id).map(String::as_str) != Some(name)
    }

    fn observe_session_status(&mut self, envelope: &Envelope) {
        if envelope.kind() != EventKind::SessionStatus {
            return;
        }
        let Some(status) = read!(envelope, SessionStatus) else {
            return;
        };
        let name = (status.named && !status.name.is_empty()).then_some(status.name);
        let names = Arc::make_mut(&mut self.session_names);
        let changed = match name {
            Some(name) => {
                if Self::label_changed(names, &envelope.session_id, &name) {
                    names.insert(envelope.session_id.clone(), name);
                    true
                } else {
                    false
                }
            }
            None => names.remove(&envelope.session_id).is_some(),
        };
        if changed {
            self.refresh_session_labels();
        }
    }

    fn session_labels(&mut self, rows: &[crate::home::Row]) {
        let names = Arc::make_mut(&mut self.session_names);
        for row in rows {
            let Some(status) = &row.status else {
                continue;
            };
            if status.named && !status.name.is_empty() {
                names.insert(row.id.clone(), status.name.clone());
            } else {
                names.remove(&row.id);
            }
        }
        self.refresh_session_labels();
    }

    fn refresh_session_labels(&mut self) {
        self.screen
            .pages_mut()
            .set_session_labels(Arc::clone(&self.session_names));
        if let Some(preview) = &mut self.preview {
            preview
                .pages
                .set_session_labels(Arc::clone(&self.session_names));
        }
        if let Overlay::Folding { fold, .. } = &mut self.overlay {
            fold.set_session_labels(Arc::clone(&self.session_names));
        }
        if let Some(open) = self.items.open.as_mut()
            && let Some(stashed) = open.stashed.as_mut()
        {
            stashed
                .pages_mut()
                .set_session_labels(Arc::clone(&self.session_names));
        }
    }

    /// Runs every loaded focus handler for the session on screen after
    /// a switch settles, then shows what the runs queued (`docs/tui.md`,
    /// "Input and focus"). Home runs with no session; a session screen
    /// carries the session and its halves.
    pub(crate) fn fire_focus_change(&mut self, session: Option<SessionId>) {
        self.close_extension_overlay_on_session_change(session.as_ref());
        let Some(renderer) = self.handle.get() else {
            return;
        };
        let halves = session
            .as_ref()
            .and_then(|session| self.pages().halves_for(session));
        let ctx = SessionCtx {
            session_id: session,
            halves,
        };
        renderer.on_focus(&ctx);
        for (code, text) in renderer.take_pending() {
            self.push_notice(ErrorCode::from_name(&code), text);
        }
    }

    /// Shows `text` as a notice under `code`.
    pub(crate) fn push_notice(&mut self, code: ErrorCode, text: String) {
        self.notices.push(code, text);
        // A newly visible notice can reserve conversation rows before settle.
        self.chrome.invalidate_placement();
    }

    /// Shows that opening `url` failed, on every failed attempt.
    pub(crate) fn link_failed(&mut self, url: &str) {
        self.notices.link_failed(url);
        self.chrome.invalidate_placement();
    }

    /// The first live block of the attached session while both layers of
    /// the reviewer notes are empty shows the notice naming the skill
    /// that sets them up. A later block stays silent, as does a block for
    /// another session, a failed read, or a session the terminal cannot
    /// bind: the notes are fixed for the session, so neither is read
    /// again.
    fn first_block_notice(&mut self, envelope: &Envelope) {
        if !is_block(envelope)
            || self.pass_open()
            || self.first_block_notice_done.contains(&envelope.session_id)
        {
            return;
        }
        if self.session() != Some(&envelope.session_id) {
            return;
        }
        let session = envelope.session_id.clone();
        let Ok(workspace) = self.reviewer_binding(&session) else {
            return;
        };
        let notes_empty = match self.configure_seam() {
            None => true,
            Some(seam) => match seam.reviewer_notes(&workspace) {
                Ok(notes) => {
                    notes.global.text.trim().is_empty() && notes.project.text.trim().is_empty()
                }
                Err(_) => return,
            },
        };
        self.first_block_notice_done.insert(session);
        if !notes_empty {
            return;
        }
        self.push_notice(ErrorCode::ReviewerSetup, FIRST_BLOCK_NOTICE.to_owned());
    }

    /// The workspace of `session`'s own row on home's list, and nothing
    /// else: the picked, chosen and launch workspaces can name another
    /// project's directory, or none on a remote home.
    fn reviewer_binding(&self, session: &SessionId) -> Result<PathBuf, &'static str> {
        let row = self
            .home
            .sessions
            .row(session)
            .ok_or("the session has not loaded yet")?;
        if row.workspace.is_empty() || row.project.is_empty() {
            return Err("this session has no project");
        }
        Ok(PathBuf::from(&row.workspace))
    }

    /// Births unborn notices and removes expired events; the frame calls
    /// it before each draw and again after, and `run_with` calls it
    /// before the first arm.
    pub(crate) fn sweep_notices(&mut self, now: Instant) {
        self.notices.sweep(now);
        // Notice birth or expiry changes the rows available to the conversation.
        self.chrome.invalidate_placement();
    }

    /// The hub could not be reached, or runs a schema this terminal cannot
    /// read: the notice for the first failure in a run, and a held `start`
    /// fails as if rejected.
    #[cfg(test)]
    pub(crate) fn connect_failed(&mut self, notice: String) {
        self.connect_failed_inner(notice);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn connect_failed_inner(&mut self, notice: String) {
        // Link-down and its notice change the working line and reserved rows.
        self.chrome.invalidate_placement();
        self.outbox.link = Link::Down;
        if self.notice_due() {
            self.notices.push(ErrorCode::ConnectionFailed, notice);
        }
        self.outbox.held.clear();
        if let Phase::Pending { command_id } = &self.phase {
            let id = command_id.clone();
            self.fail(&id);
        }
        self.launch_link_lost();
    }

    /// The hub connection ended; the loop retries it. A connection never
    /// connected, refused for its schema version, keeps the notice that
    /// says why.
    #[cfg(test)]
    pub(crate) fn disconnected(&mut self) {
        self.disconnected_inner();
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn disconnected_inner(&mut self) {
        // Disconnect changes the banner and may add the connection notice.
        self.chrome.invalidate_placement();
        self.passes.clear();
        // The pass ends here without folding: a `/copy` waiting on it
        // has nothing new to copy.
        self.copy_owed = false;
        // The pass ends here without folding: no landing recounts, so
        // an owed width ends with it.
        self.recount_owed = None;
        self.outbox.forget(&outbox::Waiting::Abandoned);
        self.end_overlay();
        if self.outbox.is_up() {
            self.outbox.link = Link::Down;
            self.notices
                .push(ErrorCode::ConnectionFailed, "Connection lost.".to_owned());
        }
        self.delete_command_link_lost();
        self.archive_command_link_lost();
        // A lost connection closes an open item view first, swapping the
        // screen back before anything clears it, and drops every wish:
        // the hub connection and its levels are gone.
        self.hooks_disconnected();
        self.drop_items();
        self.sessions_dropped();
        self.images_disconnected();
        self.recent_disconnected();
        self.picker_disconnected();
        self.find_lost();
        self.call_view_lost();
        self.rewind_lost();
        self.switch_link_lost();
        self.clear_link_lost();
        self.launch_link_lost();
        self.abandon_copy();
    }

    /// Applies a failed command write as its own input and settles once:
    /// commands never written fail as if rejected, so a draft they carried
    /// returns to an empty draft. A line already written and kept for
    /// resending keeps its pending entry and leaves the draft alone, so
    /// the next connection sends it again (`docs/invocation.md`, "The
    /// command line"). A close from the quit question that was never
    /// written keeps its resume line.
    pub(crate) fn on_write_failed(&mut self, unsent: &[String]) {
        self.write_failed_inner(unsent);
        self.settle();
    }

    /// Test entry point for a failed write.
    #[cfg(test)]
    pub(crate) fn write_failed(&mut self, unsent: &[String]) {
        self.on_write_failed(unsent);
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn write_failed_inner(&mut self, unsent: &[String]) {
        // A fold-cruising hub line settles by the id noted when it was
        // built: capture the carried ids before the disconnect below
        // drops their registry entries with their waits. A session line
        // parses its id as before.
        let carried: Vec<Option<String>> = unsent
            .iter()
            .map(|line| self.outbox.hub_id(line).map(|id| id.0))
            .collect();
        self.home_unsent(unsent);
        self.disconnected_inner();
        for (line, id) in unsent.iter().zip(carried) {
            if let Some(id) = id.or_else(|| {
                serde_json::from_str::<Value>(line)
                    .ok()
                    .and_then(|line| line.get("id").and_then(Value::as_str).map(str::to_owned))
            }) {
                self.write_failed_id(&id);
            }
        }
    }

    /// Test entry point for a failed tracked write: applies it as its
    /// own input and settles once, as the untracked test entry does.
    #[cfg(test)]
    pub(crate) fn write_failed_tracked(&mut self, unsent: &[Sent]) {
        self.write_failed_tracked_inner(unsent);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    /// The same settlement as the untracked path, keyed by the carried
    /// id, never parsed: a tampered line id cannot mis-settle.
    pub(crate) fn write_failed_tracked_inner(&mut self, unsent: &[Sent]) {
        let ids: Vec<String> = unsent.iter().map(|sent| sent.id.0.clone()).collect();
        self.home_unsent_tracked(unsent);
        self.disconnected_inner();
        for id in &ids {
            self.write_failed_id(id);
        }
    }

    /// Settles one unwritten command by its id: a lost line clears the
    /// clear wait, skips a kept line, drops a workspace change and fails
    /// the pending entry, settling a model, reply, steer or shell wait
    /// with its entry.
    fn write_failed_id(&mut self, id: &str) {
        if self.clear_lost(id) {
            return;
        }
        if self.outbox.is_kept(id) {
            return;
        }
        self.switch_failed(id);
        self.change_workspace_dropped(id);
        // A lost line settles a model, reply, steer or shell
        // wait with its entry: those register at queue time, so
        // the entry the failure pops is theirs. A fork wait drops
        // with its unwritten line, so it can be sent again. A find, commands
        // or offered-file wait has no entry to pop, so its own
        // exits settle it instead.
        if matches!(
            self.outbox.waiting(id),
            Some(Waiting::Model | Waiting::Reply | Waiting::Steer | Waiting::Shell | Waiting::Fork)
        ) {
            self.outbox.settled(id);
        }
        self.fail(id);
    }

    /// Whether the hub spoke a `hub_hello` this terminal reads, and the
    /// connection has not ended since.
    pub(crate) fn connected(&self) -> bool {
        self.outbox.is_up()
    }

    /// Whether a prompt or a steering message written to the hub still
    /// has no answer.
    pub(crate) fn awaiting_prompt_answer(&self) -> bool {
        self.connected()
            && self.outbox.pending.iter().any(|(id, (kind, _))| {
                matches!(kind, Kind::Prompt | Kind::Steer) && self.outbox.is_kept(id)
            })
    }

    /// The attached session, if any.
    pub(crate) fn session(&self) -> Option<&SessionId> {
        match &self.phase {
            Phase::Attached { session, .. } => Some(session),
            Phase::Starting | Phase::Pending { .. } => None,
        }
    }

    /// Shows a waiting `/pwd` notice once its session's root folds: the
    /// session attached before its `session_started` holds the notice
    /// until that fold, so the notice never reads "no session" for a
    /// session on screen. Any other line, or no waiting `/pwd`, leaves
    /// the wait alone.
    fn pwd_arrived(&mut self, envelope: &Envelope) {
        if envelope.kind() != EventKind::SessionStarted {
            return;
        }
        if !self.pwd_pending {
            return;
        }
        self.pwd_pending = false;
        if let Some(workspace) = self.panel_state.workspace() {
            self.push_notice(ErrorCode::Workspace, workspace.to_owned());
        }
    }

    /// Sets the screen size for wrapping and paging; a new width re-counts
    /// every page.
    pub(crate) fn set_size(&mut self, width: u16, height: u16) {
        self.set_size_inner(width, height);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn set_size_inner(&mut self, width: u16, height: u16) {
        // Resizing changes the split and every width- and height-bound row.
        self.chrome.invalidate_placement();
        self.screen.set_size(width, height);
        // A resize while open applies to both screens, so the restored
        // screen keeps the new size.
        if let Some(open) = self.items.open.as_mut()
            && let Some(stashed) = open.stashed.as_mut()
        {
            stashed.set_size(width, height);
        }
    }

    /// Number of models currently held by the picker catalogue.
    pub(crate) fn model_catalogue_len(&self) -> usize {
        self.model_picker.catalogue.models.len()
    }

    /// The terminal's size in columns and rows: what full-screen
    /// overlays clamp against.
    pub(crate) fn screen_size(&self) -> (u16, u16) {
        (self.screen.width(), self.screen.height())
    }

    /// Sets the zone the time of day under a prompt bubble shows
    /// (`docs/tui.md`, "Turns").
    pub(crate) fn set_zone(&mut self, zone: TimeZone) {
        self.screen.pages_mut().zone = zone.clone();
        if let Some(open) = self.items.open.as_mut()
            && let Some(stashed) = open.stashed.as_mut()
        {
            stashed.pages_mut().zone = zone;
        }
    }

    /// Records kitty's keyboard flags reply.
    pub(crate) fn set_kitty(&mut self) {
        self.kitty = true;
    }

    /// Whether detection saw kitty's keyboard flags.
    pub(crate) fn kitty(&self) -> bool {
        self.kitty
    }

    /// Records the graphics probe's answer: the terminal speaks kitty's
    /// graphics protocol (`docs/tui.md`, "Images").
    pub(crate) fn set_graphics(&mut self) {
        self.graphics = true;
        self.refresh_image_sizing();
    }

    /// Records whether a multiplexer (`TMUX` or `STY`) was set at
    /// startup, before any device-attributes reply can arrive.
    pub(crate) fn set_multiplexed(&mut self, multiplexed: bool) {
        self.multiplexed = multiplexed;
    }

    /// Records an iTerm2-family XTVERSION reply: the terminal speaks
    /// iTerm2's image protocol (`docs/tui.md`, "The logo").
    pub(crate) fn set_iterm(&mut self) {
        self.iterm = true;
    }

    /// Whether detection saw an iTerm2-family version reply.
    pub(crate) fn iterm(&self) -> bool {
        self.iterm
    }

    /// Records a Sixel device-attributes reply: the terminal speaks
    /// Sixel only with a measured cell inside the logo's bound, so an
    /// unmeasured or out-of-bound cell keeps the pixel logo for the
    /// session, silently (`docs/tui.md`, "The logo"). Inside a
    /// multiplexer the reply is the multiplexer's, so it arms nothing.
    pub(crate) fn set_sixel(&mut self) {
        if !self.multiplexed
            && self
                .measured_cell
                .is_some_and(crate::graphics::logo::cell_ok)
        {
            self.sixel = true;
            self.logo_cell_ok = true;
        }
    }

    /// Whether detection saw Sixel on a measured cell.
    pub(crate) fn sixel(&self) -> bool {
        self.sixel
    }

    /// Sets the measured cell beside the coalesced one: `None` while
    /// the tty reports no pixels. While Sixel is set, a resize re-gates
    /// the cell bound, so the logo follows the terminal
    /// (`docs/tui.md`, "The logo").
    pub(crate) fn set_measured_cell(&mut self, cell: Option<(u16, u16)>) {
        self.measured_cell = cell;
        if self.sixel {
            self.logo_cell_ok = cell.is_some_and(crate::graphics::logo::cell_ok);
        }
    }

    /// The measured cell in pixels, while the tty reports one.
    pub(crate) fn measured_cell(&self) -> Option<(u16, u16)> {
        self.measured_cell
    }

    /// Sets the depth the current look was resolved at, beside every
    /// look change (`docs/tui.md`, "The logo").
    pub(crate) fn set_logo_depth(&mut self, depth: crate::look::Depth) {
        self.logo_depth = depth;
    }

    /// Records a rejected kitty transmit for the logo's own id: the
    /// pixel logo stays for the session, with no retry and no notice
    /// (`docs/tui.md`, "The logo").
    pub(crate) fn set_logo_rejected(&mut self) {
        self.logo_rejected = true;
    }

    /// Whether the logo's kitty transmit was rejected this session.
    #[cfg(test)]
    pub(crate) fn logo_rejected(&self) -> bool {
        self.logo_rejected
    }

    /// Whether the measured cell passed the logo's bound for Sixel.
    #[cfg(test)]
    pub(crate) fn logo_cell_ok(&self) -> bool {
        self.logo_cell_ok
    }

    /// Sets flat mode in tests: the pixel logo draws, never an image.
    #[cfg(test)]
    pub(crate) fn set_flat(&mut self, flat: bool) {
        self.screen.pages_mut().set_flat(flat);
    }

    /// Sets one cell's size in pixels, for the placeholder grid, and
    /// resizes the inline images to it.
    pub(crate) fn set_cell(&mut self, cell: (u16, u16)) {
        self.cell = cell;
        self.refresh_image_sizing();
    }

    /// Whether images draw inline on the attached screen: the flag is
    /// on, graphics were detected, and the window is not flat
    /// (`docs/tui.md`, "Images", "Screen readers").
    fn inline_images(&self) -> bool {
        self.home.launch.inline_images && self.graphics
    }

    /// Resizes the attached and shown screens' images between the
    /// one-line form and the inline grid, recounting where the sizing
    /// changed. The attached screen is the stashed one while a
    /// transcript is swapped in; the shown one sizes too, for the
    /// settle back.
    fn refresh_image_sizing(&mut self) {
        let inline = self.inline_images();
        let cell = self.cell;
        // The converter is available when the launch names the running
        // executable, so a stored JPEG or WebP converts to PNG before
        // Kitty transmission (`docs/tui.md`, "Images").
        let converts = self.home.launch.fiber.is_some();
        let sizing_of = |flat: bool| {
            if inline && !flat {
                crate::image::Sizing::Inline { cell, converts }
            } else {
                crate::image::Sizing::Text
            }
        };
        let attached_flat = self.attached_screen().pages().ext.flat;
        let attached = sizing_of(attached_flat);
        self.attached_screen_mut()
            .pages_mut()
            .set_image_sizing(attached);
        if self
            .items
            .open
            .as_ref()
            .is_some_and(|open| open.stashed.is_some())
        {
            let shown_flat = self.screen.pages().ext.flat;
            let shown = sizing_of(shown_flat);
            self.screen.pages_mut().set_image_sizing(shown);
        }
    }

    /// The draft in the input box.
    pub(crate) fn input(&self) -> &Draft {
        &self.draft
    }

    /// Notes the input box's shown text slab and its first draft row,
    /// from the frame that drew it: the press and drag map their cells
    /// through it.
    pub(crate) fn note_input_area(&self, area: Rect, top: usize) {
        self.select.note_input(area, top);
    }

    /// Drops the input box's note, before the next frame notes its own.
    pub(crate) fn clear_input_note(&self) {
        self.select.clear_input_note();
        self.select.clear_notes();
    }

    /// Notes `surface`'s drawn text rows for the press, drag and copy
    /// mapping, from the frame that drew them.
    pub(crate) fn note_surface(&self, noted: NotedSurface) {
        self.select.note_surface(noted);
    }

    /// The session's name, if it has one.
    pub(crate) fn name(&self) -> Option<&str> {
        self.name.as_deref()
    }

    /// The width the draft wraps at: past the input box's stripe and
    /// gap, on home as in a session (`docs/tui.md`, "The input box").
    pub(crate) fn draft_width(&self) -> u16 {
        crate::surface::inset(self.column_width())
    }

    /// The input box's row count at `width`: the draft's wrapped rows,
    /// at most a third of the screen and at least one.
    pub(crate) fn input_height_at(&self, width: u16) -> usize {
        let cap = usize::from(self.screen.height() / 3).max(1);
        self.draft.rows(crate::surface::inset(width)).len().min(cap)
    }

    /// Whether the quit hint or the rail hint shows: armed by a first
    /// Ctrl+C, or while the rail holds focus. The quit
    /// question draws as an overlay, not through the hint.
    pub(crate) fn hint(&self) -> bool {
        self.armed_at.is_some() || self.rail_state.focused().is_some()
    }

    /// Whether new output arrived while scrolled up.
    pub(crate) fn has_new(&self) -> bool {
        self.screen.has_new()
    }

    /// The top wrapped row while scrolled up; `None` follows.
    pub(crate) fn top(&self) -> Option<usize> {
        self.screen.top()
    }

    /// The visible conversation rows: the shared placed area when a
    /// session layout exists, otherwise the screen less its built-in
    /// below-conversation rows.
    pub(crate) fn conversation_area_height(&self) -> usize {
        if let Some(placement) = self.chrome.conversation_placement(self) {
            return usize::from(placement.conversation(self).height);
        }
        let below = self.below_rows();
        usize::from(self.screen.height()).saturating_sub(below + self.narrow_rows(below))
    }

    pub(crate) fn conversation_height(&self) -> usize {
        let height = self.conversation_area_height();
        // The item view's header and footer leave only its body to scroll.
        if self.item_open() {
            height.saturating_sub(
                crate::view::item::ITEM_HEADER_ROWS + crate::view::item::ITEM_FOOTER_ROWS,
            )
        } else {
            height
        }
    }

    /// The rows below the conversation before the narrow layout's rows:
    /// the input box or the panel in its place, the steering queue, the
    /// banner, the badge and the hint.
    pub(crate) fn below_rows(&self) -> usize {
        self.below_rows_at(self.column_width())
    }

    /// The built-in below-conversation row count at `width`.
    pub(crate) fn below_rows_at(&self, width: u16) -> usize {
        // The same room the view draws the box and the panel in: the body
        // height, so the rows counted are the rows drawn
        // (`docs/tui.md`, "Layout").
        let room = usize::from(self.screen.height());
        let input = self.panel_at(width).map_or_else(
            || crate::surface::edged(self.input_height_at(width), room),
            |panel| crate::view::request::height(&panel, width, room),
        );
        let under = input
            + crate::view::steering_queue::count(self, width)
            + crate::view::working_line::count(self, width);
        // The notice rows draw above the working line, so their room is
        // what is left above it; the badge and hint draw above them.
        let hidden = self.hides_hooks_notice();
        let notices = self
            .notices
            .visible_drawn(|code, text| !hidden || !App::is_missing_hooks_refusal(code, text))
            .min(room.saturating_sub(under));
        under + notices + usize::from(self.badge().is_some()) + usize::from(self.hint())
    }

    /// Rows drawn over the conversation region, limited by its height.
    pub(crate) fn conversation_overlay_rows(&self, room: usize) -> usize {
        let hidden = self.hides_hooks_notice();
        let notices = self
            .notices
            .visible_drawn(|code, text| !hidden || !App::is_missing_hooks_refusal(code, text))
            .min(room);
        let after_notices = room.saturating_sub(notices);
        let badge = usize::from(after_notices > 0 && self.badge().is_some());
        let hint = usize::from(after_notices > badge && self.hint());
        notices + badge + hint
    }

    /// The approval panel, while it is open: its form laid out at the
    /// inset width, past the panel's stripe and gap (`docs/tui.md`,
    /// "Look"). The session asking shows its name when known, else its
    /// id (`docs/tui.md`, "An approval").
    pub(crate) fn panel(&self) -> Option<Panel> {
        self.panel_at(self.column_width())
    }

    /// The approval panel built at `width`, for a placement calculation.
    pub(crate) fn panel_at(&self, width: u16) -> Option<Panel> {
        let width = crate::surface::inset(width);
        self.queue.panel_with(width, &|id| {
            let name = self.home.sessions.row(id).map(|row| row.name.clone());
            if name.as_deref().is_some_and(|name| !name.is_empty()) {
                return name;
            }
            if self.session().is_some_and(|session| session == id) {
                self.name().map(str::to_owned)
            } else {
                None
            }
        })
    }

    /// The badge row while the panel is closed and requests wait
    /// (`docs/tui.md`, "An approval").
    pub(crate) fn badge(&self) -> Option<String> {
        self.queue.badge(usize::from(self.offer.aside()))
    }

    /// The resident conversation's lines, before wrapping.
    #[cfg(test)]
    pub(crate) fn lines(&self) -> Vec<ratatui::text::Line<'static>> {
        self.screen
            .pages()
            .rows()
            .into_iter()
            .map(|(line, _)| line)
            .collect()
    }

    /// Opens or closes what `target` names. The rows move, so a selection
    /// clears.
    #[cfg(test)]
    pub(crate) fn open(&mut self, target: Target) {
        self.open_inner(target);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn open_inner(&mut self, target: Target) {
        if self.screen.open(target) {
            self.clear_selection();
        }
    }

    /// The top row shown and every row: what a scroll bar draws.
    pub(crate) fn scroll(&self) -> (usize, usize) {
        self.screen.scroll_bar(self.conversation_height())
    }

    /// The lines drawing rows `[top, top + height)`.
    pub(crate) fn shown(&self, top: usize, height: usize) -> crate::window::Shown {
        self.screen.pages().shown(top, height)
    }

    /// The pinned header, if any: none while an item view covers the
    /// conversation or while following.
    pub(crate) fn pinned_row(&self) -> Option<crate::window::Pin> {
        if self.item_open() {
            return None;
        }
        self.screen.pin(self.conversation_height())
    }

    /// The seq ranges of pages the next frame needs and does not hold,
    /// each with its segment's session.
    pub(crate) fn needs(&self) -> Vec<(SessionId, RangeInclusive<Seq>)> {
        if self.pass_open() {
            return Vec::new();
        }
        self.screen.needs(self.conversation_height())
    }

    /// Folds a fetched range's durable lines into their pages, the
    /// window's segment: every line in a page shares its session.
    pub(crate) fn load(&mut self, session: &SessionId, lines: Vec<Envelope>) {
        self.load_inner(session, lines);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn load_inner(&mut self, session: &SessionId, lines: Vec<Envelope>) {
        self.screen.pages_mut().load(session, &lines);
        // A held landing's top, found again at the width the load counted.
        // The pass stays live while a stale page is still owed, after it
        // closed: the anchor lets go only once every stale page is counted
        // or failed.
        let live = self.pass_open() || self.screen.pages().stale_owed();
        if live && let Some(row) = self.screen.pages_mut().anchored_row() {
            self.screen.jump_kept(row);
        }
    }

    /// Loading `range` of segment `session` failed: its rows stay blank
    /// and the notice says why.
    /// A failed page ends a whole-turn copy waiting on dropped pages.
    #[cfg(test)]
    pub(crate) fn load_failed(
        &mut self,
        session: &SessionId,
        range: &RangeInclusive<Seq>,
        message: &str,
    ) {
        self.load_failed_inner(session, range, message);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn load_failed_inner(
        &mut self,
        session: &SessionId,
        range: &RangeInclusive<Seq>,
        message: &str,
    ) {
        self.screen.pages_mut().fail_range(session, range);
        if !self.pass_open() {
            self.screen.pages_mut().clear_anchor();
        }
        self.cancel_pending_turn();
        self.notices.push(
            ErrorCode::IoFailed,
            format!("Could not load history: {message}"),
        );
    }

    /// Scrolls so `row` is the top row, as dragging the scroll bar does.
    pub(crate) fn jump(&mut self, row: usize) {
        self.jump_inner(row);
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    pub(crate) fn jump_inner(&mut self, row: usize) {
        self.screen.pages_mut().clear_anchor();
        self.screen.jump(row);
    }

    /// The pages.
    pub(crate) fn pages(&self) -> &Pages {
        self.screen.pages()
    }

    /// Installs the ledger renderer for tests without recounting: the
    /// first counted draw calls once per distinct input, which is what
    /// the paging tests assert. Production installs through
    /// `use_renderer`, which counts every page again.
    #[cfg(test)]
    pub(crate) fn install_renderer(&mut self, renderer: Rc<dyn Renderer>) {
        self.set_renderer(renderer);
    }

    /// Installs `renderer` through the shared handle, creating its slot
    /// the first time: a renderer installed on another thread resolves
    /// to nothing there, so moving the app across threads installs
    /// afresh here.
    fn set_renderer(&mut self, renderer: Rc<dyn Renderer>) {
        if self.handle.get().is_none() {
            self.handle = Handle::create();
            self.screen.pages_mut().ext.handle = self.handle;
            if let Some(stashed) = self
                .items
                .open
                .as_mut()
                .and_then(|open| open.stashed.as_mut())
            {
                stashed.pages_mut().ext.handle = self.handle;
            }
        }
        self.handle.set(renderer);
        // A new renderer brings new TUI commands: refresh the `/` list
        // from it, covering both install paths.
        self.refresh_tui_commands();
    }

    /// Installs once, then invalidates every live displayed or folding cache.
    pub(crate) fn use_renderer(&mut self, renderer: Rc<dyn Renderer>) {
        self.set_renderer(renderer);
        {
            let pages = [
                Some(self.screen.pages_mut()),
                self.items
                    .open
                    .as_mut()
                    .and_then(|open| open.stashed.as_mut())
                    .map(|stashed| stashed.pages_mut()),
                if let Overlay::Folding { fold, .. } = &mut self.overlay {
                    Some(fold.as_mut())
                } else {
                    None
                },
            ];
            // Owners can share pending/failure state. Clear every cache before
            // any recount can enqueue notices or memoize failures for this install.
            for pages in pages.iter().flatten() {
                pages.ext.cache.clear();
            }
        }
        self.relayout();
        let pages = [
            Some(self.screen.pages_mut()),
            self.items
                .open
                .as_mut()
                .and_then(|open| open.stashed.as_mut())
                .map(|stashed| stashed.pages_mut()),
            if let Overlay::Folding { fold, .. } = &mut self.overlay {
                Some(fold.as_mut())
            } else {
                None
            },
        ];
        for pages in pages.into_iter().flatten() {
            pages.recount();
        }
    }

    /// Every live fold retains the event so a later swap cannot lose it.
    fn record_extensions(&mut self, envelope: &Envelope) {
        self.screen.pages_mut().record_extensions(envelope);
        if let Some(stashed) = self
            .items
            .open
            .as_mut()
            .and_then(|open| open.stashed.as_mut())
        {
            stashed.pages_mut().record_extensions(envelope);
        }
        if let Overlay::Folding { fold, .. } = &mut self.overlay {
            fold.record_extensions(envelope);
        }
    }

    /// `toggle_ledgers`: closes every ledger when all are open, else opens
    /// them all. Groups made later start the same way.
    #[cfg(test)]
    fn toggle_ledgers(&mut self) {
        self.toggle_ledgers_inner();
        self.settle();
    }

    /// Handles the route without settling; the caller owns the layout pass.
    fn toggle_ledgers_inner(&mut self) {
        self.screen.pages_mut().toggle_ledgers();
        self.clear_selection();
    }

    /// Ctrl+C clears, then quits: a second press before [`QUIT_WINDOW`]
    /// has passed since the first asks while sessions work, and quits
    /// otherwise; a later one re-arms.
    fn on_ctrl_c(&mut self, now: Instant) -> Effect {
        if !self.draft.is_empty() {
            self.draft.clear();
            self.armed_at = None;
            return Effect::None;
        }
        let quits = self
            .armed_at
            .and_then(|armed| armed.checked_add(QUIT_WINDOW))
            .is_some_and(|end| now < end);
        if quits {
            return self.quit();
        }
        self.armed_at = Some(now);
        Effect::None
    }

    fn on_hub(&mut self, hub: &HubLine, answer: Option<&answer::Answer<'_>>) -> Vec<String> {
        match hub.kind() {
            HubEventKind::HubHello if hub.schema_version == contract::SCHEMA_VERSION => {
                self.hub_hello_version(&hub.payload);
                // Held lines carry their ids into the fold: each is
                // paired in the registry once here, with the line as
                // flushed, so a failed flush settles by the carried id.
                let mut lines = Vec::new();
                for sent in std::mem::take(&mut self.outbox.held) {
                    self.outbox.note_hub_sent(&sent.id, &sent.line);
                    lines.push(sent.line);
                }
                lines.extend(self.reconnected());
                self.remote_home_owed = self.on_remote_hub();
                self.outbox.link = Link::Up;
                lines
            }
            HubEventKind::HubHello => {
                self.hub_hello_version(&hub.payload);
                // The hub was reached, so the refusal always says why.
                self.hub_reached();
                self.connect_failed_inner(format!(
                    "The hub runs schema version {}; this terminal reads {}.",
                    hub.schema_version,
                    contract::SCHEMA_VERSION
                ));
                self.outbox.link = Link::Refused;
                Vec::new()
            }
            HubEventKind::CommandAccepted => {
                let Some(answer) = answer else {
                    return Vec::new();
                };
                if answer.waiting == Some(Waiting::Fork)
                    && let Some(accepted) = read!(hub, CommandAccepted)
                {
                    return self
                        .rewind_send_accepted(&accepted, &Waiting::Fork)
                        .unwrap_or_default();
                }
                let id = answer.id;
                match &answer.waiting {
                    Some(Waiting::History) => {
                        if let Some(lines) = self.history_answered(id, answer.payload.get("result"))
                        {
                            return lines;
                        }
                    }
                    Some(Waiting::ImageFetch { .. }) | Some(Waiting::ImageDisplay { .. }) => {
                        if self.image_answered(id, answer.payload.get("result")) {
                            return Vec::new();
                        }
                    }
                    Some(Waiting::ClearClose) => self.clear_close_settled(id),
                    Some(Waiting::ClearStart) => {}
                    Some(Waiting::Dismiss(_)) => {}
                    Some(Waiting::Fork) => {}
                    Some(Waiting::RewindHistory) => {}
                    Some(Waiting::RewindSend) => {}
                    Some(Waiting::ChangeWorkspace(_)) => {}
                    Some(Waiting::Sessions) => {}
                    Some(Waiting::Abandoned) => {}
                    Some(
                        Waiting::Find
                        | Waiting::Commands
                        | Waiting::Model
                        | Waiting::Reply
                        | Waiting::OfferFile
                        | Waiting::Steer
                        | Waiting::Shell,
                    ) => {}
                    Some(
                        Waiting::Directories(..)
                        | Waiting::Subscribe { .. }
                        | Waiting::Stop
                        | Waiting::Delete
                        | Waiting::Archive
                        | Waiting::OfferImport
                        | Waiting::DeleteDiscovery(..)
                        | Waiting::DeleteStop { .. }
                        | Waiting::DeleteFinal(..)
                        | Waiting::ArchiveDiscovery(..)
                        | Waiting::ArchiveStop { .. }
                        | Waiting::ArchiveFinal(..)
                        | Waiting::Feed
                        | Waiting::Recent(..)
                        | Waiting::Close,
                    ) => {}
                    Some(
                        Waiting::Figures
                        | Waiting::Diff
                        | Waiting::Hooks
                        | Waiting::Branch
                        | Waiting::Quota
                        | Waiting::ArtifactPage
                        | Waiting::ConfigAsk
                        | Waiting::Credentials
                        | Waiting::CredentialSwitch
                        | Waiting::JobStop
                        | Waiting::JobInput,
                    ) => {}
                    None => {}
                }
                let session = hub
                    .payload
                    .get("result")
                    .and_then(|result| result.get("session_id"))
                    .and_then(Value::as_str)
                    .map(|id| SessionId(id.to_owned()));
                match (self.outbox.answered(id), session) {
                    (Some((Kind::Start, draft)), Some(session)) => {
                        if let Some(Waiting::ClearStart) = answer.waiting
                            && let Some(lines) = self.clear_start_accepted(id, session.clone())
                        {
                            lines
                        } else {
                            self.model_picker.start_model = None;
                            self.started(session, draft)
                        }
                    }
                    _ => Vec::new(),
                }
            }
            HubEventKind::CommandRejected => {
                if let Some(answer) = answer {
                    let id = answer.id;
                    let message = hub_string(&hub.payload, "message").unwrap_or_default();
                    let code = hub_code(&hub.payload);
                    if self.intercept_hooks_offer(id, code.name(), &message) {
                        return Vec::new();
                    }
                    match &answer.waiting {
                        Some(Waiting::ClearStart) => {
                            if self.clear_rejected(id, code.clone(), &message) {
                                return Vec::new();
                            }
                        }
                        Some(Waiting::ClearClose) => self.clear_close_settled(id),
                        Some(Waiting::ImageFetch { .. }) | Some(Waiting::ImageDisplay { .. }) => {
                            if self.image_rejected(id, &message) {
                                return Vec::new();
                            }
                        }
                        Some(waiting @ (Waiting::Fork | Waiting::RewindSend)) => {
                            if self.rewind_hub_refused(id, code.clone(), &message, waiting) {
                                return Vec::new();
                            }
                        }
                        Some(Waiting::History) => {
                            if self.history_rejected(id, code.clone(), &message) {
                                return Vec::new();
                            }
                        }
                        Some(Waiting::ChangeWorkspace(_)) => {
                            self.change_workspace_hub_refused(id, code.name());
                        }
                        Some(Waiting::Dismiss(_)) => {}
                        Some(Waiting::RewindHistory) => {}
                        Some(Waiting::Sessions) => {}
                        Some(Waiting::Abandoned) => {}
                        Some(
                            Waiting::Find
                            | Waiting::Commands
                            | Waiting::Model
                            | Waiting::Reply
                            | Waiting::OfferFile
                            | Waiting::Steer
                            | Waiting::Shell,
                        ) => {}
                        Some(Waiting::ConfigAsk) => {
                            self.outbox.settled(id);
                            self.config_views_refused(id, &message);
                        }
                        Some(Waiting::Credentials) | Some(Waiting::CredentialSwitch) => {
                            self.credential_hub_refused(id);
                            self.outbox.settled(id);
                            self.config_views_refused(id, &message);
                        }
                        Some(Waiting::Figures) | Some(Waiting::Diff) => {
                            self.outbox.settled(id);
                            self.session_views_refused(id, &message);
                        }
                        Some(Waiting::Hooks) => {
                            self.hooks_hub_refused(id);
                            self.outbox.settled(id);
                        }
                        Some(Waiting::Branch) | Some(Waiting::Quota) => {}
                        Some(Waiting::ArtifactPage) => {}
                        Some(Waiting::JobStop) | Some(Waiting::JobInput) => {
                            self.outbox.settled(id);
                        }
                        Some(
                            Waiting::Directories(..)
                            | Waiting::Subscribe { .. }
                            | Waiting::Stop
                            | Waiting::Delete
                            | Waiting::Archive
                            | Waiting::OfferImport
                            | Waiting::DeleteDiscovery(..)
                            | Waiting::DeleteStop { .. }
                            | Waiting::DeleteFinal(..)
                            | Waiting::ArchiveDiscovery(..)
                            | Waiting::ArchiveStop { .. }
                            | Waiting::ArchiveFinal(..)
                            | Waiting::Feed
                            | Waiting::Recent(..)
                            | Waiting::Close,
                        ) => {}
                        None => {}
                    }
                    self.offer.file_refused(id, &code, &message);
                    // The refusal carries its session in the payload,
                    // as a closed stream does; without one the row lands
                    // on the attached session.
                    let session = hub_string(&hub.payload, "session_id").map(SessionId);
                    let closing = code == ErrorCode::Closing;
                    self.rejected_session(id, code, message, session, answer.waiting.clone());
                    // The panel's refusal clears its query next, so the
                    // generic refusal still seeing it proves it settled
                    // first.
                    if answer.waiting == Some(Waiting::Branch)
                        || answer.waiting == Some(Waiting::Quota)
                    {
                        self.outbox.settled(id);
                        self.panel_refused(id, closing)
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                }
            }
            HubEventKind::Attention => {
                self.attention_line(&hub.payload);
                Vec::new()
            }
            // The hub holds no subscription for the open session any more:
            // keep what arrived, say so, and leave the retry to a reopen.
            HubEventKind::StreamReopened => {
                // A reopening ends a `history` wait at once: its late
                // answer folds nowhere.
                self.rewind_reopened();
                Vec::new()
            }
            HubEventKind::StreamClosed => {
                let closed = hub_string(&hub.payload, "session_id");
                if closed.as_deref() == self.session().map(|session| session.0.as_str())
                    && let Some(session) = closed
                {
                    self.notices.push_identified(
                        ErrorCode::StreamClosed,
                        session,
                        STREAM_CLOSED.to_owned(),
                    );
                }
                Vec::new()
            }
            HubEventKind::Keepers => Vec::new(),
            HubEventKind::SessionLeft => {
                if let Some(session) = hub_string(&hub.payload, "session_id") {
                    self.end_mcp_progress(&SessionId(session));
                }
                Vec::new()
            }
            HubEventKind::DeviceChanged
            | HubEventKind::SessionDeleted
            | HubEventKind::SessionArchived
            | HubEventKind::Unknown(_) => Vec::new(),
        }
    }

    /// `start` was accepted: attach with a `full` connection, ask for the
    /// session's `/` commands, then send `draft` as its first prompt. A
    /// started session is the attached one.
    fn started(&mut self, session: SessionId, draft: Draft) -> Vec<String> {
        self.attach(session.clone());
        let mut lines = vec![
            self.subscribe(&session, SubscribeLevel::Full),
            self.ask_commands(&session),
        ];
        if !self.has_after_start_command() {
            lines.extend(self.start_mcp_progress(&session));
            lines.push(self.first_prompt(&session, draft));
        }
        lines
    }

    /// A transcript-visible shell run in flight, and whether it sends:
    /// a pending `Kind::Shell` entry with a parseable draft is a run the
    /// person typed, answered only when the command ends. Mixed sends
    /// read as sending. `None` once every run settles.
    pub(crate) fn shell_running_send(&self) -> Option<bool> {
        let mut running = None;
        let mut ids: Vec<&String> = self.outbox.pending.keys().collect();
        ids.sort();
        for id in ids {
            let Some((kind, draft)) = self.outbox.pending.get(id) else {
                continue;
            };
            if *kind == Kind::Shell
                && let Some((_, send)) = shell::parse(&draft.expand())
            {
                running = Some(running.unwrap_or(false) || send);
            }
        }
        running
    }

    /// A command the terminal sent was rejected: a notice, and its draft
    /// back in the box when the box is empty. A rejected `cancel`
    /// shows nothing; after a rejected `start` the next Enter tries again.
    /// A session link's refusal lands on the attached session; the hub
    /// arm names its session outright.
    fn rejected(&mut self, id: &str, code: ErrorCode, message: String) {
        let session = self.session().cloned();
        // Carries no owner: a model refusal routes by tag in `refused`
        // and never reaches here, while replies settle their own tag.
        self.rejected_session(id, code, message, session, None);
    }

    /// A command the terminal sent was refused for `session`: the
    /// notice, the refused shell run's error row on that session's
    /// pages, and the draft back in the box when the box is empty.
    /// `waiting` is the answer's captured owner, if any. A refused
    /// `model` command routes once here, by tag: `refused` sends model
    /// refusals here without probing, and the hub arm names its own.
    /// A refusal from a session that is no longer attached stays silent;
    /// another refusal reports through the shared path below, and the wait
    /// settles with it. Callers that never carry a model refusal pass none.
    fn rejected_session(
        &mut self,
        id: &str,
        code: ErrorCode,
        message: String,
        session: Option<SessionId>,
        waiting: Option<Waiting>,
    ) {
        // Order seam: the panel's refusal clears `asked` next, so the
        // generic refusal still seeing it proves it settled first.
        #[cfg(test)]
        {
            self.rejected_saw_panel_asked = self.panel_state.asked_is(id);
        }
        if waiting == Some(Waiting::Model) {
            // A refused `model` command drops the writes its acceptance
            // would have made. A refusal from a different session stays
            // silent, and the wait settles with the entry it would close.
            let dropped = session
                .as_ref()
                .is_some_and(|refused| self.session() != Some(refused));
            self.model_picker_rejected(id);
            if dropped {
                self.outbox.answered(id);
                self.outbox.settled(id);
                return;
            }
            self.outbox.settled(id);
        }
        // A session-less process exit carries the specific startup error.
        let retain_startup = matches!(&code, ErrorCode::Closing | ErrorCode::SessionNotFound)
            && matches!(self.outbox.pending.get(id), Some((Kind::Prompt, _)))
            && session.as_ref().is_some_and(|refused| {
                self.session() == Some(refused)
                    && self
                        .outbox
                        .startup_mcp
                        .as_ref()
                        .is_some_and(|progress| progress.session == *refused)
            });
        let startup_session = if !retain_startup
            && matches!(&code, ErrorCode::Closing | ErrorCode::SessionNotFound)
        {
            match waiting.as_ref() {
                Some(Waiting::Subscribe {
                    session: subscribed,
                    ..
                }) if self.session() == Some(subscribed)
                    && session.as_ref().is_none_or(|refused| refused == subscribed) =>
                {
                    Some(subscribed.clone())
                }
                _ if matches!(self.outbox.pending.get(id), Some((Kind::Prompt, _)))
                    && let Some(attached) = self.session()
                    && session.as_ref().is_none_or(|refused| refused == attached) =>
                {
                    Some(attached.clone())
                }
                _ => None,
            }
        } else {
            None
        };
        if let Some(session) = startup_session {
            self.end_mcp_progress(&session);
        }
        if !retain_startup
            && let Some(session) = session.as_ref()
            && self
                .outbox
                .pending
                .get(id)
                .is_some_and(|(kind, _)| *kind == Kind::Prompt)
            && self
                .outbox
                .startup_mcp
                .as_ref()
                .is_some_and(|progress| progress.session == *session)
        {
            self.end_mcp_progress(session);
        }
        match self.outbox.pending.get(id) {
            None => {}
            // Another client may have dropped or amended the row first.
            Some((Kind::Cancel | Kind::SteerDrop, _)) => {
                self.outbox.pending.remove(id);
            }
            Some((
                kind @ (Kind::Start
                | Kind::Prompt
                | Kind::Steer
                | Kind::Reply
                | Kind::Shell
                | Kind::Command
                | Kind::Reload
                | Kind::Import(_)),
                draft,
            )) => {
                // A refused shell run shows its error on a transcript
                // row: the command with `<code>: <message>` as it
                // arrived. Any other refusal keeps the notice and the
                // draft alone.
                let row = if *kind == Kind::Shell {
                    shell::parse(&draft.expand())
                        .map(|(command, _)| shell::error_row(command, &code, &message))
                } else {
                    None
                };
                if !retain_startup {
                    self.notices.push(code, message);
                }
                self.fail(id);
                if let Some(row) = row {
                    let session = session.or_else(|| self.session().cloned());
                    if let Some(session) = session {
                        let pages = self.fold_pages(&session);
                        // The run's own row, when it drew one, becomes the
                        // error row; a refusal before any start adds it.
                        if !pages.end_shell(id, row.clone()) {
                            pages.add_shell(Some(row));
                        }
                    }
                }
            }
        }
        // A refusal settles the command: its kept line goes out no more.
        self.outbox.answered(id);
    }

    /// An accepted `import`: one report overlay naming what the import
    /// copied and left behind, and no notices, since imported items
    /// apply on the next reload. Returns whether the report opened; a
    /// late or duplicate answer finds no entry and changes nothing.
    fn import_answered(&mut self, source: Option<String>, accepted: &CommandAccepted) -> bool {
        let Some(CommandResult::Import {
            imported,
            left_behind,
        }) = &accepted.result
        else {
            return false;
        };
        self.open_import_report(source, imported.clone(), left_behind.clone());
        true
    }

    /// A run ended with `item`, when it has one: the live row of `id`
    /// becomes `item`, a row that already ended keeps its ending, and a
    /// run with no row of its own, or no id, adds its row. Whether the
    /// pages changed.
    fn shell_ended(&mut self, session: &SessionId, id: Option<&str>, item: Option<String>) -> bool {
        let Some(item) = item else {
            return false;
        };
        let pages = self.fold_pages(session);
        let Some(id) = id else {
            return pages.add_shell(Some(item));
        };
        match pages.end_live_shell(id, item.clone()) {
            Ended::Replaced => true,
            Ended::Already => false,
            Ended::None => pages.add_shell(Some(item)),
        }
    }

    /// Settles an accepted command through its pending entry: the entry
    /// closes once, whatever surface shows. An accepted `import` opens
    /// exactly one of its report or one refusal notice; a late or
    /// duplicate answer finds no entry and changes nothing. An answer
    /// the terminal cannot read as a command answer still closes a
    /// pending `import` entry, with the refusal path's one notice, and
    /// leaves every other kind untouched.
    fn accepted_settled(
        &mut self,
        envelope: &Envelope,
        accepted: Option<&CommandAccepted>,
    ) -> Option<(Kind, Draft)> {
        let id = envelope.payload.get("command_id")?.as_str()?;
        let entry = match accepted {
            Some(_) => self.outbox.answered(id),
            // An unparseable accept closes only a pending import: any
            // other kind keeps its silent drop.
            None if matches!(self.outbox.pending.get(id), Some((Kind::Import(_), _))) => {
                self.outbox.answered(id)
            }
            None => return None,
        };
        if let Some((Kind::Reload, _)) = entry.as_ref() {
            self.notices.reloaded();
        }
        if let Some((Kind::Import(source), _)) = entry.as_ref() {
            let opened = accepted.is_some_and(|answer| {
                self.import_answered(source.map(|s| s.name()).map(str::to_owned), answer)
            });
            if !opened {
                self.notices
                    .push(refusal_code(&envelope.payload), refusal(&envelope.payload));
            }
        }
        entry
    }

    /// Settles a command answer from any session but the attached one:
    /// an accept closes its pending entry, taking the change-workspace
    /// accept when `move_from` is set; a rejection naming a command id
    /// takes the change-workspace refusal when `move_from` is set and
    /// then the refusal path. Returns the lines to send.
    fn settle_command_answer(
        &mut self,
        envelope: &Envelope,
        move_from: Option<(&SessionId, &SessionId)>,
        waiting: Option<&Waiting>,
    ) -> Vec<String> {
        let mut send = Vec::new();
        match envelope.kind().section() {
            Section::CommandAcknowledgements(kind) => match kind {
                CommandAcknowledgement::CommandAccepted => {
                    let accepted = read!(envelope, CommandAccepted);
                    if let Some(accepted) = accepted.as_ref() {
                        self.mcp_progress_answer(&accepted.command_id.0, accepted.result.as_ref());
                    }
                    self.accepted_settled(envelope, accepted.as_ref());
                    if let Some(accepted) = accepted {
                        send.extend(
                            move_from
                                .and_then(|(old, session)| {
                                    self.change_workspace_accepted(old, session, &accepted)
                                })
                                .unwrap_or_default(),
                        );
                    }
                }
                CommandAcknowledgement::CommandRejected => {
                    if let Some(rejected) = read!(envelope, CommandRejected)
                        && let Some(id) = rejected.command_id
                    {
                        self.mcp_progress_answer(&id.0, None);
                        if move_from.is_some() {
                            self.change_workspace_refused(&id.0, &rejected.code);
                        }
                        if waiting == Some(&Waiting::Model)
                            && rejected.code != ErrorCode::DuplicateCommand
                        {
                            // Keep the source session: a refusal from a
                            // session no longer on screen stays silent.
                            self.rejected_session(
                                &id.0,
                                rejected.code,
                                rejected.message,
                                Some(envelope.session_id.clone()),
                                waiting.cloned(),
                            );
                        } else {
                            self.refused(&id.0, &rejected.code, rejected.message, waiting.cloned());
                        }
                    }
                }
            },
            Section::ProcessBoundary(_)
            | Section::SessionAndTurn(_)
            | Section::Actions(_)
            | Section::Approval(_)
            | Section::Interactions(_)
            | Section::RepositoryCode(_)
            | Section::UsageAndNotices(_)
            | Section::Preamble(_)
            | Section::OpeningMessage(_)
            | Section::Compaction(_)
            | Section::McpServers(_)
            | Section::Extensions(_)
            | Section::Jobs(_)
            | Section::Unknown => {}
        }
        // A `/fork` answered by a session no longer on screen does not
        // move the terminal, so its wait ends here.
        if waiting == Some(&Waiting::Fork)
            && let Some(id) = envelope.payload.get("command_id").and_then(Value::as_str)
        {
            self.outbox.settled(id);
            self.switch_abandoned(id);
        }
        send
    }

    /// Drops a pending command, returning its draft to an empty box.
    fn fail(&mut self, id: &str) {
        if let Some((kind, draft)) = self.outbox.fail(id) {
            self.apply_failed(id, kind, draft);
        }
    }

    /// Applies a popped command's failure: its draft back in an empty
    /// box, `Starting` after a `start`, the queue and the offer after a
    /// `reply`. The only place reaching them for a failure.
    pub(crate) fn apply_failed(&mut self, id: &str, kind: Kind, draft: Draft) {
        if self.draft.is_empty() {
            self.draft.put_back(draft);
        }
        if kind == Kind::Start {
            self.phase = Phase::Starting;
            self.clear_after_start_command();
        }
        if kind == Kind::Reply {
            self.queue.restore(id);
            self.offer.restore(id);
        }
    }

    /// Folds one session line, returning command lines to send.
    fn on_session(
        &mut self,
        envelope: &Envelope,
        answer: Option<&answer::Answer<'_>>,
    ) -> Vec<String> {
        let move_from = match answer.and_then(|answer| answer.waiting.as_ref()) {
            Some(Waiting::ChangeWorkspace(old)) => match answer.map(|answer| &answer.from) {
                Some(answer::Source::Session(session)) => Some((old, *session)),
                Some(answer::Source::Hub) | None => None,
            },
            Some(Waiting::ClearClose) => {
                if let Some(answer) = answer {
                    self.clear_close_settled(answer.id);
                }
                None
            }
            Some(Waiting::Dismiss(_)) => None,
            Some(Waiting::Fork) => None,
            Some(Waiting::RewindHistory) => None,
            Some(Waiting::RewindSend) => None,
            Some(Waiting::ClearStart) => None,
            Some(Waiting::History) => None,
            Some(Waiting::ImageFetch { .. }) | Some(Waiting::ImageDisplay { .. }) => None,
            Some(Waiting::Sessions) => None,
            Some(Waiting::Abandoned) => None,
            Some(
                Waiting::Directories(..)
                | Waiting::Subscribe { .. }
                | Waiting::Stop
                | Waiting::Delete
                | Waiting::Archive
                | Waiting::OfferImport
                | Waiting::DeleteDiscovery(..)
                | Waiting::DeleteStop { .. }
                | Waiting::DeleteFinal(..)
                | Waiting::ArchiveDiscovery(..)
                | Waiting::ArchiveStop { .. }
                | Waiting::ArchiveFinal(..)
                | Waiting::Feed
                | Waiting::Recent(..)
                | Waiting::Close,
            ) => None,
            Some(
                Waiting::Figures
                | Waiting::Diff
                | Waiting::Hooks
                | Waiting::Branch
                | Waiting::Quota
                | Waiting::ArtifactPage
                | Waiting::ConfigAsk
                | Waiting::Credentials
                | Waiting::CredentialSwitch
                | Waiting::JobStop
                | Waiting::JobInput,
            ) => None,
            Some(
                Waiting::Find
                | Waiting::Commands
                | Waiting::Model
                | Waiting::Reply
                | Waiting::OfferFile
                | Waiting::Steer
                | Waiting::Shell,
            ) => None,
            None => None,
        };
        // A `job_stop` or `job_input` answer settles its tag here so the
        // item-session and other-session exits below, which clear the
        // pending entry and return before `items_line`, do not leave it.
        let waiting = answer.and_then(|answer| answer.waiting.as_ref());
        if envelope.kind() == EventKind::FiberExited
            && self
                .outbox
                .startup_mcp
                .as_ref()
                .is_some_and(|progress| progress.session == envelope.session_id)
            && let Some(exited) = read!(envelope, FiberExited)
            && let Some(error) = exited.error
        {
            self.startup_failure(&envelope.session_id, error);
        }
        if matches!(
            envelope.kind(),
            EventKind::TurnStarted | EventKind::FiberExited
        ) {
            self.end_mcp_progress(&envelope.session_id);
        }
        if (waiting == Some(&Waiting::JobStop) || waiting == Some(&Waiting::JobInput))
            && let Some(id) = envelope.payload.get("command_id").and_then(Value::as_str)
        {
            self.outbox.settled(id);
        }
        // A find, steer or shell answer settles its tag here for the
        // same reason: a delegate's steer answers on its item session,
        // and any answer can arrive on another session after a switch.
        // Only answers settle, never a `shell_command` row naming the
        // same run, and the attached arms settle again below.
        if matches!(
            envelope.kind(),
            EventKind::CommandAccepted | EventKind::CommandRejected
        ) && let Some(id) = envelope.payload.get("command_id").and_then(Value::as_str)
            && matches!(
                waiting,
                Some(Waiting::Find | Waiting::Steer | Waiting::Shell)
            )
        {
            self.outbox.settled(id);
        }
        // The queue takes every session's requests; everything else is the
        // attached session's alone.
        if approvals::KINDS.contains(&envelope.kind()) {
            self.queue.fold(envelope);
            self.request_arrived(envelope);
        }
        // A `reply` answer runs its handler only for the reply tag:
        // any other id keeps today's fall-through, which finds no
        // `reply` pending and folds nothing.
        let mut send = if waiting == Some(&Waiting::Reply) {
            self.reply_ack(envelope)
        } else {
            Vec::new()
        };
        // An account switch holds a message until it is answered, from
        // whichever session is on screen by then.
        send.extend(self.credential_released(envelope));
        // A `model` command's acceptance settles what it waited on,
        // from its own session: choosing may span a switch, but a late
        // accept after one, or another session's, names no row.
        if envelope.kind() == EventKind::CommandAccepted
            && let Some(accepted) = read!(envelope, CommandAccepted)
        {
            let id = accepted.command_id.0.clone();
            // The credential switch's answer settles its tag: the save
            // folds only for its own id, and any other id leaves its
            // owner's tag alone.
            if answer.and_then(|answer| answer.waiting.as_ref()) == Some(&Waiting::CredentialSwitch)
            {
                self.outbox.settled(&id);
            }
            if waiting == Some(&Waiting::Model) {
                self.model_picker_accepted(&id, &envelope.session_id);
                // Another session's accept names no row, and its wait
                // stays for the own session's answer still to come.
                if Some(&envelope.session_id) == self.session() {
                    self.outbox.settled(&id);
                }
            }
            self.credential_accepted(&accepted);
        }
        // The open delegate's lines fold into the swapped screen, never
        // touching the attached busy flag; their command answers still
        // settle below, as any non-attached session's do.
        if self.is_item_session(&envelope.session_id) {
            self.item_session_line(envelope);
            // The open delegate's own envelopes also fold its
            // Session figures, so the card can follow its view.
            if self.delegate_session().as_ref() == Some(&envelope.session_id) {
                self.panel_state.fold_delegate(envelope);
            }
            send.extend(self.settle_command_answer(envelope, move_from, waiting));
            return send;
        }
        if self.session() != Some(&envelope.session_id) {
            // A resent command for another session settles its pending
            // entry when its answer arrives, as on screen
            // (`docs/invocation.md`, "The command line"). `reply_ack`
            // above already settled a `reply`, including its decline's
            // `cancel`, so a second settle here finds nothing to do. An
            // accepted import opens its report on whatever surface
            // shows, through the same settle as the attached session's.
            // No `commands_answered`: a `commands` answer from
            // another session is ignored, and a resent command
            // needs only its pending entry closed.
            send.extend(self.settle_command_answer(envelope, move_from, waiting));
            return send;
        }
        // The search's fetch answers here, never in the pages: its lines
        // fold into the scan and go no further. A Find-tagged answer
        // with no fetch falls through to the folds below.
        if waiting == Some(&Waiting::Find)
            && let Some(lines) = self.find_answered(envelope)
        {
            send.extend(lines);
            return send;
        }
        send.extend(self.panel_line(envelope, answer));
        if envelope.kind() == EventKind::ModelChanged
            && let Some(changed) = read!(envelope, contract::events::ModelChanged)
        {
            self.panel_state
                .choice_folded(changed.after.credential.as_deref());
        }
        self.pwd_arrived(envelope);
        self.first_block_notice(envelope);
        self.items_line(envelope);
        self.output_line(envelope);
        send.extend(self.session_views_line(envelope, answer));
        send.extend(self.config_views_line(envelope, answer));
        if envelope.kind() == EventKind::TurnStarted
            && let Some(started) = read!(envelope, TurnStarted)
        {
            self.history.saw(&envelope.session_id, &started.input);
        }
        let folding = self.folding(&envelope.session_id);
        let kept = self.kept_skips(&envelope.session_id, envelope.seq);
        let applied = if kept {
            Applied {
                changed: false,
                busy: None,
            }
        } else {
            self.fold_pages(&envelope.session_id).apply(envelope)
        };
        let mut changed = applied.changed;
        match envelope.kind().section() {
            contract::events::Section::ProcessBoundary(kind) => match kind {
                contract::events::ProcessBoundaryKind::FiberStarted
                | contract::events::ProcessBoundaryKind::FiberExited => {
                    changed |= !kept && self.fold_pages(&envelope.session_id).settle_shells();
                }
            },
            contract::events::Section::SessionAndTurn(kind) => match kind {
                contract::events::SessionAndTurnKind::ShellCommand => {
                    if let Some(ran) = read!(envelope, ShellCommand) {
                        let id = ran.command_id.as_ref().map(|id| id.0.as_str());
                        changed |= !kept
                            && self.shell_ended(&envelope.session_id, id, Some(shell::ran(&ran)));
                    }
                }
                // A `!` run draws from the line that records its start, in
                // every client, before the command runs.
                contract::events::SessionAndTurnKind::ShellCommandStarted => {
                    if let Some(started) = read!(envelope, ShellCommandStarted) {
                        let head = shell::live_head(&started.command, true);
                        changed |= !kept
                            && self
                                .fold_pages(&envelope.session_id)
                                .start_shell(&started.command_id.0, head);
                    }
                }
                contract::events::SessionAndTurnKind::ShellCommandDelta => {
                    if let Some(delta) = read!(envelope, ShellCommandDelta) {
                        changed |= self
                            .fold_pages(&envelope.session_id)
                            .stream_shell(&delta.command_id.0, &delta.text);
                    }
                }
                // The next process, or this one's exit, ends the runs the last
                // left running: their ending was never written.
                contract::events::SessionAndTurnKind::TurnStarted => {
                    self.record_extensions(envelope);
                    // The halves changed under the installed renderer:
                    // refresh TUI eligibility before re-querying the session.
                    self.refresh_tui_commands();
                    if self.outbox.is_up() {
                        send.push(self.ask_commands(&envelope.session_id));
                    }
                }
                contract::events::SessionAndTurnKind::SessionNamed => {
                    if let Some(named) = read!(envelope, SessionNamed) {
                        self.name = named.name;
                    }
                }
                contract::events::SessionAndTurnKind::SteeringQueue => {
                    if let Some(queue) = read!(envelope, SteeringQueue) {
                        self.fold_attached_queue(&queue);
                    }
                }
                contract::events::SessionAndTurnKind::SessionStarted
                | contract::events::SessionAndTurnKind::ReviewerDisabled
                | contract::events::SessionAndTurnKind::WorkspaceIdentified
                | contract::events::SessionAndTurnKind::Rewound
                | contract::events::SessionAndTurnKind::Moved
                | contract::events::SessionAndTurnKind::StepStarted
                | contract::events::SessionAndTurnKind::TurnCompleted
                | contract::events::SessionAndTurnKind::SteeringApplied
                | contract::events::SessionAndTurnKind::DirectoryAdded
                | contract::events::SessionAndTurnKind::Archived
                | contract::events::SessionAndTurnKind::Clients
                | contract::events::SessionAndTurnKind::SessionStatus
                | contract::events::SessionAndTurnKind::ContextAdded => {}
            },
            contract::events::Section::Actions(_) => {}
            contract::events::Section::Approval(_) => {}
            contract::events::Section::Interactions(_) => {}
            contract::events::Section::RepositoryCode(kind) => match kind {
                contract::events::RepositoryCodeKind::RepositoryCodeOffered
                | contract::events::RepositoryCodeKind::RepositoryCodeResolved => {
                    // Replacing the held offer, or resolving it away, drops
                    // the source view with it: its retired ask settles.
                    let asked = self.offer.source_asked();
                    self.offer.fold(envelope);
                    if let Some(asked) = asked
                        && self.offer.source_asked().is_none()
                    {
                        self.outbox.settled(&asked);
                    }
                }
            },
            contract::events::Section::UsageAndNotices(kind) => match kind {
                contract::events::UsageAndNoticeKind::UsageRecorded => {
                    self.config_views_usage(envelope)
                }
                contract::events::UsageAndNoticeKind::Notice => {
                    if let Some(notice) = read!(envelope, Notice) {
                        self.notices.push(notice.code.clone(), notice.message);
                    }
                }
                contract::events::UsageAndNoticeKind::QuotaNoticed
                | contract::events::UsageAndNoticeKind::QuotaRearmed
                | contract::events::UsageAndNoticeKind::RetryScheduled => {}
            },
            contract::events::Section::Preamble(_) => {}
            contract::events::Section::OpeningMessage(_) => {}
            contract::events::Section::Compaction(_) => {}
            contract::events::Section::McpServers(kind) => match kind {
                // An offer's approval loads extensions with no `reloaded`,
                // so `extensions_loaded` asks too: their commands join the
                // list (`docs/events.md`, "`extensions_loaded`"). A turn
                // start may change the runnable set, so `turn_started` asks
                // too (`docs/invocation.md`, "What each command does").
                // `docs/tui.md`, "When two extensions want one slot": the
                // conflict notice comes once per contender set until
                // `/reload`, so a reload clears the dedupe before re-merging.
                contract::events::McpServerKind::Reloaded => {
                    self.record_extensions(envelope);
                    self.completion.conflict_noticed.clear();
                    // The halves changed under the installed renderer:
                    // refresh TUI eligibility before re-querying the session.
                    self.refresh_tui_commands();
                    if self.outbox.is_up() {
                        send.push(self.ask_commands(&envelope.session_id));
                    }
                }
                contract::events::McpServerKind::McpServerFailed
                | contract::events::McpServerKind::McpServerReady => {}
            },
            contract::events::Section::Extensions(kind) => match kind {
                contract::events::ExtensionKind::ExtensionsLoaded => {
                    self.record_extensions(envelope);
                    // The halves changed under the installed renderer:
                    // refresh TUI eligibility before re-querying the session.
                    self.refresh_tui_commands();
                    if self.outbox.is_up() {
                        send.push(self.ask_commands(&envelope.session_id));
                    }
                }
                contract::events::ExtensionKind::ExtensionUi => self.extension_status(envelope),
                contract::events::ExtensionKind::ExtensionStateSet
                | contract::events::ExtensionKind::ExtensionStateUnset
                | contract::events::ExtensionKind::ExtensionMessage
                | contract::events::ExtensionKind::ExtensionLog
                | contract::events::ExtensionKind::ExtensionExec => {}
            },
            contract::events::Section::Jobs(_) => {}
            contract::events::Section::CommandAcknowledgements(kind) => match kind {
                contract::events::CommandAcknowledgement::CommandAccepted => {
                    let accepted = read!(envelope, CommandAccepted);
                    if let Some(accepted) = accepted.as_ref() {
                        self.mcp_progress_answer(&accepted.command_id.0, accepted.result.as_ref());
                    }
                    let sent = self.accepted_settled(envelope, accepted.as_ref());
                    if let Some(accepted) = accepted {
                        if let Some(lines) = move_from.and_then(|(old, session)| {
                            self.change_workspace_accepted(old, session, &accepted)
                        }) {
                            send.extend(lines);
                        }
                        if waiting == Some(&Waiting::Commands) {
                            self.commands_answered(&accepted);
                            if self.completion.commands_id.is_none()
                                && let Effect::Send(lines) = self.run_after_start_command()
                            {
                                send.extend(lines);
                            }
                            // Only a `commands` result clears the wait: any
                            // other result keeps the id, and the tag with it.
                            if self.completion.commands_id.as_deref()
                                != Some(accepted.command_id.0.as_str())
                            {
                                self.outbox.settled(&accepted.command_id.0);
                            }
                        }
                        // The ask outlives the wait: an answer settles the
                        // tag but leaves the ask for a late second answer,
                        // so the handler runs on the ask and settles on
                        // the tag.
                        let file_answered = self.offer.file_answered(&accepted);
                        if file_answered && waiting == Some(&Waiting::OfferFile) {
                            self.outbox.settled(&accepted.command_id.0);
                        }
                        changed |= file_answered;
                        let shell = sent.filter(|(kind, _)| *kind == Kind::Shell);
                        let item = shell.and_then(|(_, draft)| {
                            shell::answered(&draft.expand(), accepted.result)
                        });
                        let id = accepted.command_id.0;
                        changed |= !kept && self.shell_ended(&envelope.session_id, Some(&id), item);
                    }
                }
                contract::events::CommandAcknowledgement::CommandRejected => {
                    if let Some(rejected) = read!(envelope, CommandRejected)
                        && let Some(id) = rejected.command_id
                    {
                        self.mcp_progress_answer(&id.0, None);
                        if move_from.is_some() {
                            self.change_workspace_refused(&id.0, &rejected.code);
                        }
                        // A `duplicate_command` refusal keeps the ask, and
                        // the tag with it; any other refusal settles the
                        // tag. The handler runs on the ask, which outlives
                        // the wait: a refusal after the answer still shows.
                        if self
                            .offer
                            .file_refused(&id.0, &rejected.code, &rejected.message)
                            && waiting == Some(&Waiting::OfferFile)
                        {
                            self.outbox.settled(&id.0);
                        }
                        self.refused(&id.0, &rejected.code, rejected.message, waiting.cloned());
                    }
                }
            },
            contract::events::Section::Unknown => {}
        }
        if let Some(busy) = applied.busy {
            if folding {
                if let Overlay::Folding { busy: held, .. } = &mut self.overlay {
                    *held = Some(busy);
                }
            } else {
                self.set_busy(busy);
            }
        }
        if changed && !folding {
            self.attached_screen_mut().changed();
        }
        send
    }

    fn set_busy(&mut self, busy: bool) {
        if let Phase::Attached { busy: flag, .. } = &mut self.phase {
            let ending = *flag && !busy;
            *flag = busy;
            if ending {
                // The turn applied every pending choice: the applied
                // shares go with it.
                self.notices.clear_code_all(ErrorCode::SwitchPending);
            }
        }
    }

    /// PageUp and PageDown on a question whose preview overflows move the
    /// preview a page of its visible rows; `false` when the key goes on
    /// (`docs/tui.md`, "Keys").
    pub(crate) fn scroll_panel_preview(&mut self, key: &Key) -> bool {
        let up = if *key == Key::PageUp {
            true
        } else if *key == Key::PageDown {
            false
        } else {
            return false;
        };
        let width = self.screen.width();
        let room = usize::from(self.screen.height());
        let Some(panel) = self.panel_at(width) else {
            return false;
        };
        if panel.preview == 0 {
            return false;
        }
        let (total, page) = crate::view::request::preview_extent(&panel, width, room);
        self.queue.scroll_preview(up, total, page)
    }

    /// PageUp and PageDown move by the conversation height less one.
    /// The input boundary owns the layout pass. While an opening pass
    /// runs, the screen stays as it was, so the page is dropped.
    fn page_inner(&mut self, up: bool) {
        if self.pass_open() {
            return;
        }
        let height = self.conversation_height();
        self.screen.page(up, height);
    }
}

/// Whether a terminal multiplexer wraps the terminal: `TMUX` (tmux) or
/// `STY` (screen) is set in `is_set`'s environment.
pub(crate) fn in_multiplexer(is_set: &dyn Fn(&str) -> bool) -> bool {
    is_set("TMUX") || is_set("STY")
}

/// The text parts of a message, joined.
pub(crate) fn text_of(parts: &[ContentPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            ContentPart::Text { text } => Some(text.as_str()),
            ContentPart::Image { .. } | ContentPart::Pdf(_) | ContentPart::Unknown => None,
        })
        .collect()
}

/// The text of the notice for a `stream_closed` on the open session
/// (`docs/tui.md`, "Notices").
const STREAM_CLOSED: &str =
    "this session's log can't be read past here; reopen the session to try again";

fn hub_string(payload: &Map<String, Value>, key: &str) -> Option<String> {
    payload.get(key).and_then(Value::as_str).map(str::to_owned)
}

/// A hub `command_rejected`'s code: `malformed` when its answer carries
/// none the terminal can read as a command answer.
fn hub_code(payload: &Map<String, Value>) -> ErrorCode {
    match hub_string(payload, "code") {
        Some(code) => ErrorCode::from_name(&code),
        None => ErrorCode::Malformed,
    }
}

/// Whether a session line is the reviewer blocking a call: its deny, or an
/// escalation to the person whose cause is a block (`docs/events.md`,
/// `permission_requested`). A failed review has no verdict, so
/// `reviewer_failed` is not one (`docs/permissions.md`, "What happens on a
/// block").
fn is_block(envelope: &Envelope) -> bool {
    let payload = &envelope.payload;
    let word = |key: &str| payload.get(key).and_then(Value::as_str);
    match envelope.kind().section() {
        Section::Approval(kind) => match kind {
            ApprovalKind::PermissionResolved => {
                // A failed review denies with its `error` where no person
                // can answer.
                word("decided_by") == Some("reviewer")
                    && word("decision") == Some("deny")
                    && !payload.contains_key("error")
            }
            ApprovalKind::PermissionRequested => {
                let cause = payload
                    .get("escalation")
                    .and_then(|escalation| escalation.get("cause"))
                    .and_then(Value::as_str);
                matches!(cause, Some("consecutive_blocks" | "session_blocks"))
            }
        },
        Section::ProcessBoundary(_)
        | Section::SessionAndTurn(_)
        | Section::Actions(_)
        | Section::Interactions(_)
        | Section::RepositoryCode(_)
        | Section::UsageAndNotices(_)
        | Section::Preamble(_)
        | Section::OpeningMessage(_)
        | Section::Compaction(_)
        | Section::McpServers(_)
        | Section::Extensions(_)
        | Section::Jobs(_)
        | Section::CommandAcknowledgements(_)
        | Section::Unknown => false,
    }
}

#[cfg(test)]
mod delegate_steering_tests;

#[cfg(test)]
#[path = "app_tests.rs"]
mod tests;
