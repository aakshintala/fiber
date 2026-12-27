//! Home's state on the app: the launch description, whether a `start`
//! went out, and what home draws (`docs/tui.md`, "Home"). The data it
//! draws lives in [`crate::home`]; this module is `App`'s home.

use serde_json::Value;

use std::cell::Cell;
use std::collections::BTreeSet;

use ratatui::style::{Modifier, Style};
use ratatui::text::Span;

use super::{App, Effect, Kind};
use crate::graphics::logo::Shown;
use crate::home::{
    Chip, Header, HomeScreen, Launch, Left, ListLine, Section, Sessions, Spot, State, cascade_line,
    delete_line, from_status, import_head, line,
};
use crate::keys::{Edit, Key};
use crate::link::Line;
use crate::mouse::{Target, TargetId};
use contract::commands::hub::Start;
use contract::{ErrorCode, SessionId};

mod chips;
mod open;
mod open_at;
mod prompt;
mod recent;
mod reset;
mod typed;
mod workspace;

use open::Subscriptions;
use prompt::{Prompt, Questions};
use recent::Recent;
use workspace::Chooser;

/// Finds a fold immediately after a deleted row when its borrowed key changed.
pub(super) fn renamed_fold_after_removal(
    before: &[Spot],
    now: &[Spot],
    at: usize,
) -> Option<usize> {
    let Spot::Entry(deleted) = *before.get(at)? else {
        return None;
    };
    let fold = *before.get(at + 1)?;
    if !matches!(fold, Spot::More(key) | Spot::Archived(key) if key == deleted) {
        return None;
    }
    let position = before
        .get(..at)
        .unwrap_or_default()
        .iter()
        .rev()
        .find_map(|stop| now.iter().position(|candidate| candidate == stop))
        .map_or(0, |anchor| anchor + 1);
    let candidate = *now.get(position)?;
    matches!(
        (fold, candidate),
        (Spot::More(_), Spot::More(_)) | (Spot::Archived(_), Spot::Archived(_))
    )
    .then_some(position)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ListFocus {
    FirstStop,
    FirstExited,
    Row(u64),
}

/// Home's state: the launch description, and whether a `start` went out in
/// this run, which hides the input box's placeholder.
pub(super) struct Home {
    /// What the terminal knows about where it was launched.
    pub(super) launch: Launch,
    /// The hub's build as `fiber --version` writes it, when the latest
    /// `hub_hello` named another version or commit than this terminal's.
    pub(super) hub_other: Option<String>,
    /// A `start` went out in this run.
    prompted: bool,
    /// The first-run import offer is still eligible: resolved once,
    /// cleared by Esc or by its accepted answer, never re-resolved,
    /// so a receipt landing mid-run neither retracts a shown offer
    /// nor re-fires a dismissed one.
    pub(super) import_offer: bool,
    /// The offer's pending state still owes its hub read: set on a
    /// remote home, whose receipts live on the hub machine past a link
    /// the startup resolve cannot use. The first outgoing pass reads
    /// it from the hub and clears this, so the read runs once.
    pub(super) import_owed: bool,
    /// The chip focused last: ↓ from the entry bar and ↑ from the
    /// first row land here while drawn, else on the workspace chip.
    /// Always a chip; starts `Spot::Workspace`.
    pub(super) last_chip: Spot,
    /// The session list: live rows from the feed, exited rows from `recent`.
    pub(super) sessions: Sessions,
    /// The feed, recent pages and scoped project counts.
    recent: Recent,
    /// This connection's subscriptions, the session opening and the
    /// lowering lines queued.
    subs: Subscriptions,
    /// The first-stage subscribe's retry context, while it waits for an
    /// answer: its id, session, credential and reconnect hold.
    pub(super) opening_retry: Option<(String, SessionId, Option<String>, bool)>,
    /// The target the next home frame focuses, if a list open asked for it.
    focus_list: Option<ListFocus>,
    /// The session list's scroll offset: the wheel over its rows moves
    /// it, focus unmoved, and the frame clamps it to the rows past its
    /// window.
    list_scroll: Cell<usize>,
    /// A rejected `start`'s message, above the box until the next `start`
    /// goes out.
    blockers: Vec<String>,
    /// Credential-fix metadata parallel to `blockers`.
    blocker_keys: Vec<bool>,
    /// The workspace chooser: the picked workspace, the new worktree
    /// switch and the picker.
    chooser: Chooser,
    /// The foot's question, the stops and deletes waiting for their
    /// answers, and the quit question's closes.
    questions: Questions,
    /// The keys of the rows a `Delete` or `Backspace` sent a removal for,
    /// until they leave: a focused one hands the selection on.
    removing: BTreeSet<u64>,
    /// The list's stops at the last frame while `removing` holds a row.
    list_before: Vec<Spot>,
    /// The attached session left after it was attached: a `session_left`
    /// for it arrived while attached, and no live status or fresh attach
    /// has superseded it. While it names the attached session, quitting
    /// prints no resume line for it: the session is dead. An exited row
    /// from before the attach sets no marker: the session is live and
    /// resuming, and still gets its line.
    pub(super) left_after_attach: Option<SessionId>,
    /// The session home came from, while its row is live: `→` and `Esc`
    /// go back to it, and the foot names the way back.
    pub(super) came_from: Option<SessionId>,
}

impl Home {
    /// Home for `launch`: no rows, no prompts, the workspace chip focused.
    pub(super) fn new(launch: Launch) -> Home {
        // A remote home owes the offer its hub read: the receipts live
        // on the hub machine, past the link the startup resolve cannot
        // use. A local home resolves from its own seam at startup.
        let import_owed = matches!(launch.location, crate::home::LaunchLocation::Remote { .. });
        Home {
            launch,
            hub_other: None,
            prompted: false,
            import_offer: false,
            import_owed,
            sessions: Sessions::default(),
            recent: Recent::default(),
            subs: Subscriptions::default(),
            opening_retry: None,
            focus_list: None,
            list_scroll: Cell::new(0),
            last_chip: Spot::Workspace,
            blockers: Vec::new(),
            blocker_keys: Vec::new(),
            chooser: Chooser::default(),
            questions: Questions::default(),
            removing: BTreeSet::new(),
            list_before: Vec::new(),
            left_after_attach: None,
            came_from: None,
        }
    }

    /// The launch project that sections and row text compare against;
    /// a listed hub has none.
    pub(super) fn launch_project(&self) -> Option<&str> {
        self.launch.location.project()
    }

    /// The project `prompt_history` names: the launch project, else
    /// the project of the chosen workspace's newest row.
    pub(super) fn history_project(&self) -> Option<String> {
        self.launch
            .location
            .project()
            .or_else(|| {
                self.chooser
                    .chosen()
                    .and_then(|workspace| self.sessions.project_of(workspace))
            })
            .map(str::to_owned)
    }
}

/// One bold key with its dim label, joined by dim ` · `.
fn hint_key(spans: &mut Vec<Span<'static>>, key: &str, label: &str) {
    if !spans.is_empty() {
        spans.push(Span::styled(
            " · ",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    spans.push(Span::styled(
        key.to_owned(),
        Style::new().add_modifier(Modifier::BOLD),
    ));
    spans.push(Span::styled(
        format!(" {label}"),
        Style::new().add_modifier(Modifier::DIM),
    ));
}

/// The back part of the foot hint: `→ or Esc back to the session`
/// naming the action's first bound key, or `→ back to the session`
/// when the action holds no key. The `→` part is always present while
/// the back key is live: plain `→` is the arrow, like `↑↓`.
fn hint_back(spans: &mut Vec<Span<'static>>, esc: Option<&str>) {
    if !spans.is_empty() {
        spans.push(Span::styled(
            " · ",
            Style::new().add_modifier(Modifier::DIM),
        ));
    }
    spans.push(Span::styled("→", Style::new().add_modifier(Modifier::BOLD)));
    if let Some(key) = esc {
        spans.push(Span::styled(
            " or ",
            Style::new().add_modifier(Modifier::DIM),
        ));
        spans.push(Span::styled(
            key.to_owned(),
            Style::new().add_modifier(Modifier::BOLD),
        ));
    }
    spans.push(Span::styled(
        " back",
        Style::new().add_modifier(Modifier::DIM),
    ));
}

use crate::home::{Foot, HomeFootPart};

/// Adds one complete hint part, retaining its separator as a styled span.
fn push_home_foot_part(
    parts: &mut Vec<HomeFootPart>,
    line: ratatui::text::Line<'static>,
    mandatory: bool,
) {
    parts.push(HomeFootPart { line, mandatory });
}

/// Adds one complete key and label, with its separator stored separately.
fn push_home_foot_key(parts: &mut Vec<HomeFootPart>, key: &str, label: &str, mandatory: bool) {
    let mut spans = Vec::new();
    hint_key(&mut spans, key, label);
    push_home_foot_part(parts, ratatui::text::Line::from(spans), mandatory);
}

/// Ordered Home hint parts, from the open action to the mandatory quit tail.
fn home_foot_parts(
    open: Option<String>,
    project: Option<String>,
    delete: Option<(String, &'static str)>,
    archive: Option<(String, &'static str)>,
    key_map: Option<String>,
    back: bool,
    esc: Option<String>,
) -> Vec<HomeFootPart> {
    let mut parts = Vec::new();
    if let Some(label) = open {
        push_home_foot_key(&mut parts, &label, "open", false);
    }
    push_home_foot_key(&mut parts, "↑↓", "move", false);
    if back {
        let mut spans = Vec::new();
        hint_back(&mut spans, esc.as_deref());
        push_home_foot_part(&mut parts, ratatui::text::Line::from(spans), false);
    }
    if project.is_some() {
        push_home_foot_key(&mut parts, "Shift+↑↓", "project", false);
    }
    if let Some((label, action)) = delete {
        push_home_foot_key(&mut parts, &label, action, false);
    }
    if let Some((label, action)) = archive {
        push_home_foot_key(&mut parts, &label, action, false);
    }
    if let Some(label) = key_map {
        push_home_foot_key(&mut parts, &label, "keys", true);
    }
    push_home_foot_key(&mut parts, "Ctrl+C", "quit", true);
    parts
}

impl App {
    /// Replaces home blocker lines with a reader result and its click flags.
    pub(crate) fn set_home_blockers(&mut self, lines: Vec<String>, keys: Vec<bool>) {
        self.home.blockers = lines;
        self.home.blocker_keys = keys;
    }

    /// Stores the launch description as home and applies it.
    pub(crate) fn set_home(&mut self, launch: Launch) {
        self.home = Home::new(launch);
        self.apply_launch();
    }

    /// Applies home's launch: its reduced-motion, scope, project, rail and
    /// image sizing, and opens the picker when there is no workspace.
    /// `App::new` runs it for the seed and `set_home` for the real launch.
    pub(super) fn apply_launch(&mut self) {
        self.set_reduced_motion(self.home.launch.reduced_motion);
        // The picker's scope starts from launch, then from what
        // `/scoped-models` saves.
        self.model_picker.scoped = self.home.launch.scoped_models.clone();
        self.sync_project();
        if self.home.no_workspace() {
            self.open_picker();
        }
        // A launch that saved the rail hidden starts with it hidden;
        // this is the launch's state, not a person-caused hide, so it
        // queues nothing.
        if self.home.launch.rail_hidden {
            self.chrome.hide_rail();
        }
        // The launch carries `tui.inline_images`: size the images now
        // that it is known.
        self.refresh_image_sizing();
    }

    /// Stores bare `fiber`'s `--model` and `-c`, normalized into the
    /// per-run layer: each `start` carries them in `overrides`
    /// (`docs/invocation.md`, "Commands and flags"). The loop calls it once with
    /// the launch description's layer, before the first frame.
    pub(crate) fn set_launch_overrides(&mut self, overrides: Vec<String>) {
        self.launch_overrides = overrides;
    }

    /// Whether home draws: no session is attached, and neither the key
    /// map nor the approval panel covers the screen.
    pub(crate) fn on_home(&self) -> bool {
        self.session().is_none() && self.keymap_top().is_none() && self.panel().is_none()
    }

    /// Whether the quit question is open, on home or not: while it is,
    /// every key goes to it first.
    pub(crate) fn quit_open(&self) -> bool {
        matches!(
            self.home.questions.prompt(),
            Some(Prompt::Quit) | Some(Prompt::CloseAll { .. }) | Some(Prompt::Stop { .. })
        )
    }

    /// Whether the clear question is open, on home or not: while it is,
    /// every key goes to it first.
    pub(crate) fn clear_open(&self) -> bool {
        matches!(self.home.questions.prompt(), Some(Prompt::Clear { .. }))
    }

    /// The clear question, while open: the old session's name, what it
    /// waits on, and whether Enter staged its `start`.
    pub(crate) fn clear_question(&self) -> Option<(String, String, bool)> {
        match self.home.questions.prompt() {
            Some(Prompt::Clear {
                name, waiting, now, ..
            }) => Some((name.clone(), waiting.clone(), *now)),
            _ => None,
        }
    }

    /// The session list's scroll offset: what the frame's window
    /// starts at, after clamping it to the rows past the window.
    pub(crate) fn home_list_scroll(&self) -> usize {
        self.home.list_scroll.get()
    }

    /// Moves the session list's scroll offset, as the wheel over its
    /// rows asks. The next frame clamps it to the rows past its
    /// window, and pulls a focused row outside the window into view.
    pub(crate) fn set_home_list_scroll(&self, start: usize) {
        self.home.list_scroll.set(start);
    }

    /// What home draws, or `None` unless [`App::on_home`] holds.
    /// What draws in the logo's cells: the image form for a known
    /// protocol at colour depth, never flat, never after a rejection or a
    /// cell-gate failure, else the pixel logo (`docs/tui.md`, "The logo").
    fn logo_shown(&self) -> Shown {
        if self.logo_depth == crate::look::Depth::NoColour {
            return Shown::Pixels;
        }
        if self.screen.pages().ext.flat {
            return Shown::Pixels;
        }
        if self.logo_rejected {
            return Shown::Pixels;
        }
        if self.graphics {
            return Shown::Kitty;
        }
        if self.iterm {
            return Shown::Blank;
        }
        if self.sixel && self.logo_cell_ok {
            return Shown::Blank;
        }
        Shown::Pixels
    }

    pub(crate) fn home_screen(&self) -> Option<HomeScreen> {
        if !self.on_home() {
            return None;
        }
        let home = &self.home;
        // The workspace in use: the picked one, else the launch
        // directory. Clicking its chip opens the workspace picker. With
        // none the chip reads `[no workspace]`, so no segment shows.
        let segment = self.home_workspace().map(|workspace| {
            workspace
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .filter(|name| !name.is_empty())
                .unwrap_or_else(|| workspace.display().to_string())
        });
        // The delete question names the session and everything
        // `--cascade` would add; the frame wraps and scrolls it. The
        // command's question draws over the attached session instead.
        let command_question = self.delete_command_home_question();
        let (question, question_scroll) = match home.questions.prompt() {
            Some(Prompt::Delete { .. }) if self.command_owns_prompt() => command_question
                .map(|(question, scroll)| (Some(question), scroll))
                .unwrap_or((None, 0)),
            Some(Prompt::Delete { id, expect, scroll }) => (
                home.sessions.row(id).map(|row| match expect {
                    None => delete_line(row),
                    Some(expect) => cascade_line(
                        row,
                        &expect
                            .iter()
                            .filter(|session| **session != row.id)
                            .cloned()
                            .collect::<Vec<_>>(),
                    ),
                }),
                *scroll,
            ),
            // The first-run import offer draws its own frame when Home
            // has no other prompt; it stays out of the question slot
            // while another view owns the question.

            // The quit question draws through the hint below, recomputed
            // every frame; the close-all, stop and clear questions draw
            // as overlays from what was fixed when they opened.
            Some(Prompt::Quit)
            | Some(Prompt::CloseAll { .. })
            | Some(Prompt::Stop { .. })
            | Some(Prompt::Clear { .. })
            | Some(Prompt::HooksOffer(_)) => (None, 0),
            None if self.import_offer_open() => (Some(import_head()), 0),
            None => (None, 0),
        };
        // The foot names each action by its first bound key, leaving
        // an unbound action's part out with its joiner; Ctrl+C cannot
        // be rebound, so its hint stays fixed. The quit hint replaces
        // the foot while Ctrl+C is armed.
        let sections = home.sessions.sections(home.launch_project());
        let label_inputs: Vec<&str> = sections
            .iter()
            .map(|section| {
                Some(section.path)
                    .filter(|path| !path.is_empty())
                    .unwrap_or(&section.name)
            })
            .collect();
        let labels = crate::home::project_labels(&label_inputs);
        let (delete_action, archive_action) = match self.focus {
            Some(TargetId::Home(Spot::Entry(key) | Spot::Stop(key))) => {
                self.home.sessions.by_key(key).map_or((None, None), |row| {
                    if row.state == State::Unreadable {
                        (None, None)
                    } else if self.home.sessions.is_archived(&row.id) {
                        (Some("delete"), None)
                    } else if row.left.is_some() {
                        (Some("delete"), Some("archive"))
                    } else {
                        (Some("stop"), None)
                    }
                })
            }
            _ => (None, None),
        };
        let (mut waiting_count, mut working, mut retrying, mut crashed, mut ready) =
            (0usize, 0usize, 0usize, 0usize, 0usize);
        let mut spend = 0.0;
        let mut live_count = 0usize;
        let mut list = Vec::new();
        let wall = self.rail_state().wall();
        for (section, label) in sections.into_iter().zip(labels) {
            let count = section.total.unwrap_or(section.exited.len());
            let section_spend = section
                .live
                .iter()
                .fold(0.0, |spend, row| spend + row.spend);
            let waiting = section
                .live
                .iter()
                .filter(|row| row.left.is_none() && row.state == State::Waiting)
                .count();
            // The `More` key resolves before the rows below move out of
            // the section: it names the first hidden loaded row, else the
            // section's last loaded row, else a live row. The archived
            // head's key resolves with it, naming the first loaded
            // archived row instead when one is loaded.
            let more = more_key(&section);
            let archived = archived_key(&section);
            list.push(ListLine::Head {
                start: section.start,
                name: label.text,
                dim_name: label.dim,
                live: section.live.len(),
                spend: crate::format::money(section_spend),
                waiting,
            });
            for row in section.live {
                live_count += 1;
                spend += row.spend;
                if row.left == Some(Left::Crashed) {
                    crashed += 1;
                } else {
                    match row.state {
                        State::Waiting => waiting_count += 1,
                        State::Working | State::Jobs => working += 1,
                        State::Retrying => retrying += 1,
                        State::Idle => ready += 1,
                        State::Unreadable => {}
                    }
                }
                let status = row.status.as_ref();
                let stop = row.left.is_none() && row.state != State::Unreadable;
                // A closing row keeps no ⌥N on home, even before the
                // rail sheds its card.
                let number = (!row.status.as_ref().is_some_and(|status| status.closing))
                    .then(|| self.rail_state().number(&row.id))
                    .flatten();
                list.push(ListLine::Live {
                    key: row.key,
                    number,
                    glyph: self.motion.glyph(row).to_owned(),
                    name: crate::home::title(row),
                    word: crate::view::rail::word(row),
                    tone: crate::view::rail::tone(row),
                    since: status
                        .map(|status| crate::view::rail::elapsed(status.since, wall))
                        .unwrap_or_default(),
                    stop,
                    id: row.id.0.clone(),
                    turns: status.and_then(|status| status.turns),
                    branch: status
                        .and_then(|status| status.git.as_ref().and_then(|git| git.branch.clone())),
                    spend: crate::format::money(row.spend),
                    context: status.and_then(|status| {
                        status.context.as_ref().map(|context| {
                            context
                                .tokens
                                .saturating_mul(100)
                                .checked_div(context.window)
                                .unwrap_or(0)
                        })
                    }),
                    wait: if row.state == State::Unreadable {
                        row.note.clone().or_else(|| Some(self.unreadable_reason()))
                    } else {
                        row.note.clone().or_else(|| row.waiting.clone())
                    },
                });
            }
            crashed += section
                .exited
                .iter()
                .filter(|row| row.left == Some(Left::Crashed))
                .count();
            // The header draws the hub's total when one is held,
            // counting loaded rows only before the first scoped answer.
            if count > 0 {
                list.push(ListLine::ExitedHead { count });
            }
            for row in section.exited.iter().take(section.shown_exited) {
                list.push(ListLine::Exited {
                    key: row.key,
                    // An exited row draws its ✕: Backspace and the
                    // cross archive it through the hub.
                    stop: true,
                    glyph: "○",
                    name: crate::home::title(row),
                    id: row.id.0.clone(),
                    turns: row.status.as_ref().and_then(|status| status.turns),
                    spend: crate::format::money(row.spend),
                    since: row.status.as_ref().map(|status| status.since),
                });
            }
            // `More` draws total-minus-shown when a total is held,
            // saturating so a total below loaded rows never underflows.
            if count > section.shown_exited {
                list.push(ListLine::More {
                    key: more,
                    count: count.saturating_sub(section.shown_exited),
                });
            }
            // The archived fold draws its head when the hub held a count
            // or rows loaded, then the loaded archived rows, each drawn
            // as an exited row, while open.
            let archived_count = section.archived_total.unwrap_or(section.archived.len());
            if archived_count > 0 {
                list.push(ListLine::ArchivedHead {
                    key: archived,
                    count: archived_count,
                });
            }
            for row in section.archived.iter().take(section.shown_archived) {
                list.push(ListLine::Exited {
                    key: row.key,
                    // An archived row draws no ✕: opening it resumes
                    // it, which unarchives it.
                    stop: false,
                    glyph: "○",
                    name: crate::home::title(row),
                    id: row.id.0.clone(),
                    turns: row.status.as_ref().and_then(|status| status.turns),
                    spend: crate::format::money(row.spend),
                    since: row.status.as_ref().map(|status| status.since),
                });
            }
        }
        let header = Header {
            counts: [waiting_count, working, retrying, crashed, ready]
                .into_iter()
                .zip([
                    (crate::theme::Role::Attention, "waiting on you"),
                    (crate::theme::Role::Accent, "working"),
                    (crate::theme::Role::Warning, "retrying"),
                    (crate::theme::Role::Error, "crashed"),
                    (crate::theme::Role::Muted, "ready"),
                ])
                .filter(|(count, _)| *count > 0)
                .map(|(count, (role, label))| (role, format!("{count} {label}")))
                .collect(),
            spend: (live_count > 0).then(|| format!("{} live", crate::format::money(spend))),
        };
        let foot_parts = if self.hint() {
            None
        } else {
            Some(home_foot_parts(
                self.keys().first_label("open_focused"),
                self.keys().first_label("focus_project"),
                self.keys().first_label("delete_session").zip(delete_action),
                self.keys()
                    .first_label("archive_session")
                    .zip(archive_action),
                self.keys().first_label("key_map"),
                self.came_from_live(),
                self.keys().first_label("close_or_interrupt"),
            ))
        };
        let foot = if let Some(parts) = foot_parts {
            Foot::Parts { parts }
        } else {
            Foot::Text(ratatui::text::Line::from(self.hint_text()))
        };
        Some(HomeScreen {
            header,
            list,
            empty: home.sessions.all().is_empty() && !home.sessions.has_archived(),
            version: home.launch.version.clone(),
            glyph: home.launch.logo_glyph.clone(),
            chips: {
                let chip = |spot: Option<Spot>, text: String| Chip {
                    spot,
                    dim: false,
                    text,
                    session_mark: false,
                };
                let dim = home.no_workspace();
                let workspace = if dim {
                    "no workspace"
                } else {
                    segment.as_deref().unwrap_or("")
                };
                let mut chips = vec![Chip {
                    dim,
                    ..chip(Some(Spot::Workspace), format!("[{workspace}]"))
                }];
                // The new worktree switch sits beside the workspace
                // chip, shown while the workspace in use is in git.
                if home.in_git() {
                    chips.push(chip(
                        Some(Spot::Worktree),
                        if home.chooser.worktree() {
                            "[x] new worktree".to_owned()
                        } else {
                            "[ ] new worktree".to_owned()
                        },
                    ));
                }
                // The model and thinking the next `start` carries: the
                // pending session-only choice first, else the launch
                // chips. A pending choice marks the model chip with a
                // dim `ⓢ`, leaving the model name bright
                // (`docs/tui.md`, "Home").
                let pending = self.model_picker.start_model.is_some();
                // With no pending choice the level is the launch's own:
                // `home_model()` is `None` without a launch model, but
                // a configured `thinking` still shows.
                let (model, thinking) = if pending {
                    self.home_model()
                        .map(|(model, level)| (Some(model), level))
                        .unwrap_or((None, None))
                } else {
                    (home.launch.model.clone(), home.launch.thinking.clone())
                };
                chips.extend([
                    Chip {
                        session_mark: pending,
                        ..chip(
                            Some(Spot::Model),
                            if pending {
                                format!("[ⓢ {}]", model.as_deref().unwrap_or("no model"))
                            } else {
                                format!("[{}]", model.as_deref().unwrap_or("no model"))
                            },
                        )
                    },
                    chip(
                        Some(Spot::Thinking),
                        format!("[thinking: {}]", thinking.as_deref().unwrap_or("default")),
                    ),
                    chip(
                        Some(Spot::Reviewer),
                        format!(
                            "[reviewer: {}]",
                            if home.launch.reviewer_enabled {
                                "auto"
                            } else {
                                "yolo"
                            }
                        ),
                    ),
                    chip(None, "Enter starts a session".to_owned()),
                ]);
                chips
            },
            picker: home.picker_screen(),
            blockers: home.blockers.clone(),
            blocker_keys: home.blocker_keys.clone(),
            foot,
            question,
            question_import: self.import_offer_open(),
            question_scroll,
            // Until the first prompt, the placeholder says "/? for
            // shortcuts"; no session exists before Enter, so opening the
            // terminal, glancing at home and leaving creates nothing.
            placeholder: self.draft.is_empty() && !home.prompted,
            logo: self.logo_shown(),
        })
    }

    /// The hub lines home asks for, once the link is up: `feed`, then the
    /// first unscoped `recent` page. The session list fills in when the
    /// hub's feed arrives.
    pub(super) fn home_outgoing(&mut self) -> Vec<String> {
        if !self.outbox.is_up() {
            return Vec::new();
        }
        // A remote home's offer waits for the hub: the startup
        // resolve reads the terminal's own home, while the receipts
        // live on the hub machine.
        self.resolve_import_offer();
        let mut asks = self.picker_asks();
        asks.extend(self.start_model_pick());
        let home = &mut self.home;
        let outbox = &mut self.outbox;
        let Some(sent) = home.recent.first_asks(outbox) else {
            let mut out = home.subs.take_outbox();
            out.append(&mut asks);
            return out;
        };
        // The feed and first page cruise the fold: each id rides
        // paired, so a failed write settles by the carried id.
        let mut out: Vec<String> = sent
            .into_iter()
            .map(|sent| {
                outbox.note_hub_sent(&sent.id, &sent.line);
                sent.line
            })
            .collect();
        // A reconnect queues its scoped refetch before this pass: the
        // asks ride here, beside the sessions request that follows.
        out.extend(home.subs.take_outbox());
        // The refused first-stage subscribe needs its original target if
        // it opens the hooks offer. The row is the best workspace source;
        // a local launch directory is the fallback for a not-yet-listed row.
        let resume = match &self.home.launch.open_at {
            crate::OpenAt::Session(session, credential) => {
                Some((session.clone(), credential.clone()))
            }
            crate::OpenAt::Home | crate::OpenAt::List => None,
        };
        out.extend(self.launch_lines());
        if let Some((session, credential)) = resume
            && let Some(id) = self.home.subs.pending_summary(&self.outbox, &session)
        {
            self.home.opening_retry = Some((id, session, credential, false));
        }
        out.append(&mut asks);
        out
    }

    /// Test-only `home_answer` without a prebuilt answer: builds the
    /// answer from the outbox, as `on_line_inner` does.
    #[cfg(test)]
    pub(super) fn home_line(&mut self, line: &Line) -> Option<Vec<String>> {
        let answer = super::answer::Answer::of(line, &self.outbox);
        self.home_answer(line, answer.as_ref())
    }

    /// Folds one hub line into the session list, with the lines to send;
    /// `None` means `on_line` dispatches the unconsumed line to its hub or session handler. A hub `session_left` and
    /// every `session_status` fold into the rows; the answers to `feed`
    /// and the latest `recent` fill the list, and their refusals are one
    /// notice. Every subscribe acknowledgement updates the levels, and
    /// while a session opens its lines fold into its row and are dropped
    /// until the last subscribe's acknowledgement. `attention` and other
    /// hub lines pass through untouched, and a status still reaches the
    /// conversation below.
    pub(super) fn home_answer(
        &mut self,
        line: &Line,
        answer: Option<&super::answer::Answer<'_>>,
    ) -> Option<Vec<String>> {
        match line {
            Line::Hub(hub) => {
                let kind = hub.kind();
                if kind == contract::HubEventKind::SessionLeft {
                    let id = hub.payload.get("session_id").and_then(Value::as_str)?;
                    let how = match hub.payload.get("how").and_then(Value::as_str) {
                        Some("exited") => Left::Exited,
                        Some("crashed") => Left::Crashed,
                        _ => return Some(Vec::new()),
                    };
                    let exited = SessionId(id.to_owned());
                    // An exit for the attached session arrived after the
                    // attach: the session is dead, so quitting owes it no
                    // resume line. An exited row from before the attach
                    // sets no marker: the session is live and resuming.
                    let after_attach = self.session() == Some(&exited);
                    // The project resolves before the mark: an archived
                    // row leaves the archived map on `left`, so resolving
                    // after would lose its project and its refetch.
                    let project = self
                        .home
                        .sessions
                        .row(&exited)
                        .map(|row| row.project.clone());
                    self.home.sessions.left(&exited, how);
                    self.switch_source_left(&exited);
                    if after_attach {
                        self.home.left_after_attach = Some(exited.clone());
                    }
                    // The project's counts may have changed: ask again,
                    // each kind under its one-in-flight-plus-dirty
                    // bound, never adjusting a count here. Both asks
                    // cruise the fold: each id rides paired, so a failed
                    // write settles by the carried id.
                    let mut lines: Vec<String> = Vec::new();
                    if let Some(project) = &project {
                        lines.extend(
                            self.scoped_first(project)
                                .into_iter()
                                .map(|sent| self.outbox.fold_line(sent)),
                        );
                        lines.extend(
                            self.archived_first(project)
                                .into_iter()
                                .map(|sent| self.outbox.fold_line(sent)),
                        );
                    }
                    if how == Left::Exited {
                        self.rail_state.note_exited(&exited);
                        // The gone session's requests and questions close
                        // with it; the attached one's exit is an explicit
                        // stop when the link drops next.
                        self.queue.retire_session(&exited);
                        if after_attach {
                            self.retire_gone_prompt(&exited);
                            self.note_stopped();
                        }
                    }
                    // The command's confirmed stops retire here: only an
                    // exit permits its one delete.
                    for sent in self.delete_command_session_left(&exited) {
                        self.outbox.note_hub_sent(&sent.id, &sent.line);
                        lines.push(sent.line);
                    }
                    // The archive command's stops retire the same way:
                    // only an exit permits its one archive.
                    lines.extend(self.archive_command_session_left(&exited));
                    Some(lines)
                } else if kind == contract::HubEventKind::Keepers {
                    // The feed's count, folded beside `SessionLeft`: only
                    // minted ids land in the set, and a malformed payload
                    // keeps the current one, never clears it. No feed
                    // attached reads no line at all, which stays no
                    // keepers the way an old hub's silence does.
                    let keepers = hub.payload.get("keepers").and_then(Value::as_array)?;
                    let mut folded = Vec::new();
                    for keeper in keepers {
                        let id = keeper.as_str()?;
                        let Ok(id) = SessionId::parse(id) else {
                            return Some(Vec::new());
                        };
                        folded.push(id);
                    }
                    self.home.sessions.keepers = Some(folded);
                    Some(Vec::new())
                } else if kind == contract::HubEventKind::SessionDeleted
                    || kind == contract::HubEventKind::SessionArchived
                {
                    // A line missing its session or project is ignored. An
                    // empty project still identifies a valid forgotten
                    // session, but has no scoped counts to re-ask. No
                    // unscoped refill and no rail or exit bookkeeping: it is
                    // not an exit.
                    let id = hub.payload.get("session_id").and_then(Value::as_str)?;
                    let project = hub.payload.get("project").and_then(Value::as_str)?;
                    self.home.sessions.remove(&SessionId(id.to_owned()));
                    if project.is_empty() {
                        return Some(Vec::new());
                    }
                    // Both counts, as the exit path does: a delete or an
                    // archive can move either total. Each id rides paired,
                    // so a failed write settles by the carried id.
                    let mut lines: Vec<String> = Vec::new();
                    lines.extend(
                        self.scoped_first(project)
                            .into_iter()
                            .map(|sent| self.outbox.fold_line(sent)),
                    );
                    lines.extend(
                        self.archived_first(project)
                            .into_iter()
                            .map(|sent| self.outbox.fold_line(sent)),
                    );
                    Some(lines)
                } else if matches!(
                    kind,
                    contract::HubEventKind::CommandAccepted
                        | contract::HubEventKind::CommandRejected
                ) {
                    let answer = answer?;
                    let id = answer.id;
                    let accepted = answer.accepted;
                    match &answer.waiting {
                        Some(super::outbox::Waiting::Dismiss(session)) => {
                            return self.rail_answered(id, session, accepted, answer.payload);
                        }
                        Some(super::Waiting::Sessions) => {
                            if accepted {
                                self.sessions_accepted(
                                    id,
                                    answer.payload.get("result").unwrap_or(&Value::Null),
                                );
                            } else {
                                self.sessions_rejected(id);
                            }
                            return Some(Vec::new());
                        }
                        Some(super::Waiting::ClearStart) => {
                            if accepted {
                                return None;
                            }
                            // Settlement removes the generic entry, but home still
                            // observes this start's refusal after its owner does.
                            let start =
                                matches!(self.outbox.pending.get(id), Some((Kind::Start, _)));
                            let code = super::hub_code(answer.payload);
                            let message =
                                super::hub_string(answer.payload, "message").unwrap_or_default();
                            let consumed = if self.intercept_hooks_offer(id, code.name(), &message)
                            {
                                true
                            } else {
                                self.clear_rejected(id, code.clone(), &message)
                            };
                            if start
                                && let Some(message) =
                                    answer.payload.get("message").and_then(Value::as_str)
                            {
                                self.home.blockers = message.lines().map(str::to_owned).collect();
                                self.home.blocker_keys = vec![false; self.home.blockers.len()];
                            }
                            return consumed.then(Vec::new);
                        }
                        Some(super::Waiting::Fork) => return None,
                        Some(super::Waiting::RewindHistory) => return None,
                        Some(super::Waiting::RewindSend) => return None,
                        Some(super::Waiting::ChangeWorkspace(_)) => return None,
                        Some(super::Waiting::ClearClose) => return None,
                        Some(super::Waiting::History) => return None,
                        Some(super::Waiting::ImageFetch { .. })
                        | Some(super::Waiting::ImageDisplay { .. }) => {
                            return None;
                        }
                        Some(super::Waiting::Abandoned) => return None,
                        Some(super::Waiting::Directories(..)) => {
                            // The picker's `directories` answers fold in
                            // first, while the picker that sent them is
                            // still open; a stale tag falls through to
                            // the generic path below.
                            if let Some(lines) = self.picker_answer(id, accepted, &hub.payload) {
                                return Some(lines);
                            }
                        }
                        Some(super::Waiting::Subscribe { .. }) => {
                            // A hub subscribe refusal can open the hooks
                            // offer before the ordinary subscribe fold.
                            if !accepted {
                                let code = super::hub_code(&hub.payload);
                                let message =
                                    super::hub_string(&hub.payload, "message").unwrap_or_default();
                                if self.intercept_hooks_offer(id, code.name(), &message) {
                                    return Some(Vec::new());
                                }
                            }
                            // A hub subscribe answer has no source
                            // session and matches by id.
                            if let Some(lines) =
                                self.subscribe_answer(id, accepted, &hub.payload, None)
                            {
                                return Some(lines);
                            }
                        }
                        Some(super::Waiting::OfferImport) => {
                            // The offer's `import` folds as the `/import`
                            // row's: acceptance closes the offer, a
                            // refusal keeps it open with one notice.
                            if let Some(lines) = self.import_answer(id, accepted, &hub.payload) {
                                return Some(lines);
                            }
                        }
                        Some(
                            super::Waiting::DeleteDiscovery(..)
                            | super::Waiting::DeleteStop { .. }
                            | super::Waiting::DeleteFinal(..),
                        ) => {
                            // The command's discovery and confirmed stops
                            // fold before unrelated ask handling.
                            if let Some(lines) =
                                self.delete_command_answer(id, accepted, &hub.payload)
                            {
                                return Some(lines);
                            }
                        }
                        Some(
                            super::Waiting::ArchiveDiscovery(..)
                            | super::Waiting::ArchiveStop { .. }
                            | super::Waiting::ArchiveFinal(..),
                        ) => {
                            // The archive command's discovery, stops and
                            // one archive fold the same way, with no
                            // question at any phase.
                            if let Some(lines) =
                                self.archive_command_answer(id, accepted, &hub.payload)
                            {
                                return Some(lines);
                            }
                        }
                        Some(super::Waiting::Stop)
                        | Some(super::Waiting::Delete)
                        | Some(super::Waiting::Archive) => {
                            if let Some(ask) = self.take_ask(id) {
                                return Some(self.answer_ask(ask, accepted, &hub.payload));
                            }
                        }
                        Some(super::Waiting::Feed) | Some(super::Waiting::Recent(..)) => {
                            // Feed and recent answers correlate here, after
                            // the other command owners; a tag names which
                            // entry folds the payload.
                            if let Some(lines) = self.recent_answer(id, accepted, &hub.payload) {
                                return Some(lines);
                            }
                        }
                        Some(super::Waiting::Close) => {
                            // The quit question's closes own no answer
                            // fold: the terminal exits with them sent.
                            // The tag settles so a late answer is
                            // consumed here.
                            self.outbox.settled(id);
                            return Some(Vec::new());
                        }
                        // The session views and panels own no home answer:
                        // their answers fall through to the hub handling.
                        Some(
                            super::Waiting::Figures
                            | super::Waiting::Diff
                            | super::Waiting::Hooks
                            | super::Waiting::Branch
                            | super::Waiting::Quota
                            | super::Waiting::ArtifactPage
                            | super::Waiting::ConfigAsk
                            | super::Waiting::Credentials
                            | super::Waiting::CredentialSwitch
                            | super::Waiting::JobStop
                            | super::Waiting::JobInput,
                        ) => return None,
                        Some(
                            super::Waiting::Find
                            | super::Waiting::Commands
                            | super::Waiting::Model
                            | super::Waiting::Reply
                            | super::Waiting::OfferFile
                            | super::Waiting::Steer
                            | super::Waiting::Shell,
                        ) => {}
                        None => {}
                    }
                    // A rejected `start` is home's blocker text, above the
                    // box until the next `start` goes out. Reading
                    // `pending` first, this branch returns `None`; `on_line`
                    // then passes the unconsumed hub line to `on_hub`,
                    // which shows the rejection notice.
                    if !accepted && let Some((Kind::Start, _)) = self.outbox.pending.get(id) {
                        if let Some(message) = hub.payload.get("message").and_then(Value::as_str) {
                            self.home.blockers = message.lines().map(str::to_owned).collect();
                            self.home.blocker_keys = vec![false; self.home.blockers.len()];
                        }
                        return None;
                    }
                    None
                } else {
                    None
                }
            }
            Line::PreSessionExit(_) => None,
            Line::Session(envelope) => {
                if envelope.kind() == contract::events::EventKind::SessionStatus {
                    // A delegate's own summary is for its parent's panel,
                    // never the session list (`docs/tui.md`, "The panel").
                    if self.delegate_status(envelope) {
                        return Some(Vec::new());
                    }
                    let session = envelope.session_id.clone();
                    // A replayed status for a read-only session reaches
                    // the conversation below but never touches the rows:
                    // no row-status fold, no unarchive, no left clearing,
                    // no refetch asks. The row stays where it was,
                    // archived or exited.
                    if self.home.subs.unwritable(&session).is_some() {
                        return None;
                    }
                    let was_left = self
                        .home
                        .sessions
                        .row(&session)
                        .is_some_and(|row| row.left.is_some());
                    // A status introducing a project queues one bounded
                    // scoped ask for it: the project holds no section
                    // yet. Later statuses for a known project queue
                    // nothing.
                    let fresh = {
                        let home = &self.home;
                        let project = envelope
                            .payload
                            .get("project")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        (!project.is_empty()
                            && !home
                                .sessions
                                .sections(home.launch_project())
                                .iter()
                                .any(|section| section.project == project))
                        .then(|| project.to_owned())
                    };
                    let row = from_status(envelope);
                    self.home.sessions.status(row);
                    self.home.refill_picker();
                    // A live status for the session supersedes an exit
                    // that arrived after attach: it is live again.
                    if self
                        .home
                        .sessions
                        .row(&session)
                        .is_some_and(|row| row.left.is_none())
                        && self.home.left_after_attach.as_ref() == Some(&session)
                    {
                        self.home.left_after_attach = None;
                    }
                    self.refresh_session_labels();
                    // The queued asks ride in home's outbox, drained by
                    // `home_outgoing`; while one is in flight each marks
                    // its project dirty instead. The status still
                    // reaches the conversation below.
                    if let Some(project) = fresh {
                        if self.home.sessions.total_for(&project).is_none() {
                            // The queued ask cruises the fold: its id
                            // rides paired, so a failed write settles by
                            // the carried id.
                            for sent in self.scoped_first(&project) {
                                self.outbox.note_hub_sent(&sent.id, &sent.line);
                                self.home.subs.queue(sent.line);
                            }
                        }
                        if self.home.sessions.archived_total_for(&project).is_none() {
                            // The queued archived ask cruises the fold
                            // the same way.
                            for sent in self.archived_first(&project) {
                                self.outbox.note_hub_sent(&sent.id, &sent.line);
                                self.home.subs.queue(sent.line);
                            }
                        }
                    }
                    self.note_feed(&session);
                    if was_left {
                        self.reconcile(&session);
                    }
                    if self.gated(&session) {
                        return Some(Vec::new());
                    }
                    return None;
                }
                if matches!(
                    envelope.kind(),
                    contract::events::EventKind::CommandAccepted
                        | contract::events::EventKind::CommandRejected
                ) {
                    let answer = answer?;
                    let accepted = answer.accepted;
                    let id = answer.id;
                    // A `/fork` or `/cd` resent on reconnect is answered
                    // while its session may still be reopening: the
                    // answer moves the terminal all the same, so it
                    // passes the gate below.
                    if matches!(
                        answer.waiting,
                        Some(super::Waiting::Fork | super::Waiting::ChangeWorkspace(_))
                    ) {
                        return None;
                    }
                    match &answer.waiting {
                        Some(super::Waiting::Subscribe { .. }) => {
                            // A session answer names its source session:
                            // only the session the subscribe went out for
                            // folds it here. The exact already-held refusal
                            // of a level the hub holds by itself starts the
                            // summary/full replay retry instead of ending the
                            // opening gate.
                            if !accepted
                                && let Some(lines) = self.retry_held_full(
                                    &envelope.session_id,
                                    id,
                                    &envelope.payload,
                                )
                            {
                                return Some(lines);
                            }
                            if let Some(lines) = self.subscribe_answer(
                                id,
                                accepted,
                                &envelope.payload,
                                Some(&envelope.session_id),
                            ) {
                                return if accepted {
                                    self.subscribe_accepted(&envelope.session_id, id)
                                } else {
                                    Some(lines)
                                };
                            }
                        }
                        Some(
                            super::Waiting::DeleteDiscovery(..)
                            | super::Waiting::DeleteStop { .. }
                            | super::Waiting::DeleteFinal(..),
                        ) => {
                            // The command's discovery and confirmed stops
                            // fold before unrelated ask handling.
                            if let Some(lines) =
                                self.delete_command_answer(id, accepted, &envelope.payload)
                            {
                                return Some(lines);
                            }
                        }
                        Some(
                            super::Waiting::ArchiveDiscovery(..)
                            | super::Waiting::ArchiveStop { .. }
                            | super::Waiting::ArchiveFinal(..),
                        ) => {
                            // The archive command's discovery, stops and
                            // one archive fold the same way, with no
                            // question at any phase.
                            if let Some(lines) =
                                self.archive_command_answer(id, accepted, &envelope.payload)
                            {
                                return Some(lines);
                            }
                        }
                        Some(
                            super::Waiting::Stop
                            | super::Waiting::Delete
                            | super::Waiting::Archive
                            | super::Waiting::OfferImport,
                        ) => {
                            if let Some(ask) = self.take_ask(id) {
                                return Some(self.answer_ask(ask, accepted, &envelope.payload));
                            }
                        }
                        Some(super::Waiting::Close) => {
                            // The quit question's closes own no answer
                            // fold: the terminal exits with them sent.
                            // The tag settles so a late answer is
                            // consumed here.
                            self.outbox.settled(id);
                            return Some(Vec::new());
                        }
                        Some(
                            super::Waiting::Directories(..)
                            | super::Waiting::Feed
                            | super::Waiting::Recent(..)
                            | super::Waiting::Dismiss(_)
                            | super::Waiting::Fork
                            | super::Waiting::RewindHistory
                            | super::Waiting::RewindSend
                            | super::Waiting::ChangeWorkspace(_)
                            | super::Waiting::ClearStart
                            | super::Waiting::ClearClose
                            | super::Waiting::History
                            | super::Waiting::ImageFetch { .. }
                            | super::Waiting::ImageDisplay { .. }
                            | super::Waiting::Sessions
                            | super::Waiting::Abandoned,
                        )
                        | None => {}
                        // The session views and panels own no home answer:
                        // their answers fall through to the checks below.
                        Some(
                            super::Waiting::Figures
                            | super::Waiting::Diff
                            | super::Waiting::Hooks
                            | super::Waiting::Branch
                            | super::Waiting::Quota
                            | super::Waiting::ArtifactPage
                            | super::Waiting::ConfigAsk
                            | super::Waiting::Credentials
                            | super::Waiting::CredentialSwitch
                            | super::Waiting::JobStop
                            | super::Waiting::JobInput,
                        ) => {}
                        Some(
                            super::Waiting::Find
                            | super::Waiting::Commands
                            | super::Waiting::Model
                            | super::Waiting::Reply
                            | super::Waiting::OfferFile
                            | super::Waiting::Steer
                            | super::Waiting::Shell,
                        ) => {}
                    }
                    // The `commands` an opening sends is answered while
                    // its replay is still gated: the answer is no history,
                    // and it fills the `/` list now.
                    if accepted
                        && self.gated(&envelope.session_id)
                        && answer.waiting == Some(super::Waiting::Commands)
                        && let Some(answer) =
                            super::read!(envelope, contract::events::CommandAccepted)
                    {
                        self.commands_answered(&answer);
                        return Some(Vec::new());
                    }
                }
                if envelope.kind() == contract::events::EventKind::Notice
                    && self.gated(&envelope.session_id)
                {
                    // An opening session's notice reaches the notices
                    // while its replay stays gated: a refused credential
                    // switch reports without opening the gate or
                    // returning home.
                    self.notices
                        .push(refusal_code(&envelope.payload), refusal(&envelope.payload));
                    return Some(Vec::new());
                }
                // An import's answer settles through its pending entry
                // even while its session reopens: falling through to
                // `on_session` opens its report, or refuses it with one
                // notice, instead of dropping it at the gate.
                if matches!(
                    envelope.kind(),
                    contract::events::EventKind::CommandAccepted
                        | contract::events::EventKind::CommandRejected
                ) && let Some(id) = envelope.payload.get("command_id").and_then(Value::as_str)
                    && let Some((Kind::Import(_), _)) = self.outbox.pending.get(id)
                {
                    return None;
                }
                // A refusal settles through its pending entry too:
                // dropping it at the gate loses its notice and its
                // draft, so a refused prompt never surfaces and its
                // follow-up never routes. A refusal for another
                // session's id has no pending entry here, so it stays
                // behind the gate and settles nothing.
                if envelope.kind() == contract::events::EventKind::CommandRejected
                    && let Some(id) = envelope.payload.get("command_id").and_then(Value::as_str)
                    && self.outbox.pending.contains_key(id)
                {
                    return None;
                }
                if self.gated(&envelope.session_id) {
                    return Some(Vec::new());
                }
                None
            }
        }
    }

    /// Goes home, focused on the first exited row: with the next frame
    /// focusing that row, or the input box when no exited row shows.
    pub(super) fn resume_list(&mut self) -> Effect {
        let effect = self.leave();
        self.home.focus_list = Some(ListFocus::FirstExited);
        effect
    }

    /// Focuses the requested list stop after the next home frame. `/resume`
    /// asks for the first exited row; `OpenAt::List` asks for the first row.
    /// True when it ran, so the frame draws again with the focus shown.
    pub(super) fn home_drawn(&mut self, _targets: &[Target]) -> bool {
        let Some(focus_list) = self.home.focus_list.take() else {
            return false;
        };
        let stops = self.all_list_stops();
        self.focus = stops.into_iter().find_map(|spot| {
            let Spot::Entry(key) = spot else {
                return None;
            };
            let row = self.home.sessions.by_key(key)?;
            let should_focus = match focus_list {
                ListFocus::FirstStop => true,
                ListFocus::FirstExited => row.left.is_some(),
                ListFocus::Row(want) => key == want,
            };
            should_focus.then_some(TargetId::Home(Spot::Entry(key)))
        });
        true
    }

    /// Notes that a removal went out for `ids`, with the list as it
    /// stands, so the selection can stay in the list when they leave.
    pub(super) fn note_removing(&mut self, ids: &[SessionId]) {
        let keys: Vec<u64> = ids
            .iter()
            .filter_map(|id| self.home.sessions.row(id).map(|row| row.key))
            .collect();
        self.home.removing.extend(keys);
        self.home.list_before = self.all_list_stops();
    }

    /// When the focused row left the list because of a removal the person
    /// sent, moves the selection to the row in its place, else the one
    /// before it, else the input box (`docs/tui.md`, "The session
    /// list").
    pub(crate) fn reselect_after_removal(&mut self) {
        if self.home.removing.is_empty() {
            return;
        }
        let now = self.all_list_stops();
        let before = std::mem::replace(&mut self.home.list_before, now.clone());
        let focused = match self.focus {
            Some(TargetId::Home(spot)) => spot.list_stop(),
            _ => None,
        };
        let gone = match focused {
            Some(Spot::Entry(key)) => {
                self.home.removing.contains(&key) && !now.contains(&Spot::Entry(key))
            }
            _ => false,
        };
        let sessions = &self.home.sessions;
        self.home
            .removing
            .retain(|key| sessions.by_key(*key).is_some());
        let Some(at) = before
            .iter()
            .position(|stop| gone && Some(*stop) == focused)
        else {
            return;
        };
        // Fold headers borrow a session's key. Removing their first
        // session can therefore change the header's identity as well;
        // prefer a surviving successor over an anchor before the row.
        let next = renamed_fold_after_removal(&before, &now, at)
            .or_else(|| {
                before
                    .iter()
                    .skip(at + 1)
                    .find_map(|stop| now.iter().position(|left| left == stop))
                    .or_else(|| {
                        before
                            .iter()
                            .take(at)
                            .rev()
                            .find_map(|stop| now.iter().position(|left| left == stop))
                            .map(|anchor| anchor.saturating_add(1))
                    })
            })
            .unwrap_or(0);
        self.focus = now
            .get(next)
            .or_else(|| now.last())
            .copied()
            .map(TargetId::Home);
    }

    /// Focuses the row `key` names after the next home frame: expands the
    /// row's project when the row is an exited one hidden behind more,
    /// and opens the archived fold when the row is an archived one, so
    /// the row is a list stop. An unknown key focuses nothing.
    pub(super) fn focus_row(&mut self, key: u64) {
        let home = &mut self.home;
        let Some(row) = home.sessions.by_key(key) else {
            return;
        };
        let exited = row.left.is_some();
        let project = row.project.clone();
        let archived = home.sessions.is_archived(&row.id);
        if exited {
            home.sessions.expand(&project);
        }
        if archived {
            home.sessions.open_archived(&project);
        }
        home.focus_list = Some(ListFocus::Row(key));
    }

    /// Whether home's delete question or first-run import offer is open:
    /// the home screen's question, below the quit-surface questions, or
    /// the command's delete question over the attached session.
    pub(in crate::app) fn home_question_open(&self) -> bool {
        if self.delete_command_frame().is_some() {
            return true;
        }
        self.import_offer_open()
            || self.on_home()
                && self.home.questions.prompt().is_some_and(|prompt| {
                    !matches!(
                        prompt,
                        Prompt::Quit
                            | Prompt::CloseAll { .. }
                            | Prompt::Stop { .. }
                            | Prompt::Clear { .. }
                            | Prompt::HooksOffer(_)
                    )
                })
    }

    /// Whether home's workspace picker is open.
    pub(in crate::app) fn home_picker_open(&self) -> bool {
        (self.on_home() || self.unwritable().is_some()) && self.home.chooser.picker().is_some()
    }

    /// The picker screen over an attached read-only session, if it is
    /// the fork's workspace chooser.
    pub(crate) fn read_only_picker_screen(&self) -> Option<crate::home::PickerScreen> {
        self.unwritable()?;
        let picker = self.home.chooser.picker()?;
        picker
            .forking()
            .then(|| self.home.picker_screen())
            .flatten()
    }

    /// Whether the open workspace picker belongs to a read-only fork.
    pub(crate) fn fork_picker_open(&self) -> bool {
        self.home
            .chooser
            .picker()
            .is_some_and(super::home::workspace::Picker::forking)
    }

    /// A key for home's own screen, once no question or picker holds
    /// the keyboard: the chip row's and the list's arrows, and j at the
    /// last drawn list stop paging below the fold. `None` for anything
    /// else, so focused stops keep moving as they do on the conversation.
    /// ↓ from the entry bar focuses the last chip; ↑ from an empty bar
    /// focuses the last drawn list stop. Typing on a row returns to the box.
    pub(super) fn home_screen_key(&mut self, key: &Key) -> Option<Effect> {
        if !self.on_home() {
            return None;
        }
        // Esc on home goes back to the session home came from, with a
        // chip or a row focused as well as from the entry bar.
        if matches!(key, Key::Esc)
            && let Some(effect) = self.go_back()
        {
            return Some(effect);
        }
        // A focused chip takes its keys ahead of focus: arrows move,
        // Enter clicks, typing returns to the entry bar. `None` passes
        // the key on.
        if self.focused_chip().is_some() {
            return self.chip_key(key);
        }
        // With the box focused, j is still draft text. On a row, j/k
        // remain focus movement keys rather than draft text.
        if matches!(key, Key::Char('j')) && self.focus.is_none() {
            return None;
        }
        if matches!(key, Key::Up | Key::Down) {
            if self.focus.is_some() {
                if let Some(effect) = self.list_key(key) {
                    return Some(effect);
                }
                return None;
            }
            return if matches!(key, Key::Up) {
                self.entry_up()
            } else {
                self.entry_down()
            };
        }
        if matches!(key, Key::ShiftUp | Key::ShiftDown) {
            return self.project_key(key);
        }
        if !matches!(key, Key::Char('j')) {
            if matches!(key, Key::Backspace) {
                return self.archive_key();
            }
            if matches!(key, Key::Char(ch) if !matches!(ch, 'k' | 'y'))
                && matches!(
                    self.focus,
                    Some(TargetId::Home(
                        Spot::Entry(_) | Spot::Stop(_) | Spot::More(_) | Spot::Archived(_)
                    ))
                )
            {
                self.focus = None;
            }
            return None;
        }
        // j follows the drawn list order; when it reaches the last drawn
        // stop it advances into the next logical row, or pages recents.
        let Some(TargetId::Home(
            spot @ (Spot::Entry(_) | Spot::Stop(_) | Spot::More(_) | Spot::Archived(_)),
        )) = self.focus
        else {
            return None;
        };
        let current = spot.list_stop()?;
        if matches!(spot, Spot::Entry(key) if self.stops.iter().any(|target| target.id == TargetId::Home(Spot::Stop(key))))
            || self.list_stops().last().copied() != Some(current)
        {
            return None;
        }
        let stops = self.all_list_stops();
        let at = stops.iter().position(|stop| *stop == current)?;
        if let Some(next) = stops.get(at.saturating_add(1)) {
            self.focus = Some(TargetId::Home(*next));
            return Some(Effect::None);
        }
        if let Spot::Entry(key) = current
            && let Some(effect) = self.page_recent(key)
        {
            return Some(effect);
        }
        self.focus = None;
        Some(Effect::None)
    }

    /// Shift+↑ Shift+↓ on a focused home row: focus the next or
    /// previous project section's first row, its first live row else
    /// its first exited row, expanding and opening folds as
    /// `focus_row` does so the row is a list stop. The ends and a
    /// lone project keep focus. `None` without a focused row, so the
    /// key routes on as it does today.
    fn project_key(&mut self, key: &Key) -> Option<Effect> {
        let down = matches!(key, Key::ShiftDown);
        let row = match self.focus {
            Some(TargetId::Home(
                Spot::Entry(row) | Spot::Stop(row) | Spot::More(row) | Spot::Archived(row),
            )) => row,
            _ => return None,
        };
        let Some(project) = self
            .home
            .sessions
            .by_key(row)
            .map(|found| found.project.clone())
        else {
            return Some(Effect::None);
        };
        let sections = self.home.sessions.sections(self.home.launch_project());
        let Some(at) = sections
            .iter()
            .position(|section| section.project == project)
        else {
            return Some(Effect::None);
        };
        let side = if down {
            at.checked_add(1)
        } else {
            at.checked_sub(1)
        };
        let Some(landed) = side.and_then(|at| sections.get(at)).and_then(|section| {
            section
                .live
                .first()
                .or(section.exited.first())
                .or(section.archived.first())
        }) else {
            return Some(Effect::None);
        };
        let key = landed.key;
        self.focus_row(key);
        Some(Effect::None)
    }

    /// Clicks `spot` on home: a row opens its session, its ✕ stops a
    /// live session or archives an exited one, a `More` row reveals
    /// its project's loaded exited rows, the workspace chip opens the
    /// picker, the worktree switch toggles it, the model chip opens the model picker, the
    /// thinking chip opens it at the model's thinking chips, and the reviewer chip toggles
    /// auto or yolo for the next session. A picker row chooses its workspace, and a quit
    /// choice does what its key does while the quit question is open, on home or over a session.
    pub(super) fn home_click(&mut self, spot: Spot) -> Effect {
        if let Spot::Quit(choice) = spot {
            return self.quit_click(choice);
        }
        if let Spot::Clear(choice) = spot {
            return self.clear_click(choice);
        }
        if let Spot::HooksOffer(choice) = spot {
            return self.hooks_offer_click(choice);
        }
        // The offer owns the foot while open: no row, chip, picker or
        // delete click reaches past it, in either phase.
        if self.hooks_offer_open() {
            return Effect::None;
        }
        match spot {
            Spot::Entry(key) => self.open_row(key),
            Spot::Stop(key) => self.stop_or_ask(key),
            Spot::Workspace => self.open_picker(),
            Spot::Worktree => self.toggle_worktree(),
            Spot::Model => self.open_model_picker(crate::model_picker::Mode::Choose),
            Spot::Thinking => self.open_thinking(),
            Spot::Reviewer => {
                let enabled = self.home.launch.reviewer_enabled;
                self.home.launch.reviewer_enabled = !enabled;
                Effect::None
            }
            Spot::Pick(at) => self.pick(at),
            Spot::PickCompletion(identity) => self.pick_completion(identity),
            Spot::Blocker(index) => {
                if self.home.blocker_keys.get(index).copied().unwrap_or(false) {
                    self.open_config_view(super::ConfigView::Login)
                } else {
                    Effect::None
                }
            }
            Spot::More(key) => {
                let project = self
                    .home
                    .sessions
                    .by_key(key)
                    .map(|row| row.project.clone());
                if let Some(project) = project {
                    self.home.sessions.expand(&project);
                    self.focus = Some(TargetId::Home(Spot::Entry(key)));
                }
                // Opening also asks the project's next scoped page while
                // its held total says more: the page rides past the
                // project's last loaded row.
                let home = &self.home;
                let next = home
                    .sessions
                    .by_key(key)
                    .map(|row| row.project.clone())
                    .and_then(|project| {
                        let total = home.sessions.total_for(&project)?;
                        let section = home
                            .sessions
                            .sections(home.launch_project())
                            .into_iter()
                            .find(|section| section.project == project)?;
                        (total > section.exited.len())
                            .then(|| (project, section.exited.last().map(|row| row.id.0.clone())))
                    });
                if let Some((project, before)) = next {
                    let lines = self.scoped_page(&project, before.as_deref());
                    if !lines.is_empty() {
                        return Effect::SendTracked(lines);
                    }
                }
                Effect::None
            }
            Spot::Archived(key) => {
                // The archived fold toggles in place: opening lists the
                // loaded archived rows as exited rows, and again folds
                // them. The head keeps the focus. Opening with rows
                // missing pages the project's archived `recent` until
                // every row is loaded; folding and reopening never
                // refetches rows already loaded.
                let project = self
                    .home
                    .sessions
                    .by_key(key)
                    .map(|row| row.project.clone());
                if let Some(project) = project {
                    let opening = !self.home.sessions.is_archived_open(&project);
                    if opening {
                        self.home.sessions.open_archived(&project);
                    } else {
                        self.home.sessions.close_archived(&project);
                    }
                    self.focus = Some(TargetId::Home(Spot::Archived(key)));
                    if opening {
                        let (loaded, held, before) = {
                            let sessions = &self.home.sessions;
                            (
                                sessions.archived_loaded(&project),
                                sessions.archived_total_for(&project),
                                sessions.archived_before(&project),
                            )
                        };
                        if held.is_some_and(|held| loaded < held) {
                            let lines = self
                                .archived_page(&project, before.as_ref().map(|id| id.0.as_str()));
                            if !lines.is_empty() {
                                return Effect::SendTracked(lines);
                            }
                        }
                    }
                }
                Effect::None
            }
            Spot::Keep => {
                let import_was_visible = self.import_offer_open();
                self.close_delete_prompt();
                if import_was_visible {
                    self.close_import_prompt();
                }
                Effect::None
            }
            Spot::HooksOffer(_) => Effect::None,
            Spot::Question => Effect::None,
            Spot::Start(key) => {
                let workspace = self
                    .home
                    .sessions
                    .by_key(key)
                    .map(|row| row.workspace.clone())
                    .filter(|workspace| !workspace.is_empty());
                if let Some(workspace) = workspace {
                    self.choose_workspace(workspace);
                    self.focus = None;
                }
                Effect::None
            }
            Spot::Clear(_) | Spot::Quit(_) => Effect::None,
        }
    }

    /// An edit on home: Delete asks to stop a live row or delete an
    /// exited one; otherwise the
    /// picker and chip row get first refusal, and unhandled edits reach the
    /// draft. The workspace picker owns every edit while open, so
    /// nothing reaches the chip row or the draft behind it. A focused
    /// chip takes its edits first: ← → move
    /// between chips, every other edit returns to the entry bar. With
    /// the box focused the draft keeps the key.
    pub(super) fn home_edit(&mut self, edit: &Edit) -> Option<Effect> {
        // The hooks install offer consumes every edit while open, on
        // home or over the attached old session: a paste over a
        // clear-staged offer must not reach the draft behind it.
        if self.hooks_offer_open() {
            return Some(Effect::None);
        }
        if self.import_offer_open() {
            return Some(Effect::None);
        }
        if !self.on_home() {
            return None;
        }
        if self.home.questions.prompt().is_some() {
            return Some(Effect::None);
        }
        if self.home.chooser.picker().is_some() {
            return Some(Effect::None);
        }
        // A focused chip takes its edits ahead of the row's Delete:
        // ← → move between chips, every other edit returns to the
        // entry bar and applies there.
        if self.focused_chip().is_some()
            && let Some(effect) = self.chip_edit(edit)
        {
            return Some(effect);
        }
        // `→` with no chip focused goes back to the session home came
        // from; with a chip focused the chip row keeps it.
        if matches!(edit, Edit::Right)
            && self.focused_chip().is_none()
            && let Some(effect) = self.go_back()
        {
            return Some(effect);
        }
        match edit {
            Edit::Delete => self.delete_or_stop_key(),
            Edit::Left
            | Edit::Right
            | Edit::ShiftEnter
            | Edit::CtrlJ
            | Edit::WordLeft
            | Edit::WordRight
            | Edit::DeleteWord
            | Edit::DeleteToLineStart
            | Edit::LineStart
            | Edit::LineEnd
            | Edit::Paste(_) => None,
        }
    }

    /// The text y copies and Ctrl+G opens for `spot`: the row's line;
    /// controls copy nothing.
    pub(super) fn home_text(&self, spot: Spot) -> Option<String> {
        match spot {
            Spot::Entry(key) => {
                let home = &self.home;
                let row = home.sessions.by_key(key)?;
                Some(line(row, home.launch_project()))
            }
            Spot::More(key) => {
                let home = &self.home;
                let row = home.sessions.by_key(key)?;
                let section = home
                    .sessions
                    .sections(home.launch_project())
                    .into_iter()
                    .find(|section| section.project == row.project)?;
                match section.total {
                    Some(total) => (total > section.shown_exited)
                        .then(|| format!("… {} more", total.saturating_sub(section.shown_exited))),
                    None => {
                        let hidden = section.hidden();
                        (hidden > 0).then(|| format!("… {hidden} more"))
                    }
                }
            }
            Spot::Archived(key) => {
                let home = &self.home;
                let row = home.sessions.by_key(key)?;
                let section = home
                    .sessions
                    .sections(home.launch_project())
                    .into_iter()
                    .find(|section| section.project == row.project)?;
                // No `count > 0` guard: `home_screen` only emits the
                // head when the held total else loaded rows is nonzero,
                // so a drawn head always has a count to name.
                let count = section.archived_total.unwrap_or(section.archived.len());
                Some(format!("archived · {count}"))
            }
            Spot::Stop(_)
            | Spot::Start(_)
            | Spot::Workspace
            | Spot::Worktree
            | Spot::Model
            | Spot::Thinking
            | Spot::Reviewer
            | Spot::Pick(_)
            | Spot::PickCompletion(_)
            | Spot::Blocker(_)
            | Spot::Keep
            | Spot::Question
            | Spot::Quit(_)
            | Spot::Clear(_)
            | Spot::HooksOffer(_) => None,
        }
    }

    /// The `start` args: the picked workspace, else the launch
    /// workspace. Bare `fiber`'s
    /// `--model` and `-c` ride in `overrides`, normalized into the
    /// per-run layer (`docs/invocation.md`, "Commands and flags"). The new
    /// `reviewer.enabled` is always sent explicitly: the selected mode
    /// overrides any inherited launch layer. Sending one hides the
    /// placeholder and clears the blocker lines until the run ends.
    pub(super) fn start_args(&mut self) -> Option<Start> {
        let home = &mut self.home;
        home.prompted = true;
        home.blockers = Vec::new();
        home.blocker_keys = Vec::new();
        // An empty pick or launch directory is none: without one the
        // hub would refuse the missing `workspace` as
        // `invalid_arguments`, so no start goes out.
        let workspace = home
            .chooser
            .chosen()
            .filter(|chosen| !chosen.is_empty())
            .map(str::to_owned)
            .or_else(|| {
                home.launch
                    .location
                    .workspace()
                    .filter(|workspace| !workspace.as_os_str().is_empty())
                    .map(|workspace| workspace.display().to_string())
            })?;
        let mut overrides = self.launch_overrides.clone();
        overrides.push(format!("reviewer.enabled={}", home.launch.reviewer_enabled));
        Some(Start {
            overrides: Some(overrides),
            worktree: (home.chooser.worktree() && home.in_git()).then_some(true),
            ..Start::new(workspace)
        })
    }
}

/// The key `More` carries for its section: the first hidden loaded
/// row when one hides, else the section's last loaded row, else a live
/// row, so opening and paging still find the section's project.
fn more_key(section: &Section<'_>) -> u64 {
    section
        .exited
        .get(section.shown_exited)
        .or(section.exited.last())
        .map(|row| row.key)
        .or(section.live.last().map(|row| row.key))
        .or(section.start)
        .unwrap_or(0)
}

/// The key the archived fold head carries for its section: the first
/// loaded archived row, else the `More` fallback chain, so the toggle
/// still finds the section's project.
fn archived_key(section: &Section<'_>) -> u64 {
    section
        .archived
        .first()
        .map(|row| row.key)
        .unwrap_or_else(|| more_key(section))
}

/// A hub refusal's message, for a notice.
pub(super) fn refusal(payload: &serde_json::Map<String, Value>) -> String {
    payload
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("rejected")
        .to_owned()
}

/// A refusal's code: `malformed` when its answer carries none the
/// terminal can read as a command answer.
pub(super) fn refusal_code(payload: &serde_json::Map<String, Value>) -> ErrorCode {
    match payload
        .get("code")
        .and_then(Value::as_str)
        .filter(|code| !code.is_empty())
    {
        Some(code) => ErrorCode::from_name(code),
        None => ErrorCode::Malformed,
    }
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "home/scoped_page_tests.rs"]
mod scoped_page_tests;
