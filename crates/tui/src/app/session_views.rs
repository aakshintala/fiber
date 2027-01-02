//! The attached session's swapped views (`docs/tui.md`, "Swapped views").
//!
//! These views fold the stream the terminal already reads and fetch a file's
//! diff only when the person chooses it.

use std::collections::BTreeSet;
use std::path::PathBuf;

use super::call_view::CallView;
use super::{App, Effect};
use crate::changed_files_view::{self, Diff};
use crate::context_view::{self, ContextFold, Sized};
use crate::keys::{Edit, Key};
use crate::shell;
use crate::swapped::{Frame, List, Spot};
use crate::usage_view::{self, UsageFold};
use contract::ErrorCode;
use contract::commands::Command;
use contract::events::{
    CommandAccepted, CommandRejected, DelegateStarted, FiberExited, FiberStarted, JobStarted,
    ToolCallCompleted, UsageRecorded,
};
use contract::{Envelope, Seq, TurnId};

/// A session view the person can open from a command or a click.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionView {
    /// `/usage`.
    Usage,
    /// `/quota`.
    Quota,
    /// `/context`.
    Context,
    /// `/status`.
    Status,
    /// The Changed files list.
    ChangedFiles,
    /// `/release-notes`.
    ReleaseNotes,
    /// The running delegates, from "N delegates running".
    Delegates,
    /// The running jobs, from "N jobs running".
    Jobs,
    /// `/delegates`.
    AllDelegates,
    /// A tool call's whole view, from its more row or its opened row.
    Call(usize),
    /// `/rewind`.
    Rewind,
    /// `/hooks`.
    Hooks,
}

/// The selected row in an open session view.
#[derive(Debug)]
pub(super) enum Open {
    /// `/usage`.
    Usage(List),
    /// `/quota`.
    Quota(List),
    /// `/context`.
    Context(List),
    /// `/status`.
    Status(List),
    /// Changed files' paths.
    Files(List),
    /// `/release-notes`.
    ReleaseNotes(List),
    /// The running delegates.
    Delegates(List),
    /// The running jobs.
    Jobs(List),
    /// `/delegates`.
    AllDelegates(List),
    /// A tool call's whole view, boxed: it holds the call's pages.
    Call(Box<CallView>),
    /// `/rewind`.
    Rewind(List),
    /// `/hooks`.
    Hooks(List),
}

/// The session views' state, reset for each attachment.
#[derive(Default)]
pub(in crate::app) struct SessionViews {
    pub(super) open: Option<Open>,
    pub(super) usage: UsageFold,
    usage_turn_starts: Vec<(TurnId, Option<Seq>)>,
    pub(super) rate: diag::RateFold,
    pub(super) context: ContextFold,
    request: Option<(String, String)>,
    pub(super) diff: Option<(String, Diff)>,
    pub(super) diff_list: List,
    pub(super) figures_request: Option<String>,
    pub(super) figures: Option<changed_files_view::NumstatAnswer>,
    tracking_request: Option<String>,
    pub(super) tracking: Option<changed_files_view::Tracking>,
    git_unavailable: bool,
    #[cfg(test)]
    git_available: Option<bool>,
    /// Changed files paths whose latest diff answer read empty: the
    /// view learns a path is no-diff only from an `Empty` answer, so
    /// the set lives per view-open and its rows draw dim.
    pub(super) no_diff: BTreeSet<String>,
    hooks_request: Option<String>,
    pub(super) hooks_rows: Option<Vec<contract::events::HookInfo>>,
    /// The remote Changed files copy the editor holds: fetched from the
    /// hub file on Ctrl+G, written back when the editor returns.
    copy: Option<crate::remote::RemoteCopy>,
}

impl App {
    /// The open call view, to read.
    pub(in crate::app) fn call_view(&self) -> Option<&CallView> {
        match self.session_views.open.as_ref() {
            Some(Open::Call(view)) => Some(view.as_ref()),
            _ => None,
        }
    }

    /// The open call view, to change.
    pub(in crate::app) fn call_view_mut(&mut self) -> Option<&mut CallView> {
        match self.session_views.open.as_mut() {
            Some(Open::Call(view)) => Some(view.as_mut()),
            _ => None,
        }
    }

    /// Opens the call's view built by the caller.
    pub(in crate::app) fn set_call_view(&mut self, view: CallView) {
        self.session_views.open = Some(Open::Call(Box::new(view)));
    }

    /// Opens `view` on the attached session. With no session the notice is
    /// pushed and nothing opens. The draft is left for panel and status-line
    /// clicks; a slash command clears it before calling this method.
    pub(crate) fn open_session_view(&mut self, view: SessionView) -> Effect {
        if matches!(view, SessionView::ReleaseNotes) {
            // The notes read the client's launch, never the session:
            // they open on home too, sending no driver command.
            self.model_picker.close();
            self.close_config_view();
            self.close_keymap();
            self.session_views.open = Some(Open::ReleaseNotes(List::default()));
            // Opening another view drops the rewind's wait: its late
            // answer folds nowhere.
            self.rewind = super::rewind::Rewind::default();
            return Effect::None;
        }
        if self.session().is_none() {
            self.notices.push(
                ErrorCode::SessionNotFound,
                "No session on screen.".to_owned(),
            );
            return Effect::None;
        }
        self.model_picker.close();
        self.close_config_view();
        self.close_keymap();
        self.session_views.request = None;
        self.session_views.diff = None;
        self.session_views.diff_list = List::default();
        self.session_views.figures_request = None;
        self.session_views.open = Some(match view {
            SessionView::Usage => Open::Usage(List::default()),
            SessionView::Quota => Open::Quota(List::default()),
            SessionView::Context => Open::Context(List::default()),
            SessionView::Status => Open::Status(List::default()),
            SessionView::ChangedFiles => Open::Files(List::gutter_accent()),
            SessionView::ReleaseNotes => Open::ReleaseNotes(List::default()),
            SessionView::Delegates => Open::Delegates(List::default()),
            SessionView::Jobs => Open::Jobs(List::default()),
            SessionView::AllDelegates => Open::AllDelegates(List::default()),
            SessionView::Call(id) => return self.open_call_view_inner(id),
            SessionView::Rewind => {
                self.session_views.open = Some(Open::Rewind(List::default()));
                return self.open_rewind();
            }
            SessionView::Hooks => {
                self.session_views.open = Some(Open::Hooks(List::default()));
                return self.open_hooks();
            }
        });
        // Opening another view drops the rewind's wait and the hooks query:
        // a late answer folds nowhere.
        self.rewind = super::rewind::Rewind::default();
        self.session_views.hooks_request = None;
        if matches!(view, SessionView::ChangedFiles) {
            self.session_views.git_unavailable = false;
            self.session_views.no_diff.clear();
            self.reseat_files_list();
            return self.send_figures_request();
        }
        if matches!(
            view,
            SessionView::Delegates | SessionView::Jobs | SessionView::AllDelegates
        ) {
            self.reseat_running_list();
        }
        if matches!(view, SessionView::Context) {
            self.reseat_context_list();
        }
        Effect::None
    }

    /// Puts the Changed files selection on a file row: folder and rule
    /// rows take no Enter or click, so the view opens with a file
    /// focused.
    fn reseat_files_list(&mut self) {
        let (workspace, viewed) = self.changed_files_roots();
        let takes = changed_files_view::file_takes(
            self.panel_state.changes(),
            workspace,
            viewed.as_deref(),
        );
        let Some((rows, height)) = self.session_view_list_metrics() else {
            return;
        };
        if let Some(Open::Files(list)) = self.session_views.open.as_mut() {
            list.rest_on(&takes, rows, height);
        }
    }

    /// Opens a running list with the first row that can open an item focused.
    fn reseat_running_list(&mut self) {
        let takes = self.session_view_list_takes();
        let Some((rows, height)) = self.session_view_list_metrics() else {
            return;
        };
        if let Some(Open::Delegates(list) | Open::Jobs(list) | Open::AllDelegates(list)) =
            self.session_views.open.as_mut()
        {
            list.rest_on(&takes, rows, height);
        }
    }

    /// Opens a context breakdown with its first actionable category focused.
    fn reseat_context_list(&mut self) {
        let Some((rows, height)) = self.session_view_list_metrics() else {
            return;
        };
        let takes = self.context_action_rows();
        if let Some(Open::Context(list)) = self.session_views.open.as_mut() {
            list.rest_on(&takes, rows, height);
        }
    }

    fn open_context_row(&mut self, row: usize) -> bool {
        let takes = self.context_action_rows();
        let Some(action) = takes.iter().position(|at| *at == row) else {
            return false;
        };
        let rate = self.session_views.rate.rate();
        let width = self.column_width();
        let sized = self.session().and_then(|session| {
            let status = self.panel_state.status_for(session)?;
            let context = status.context.as_ref()?;
            Some(Sized {
                total: context.tokens,
                window: self.panel_state.window_for(session)?,
                trigger: self.panel_state.compaction(),
            })
        });
        if let Some(action) = self
            .session_views
            .context
            .result_action_at_row(row, rate, sized, width)
        {
            let target =
                crate::mouse::TargetId::Line(super::Target::Call(crate::turn::target_id(&action)));
            let mut call_row = self
                .pages()
                .focus_items()
                .into_iter()
                .find_map(|(row, _, item)| (item == target).then_some(row));
            if call_row.is_none() {
                // Result events identify their call, not the ledger that contains it.
                let groups: Vec<_> = self
                    .pages()
                    .focus_items()
                    .into_iter()
                    .filter_map(|(_, _, item)| {
                        if let crate::mouse::TargetId::Line(super::Target::Group(id)) = item {
                            Some(id)
                        } else {
                            None
                        }
                    })
                    .collect();
                for group in groups {
                    self.screen.force_open(&super::Target::Group(group));
                }
                call_row = self
                    .pages()
                    .focus_items()
                    .into_iter()
                    .find_map(|(row, _, item)| (item == target).then_some(row));
            }
            if let Some(row) = call_row {
                self.close_session_view();
                self.jump(row);
                return true;
            }
        }
        let next = match self.session_views.context.page {
            context_view::Page::Breakdown => match action {
                0 => Some(context_view::Page::SystemPrompt),
                1 => Some(context_view::Page::ToolDefinitions),
                2 => Some(context_view::Page::ToolResults),
                _ => None,
            },
            context_view::Page::ToolDefinitions => self
                .session_views
                .context
                .definition_at_action(action)
                .map(context_view::Page::ToolDefinition),
            context_view::Page::SystemPrompt
            | context_view::Page::ToolResults
            | context_view::Page::ToolDefinition(_) => None,
        };
        let Some(next) = next else {
            return false;
        };
        self.session_views.context.page = next;
        if let Some(Open::Context(list)) = self.session_views.open.as_mut() {
            *list = List::default();
        }
        self.reseat_context_list();
        true
    }

    /// The context view's actionable rows in the current frame.
    fn context_action_rows(&self) -> Vec<usize> {
        // The width the draw uses: wrapped results move later headers.
        self.session_view_screen(self.column_width())
            .into_iter()
            .flat_map(|frame| frame.rows.into_iter().enumerate())
            .filter_map(|(at, row)| {
                row.iter()
                    .any(|(_, spot, _)| matches!(spot, Some(Spot::Row(_))))
                    .then_some(at)
            })
            .collect()
    }

    /// Opens Changed files and fetches `rank` from the displayed
    /// figures ordering. The open sends the numstat query first, then
    /// the tracking query, so a file click yields their lines before
    /// the diff line, in that order.
    pub(in crate::app) fn open_changed_file(&mut self, rank: usize) -> Effect {
        let effect = self.open_session_view(SessionView::ChangedFiles);
        if !self.session_view_open() {
            return effect;
        }
        match (effect, self.session_view_file_rank(rank)) {
            (Effect::Send(mut first), Effect::Send(mut second)) => {
                first.append(&mut second);
                Effect::Send(first)
            }
            (first, Effect::None) => first,
            (Effect::None, second) => second,
            (first, _) => first,
        }
    }

    fn changed_files_git_available(&self) -> bool {
        #[cfg(test)]
        if let Some(available) = self.session_views.git_available {
            return available;
        }
        let Some(session) = self.session() else {
            return false;
        };
        let Some(status) = self.panel_state.status_for(session) else {
            return false;
        };
        status.git.is_some() && (cfg!(test) || support::git::git_available())
    }

    #[cfg(test)]
    pub(crate) fn set_git_available_for_test(&mut self, available: bool) {
        self.session_views.git_available = Some(available);
    }

    /// Sends the Changed files figures query over the card's listed
    /// paths, like `open_hooks` sends its query: a late answer after
    /// another open folds nowhere, and with no driver the view opens
    /// showing the card's figures. The tracking query runs on the same
    /// side and channel right after it, over the same paths: both
    /// answers fold through the figures path.
    fn send_figures_request(&mut self) -> Effect {
        self.session_views.figures_request = None;
        self.session_views.figures = None;
        self.session_views.tracking_request = None;
        self.session_views.tracking = None;
        let Some(session) = self.session().cloned() else {
            return Effect::None;
        };
        if !self.changed_files_git_available() {
            self.session_views.git_unavailable = true;
            return Effect::None;
        }
        if !self.connected() {
            return Effect::None;
        }
        self.session_views.git_unavailable = false;
        let paths: Vec<&str> = changed_files_view::ranked(self.panel_state.changes())
            .into_iter()
            .map(|(path, _, _)| path)
            .collect();
        if paths.is_empty() {
            return Effect::None;
        }
        let id = support::mint("c_");
        let line = shell::command(
            &id,
            &session,
            &changed_files_view::numstat_command(&paths),
            false,
        );
        self.outbox.wait(&id, super::Waiting::Figures);
        self.session_views.figures_request = Some(id);
        let tracking_id = support::mint("c_");
        let tracking_line = shell::command(
            &tracking_id,
            &session,
            &changed_files_view::tracking_command(&paths),
            false,
        );
        self.outbox.wait(&tracking_id, super::Waiting::Figures);
        self.session_views.tracking_request = Some(tracking_id);
        Effect::Send(vec![line, tracking_line])
    }

    /// The Changed files rows' figures: the numstat answer resolved
    /// over the card's sums, or the card's sums until the figures and
    /// tracking answers both arrive. The list and the Enter rank share
    /// this, so rows and fetching always agree.
    fn displayed_figures(&self) -> changed_files_view::ResolvedFigures {
        // A failed Git query invalidates any partial answer from this
        // view-open: the card remains the independent source of figures.
        if self.session_views.git_unavailable {
            return changed_files_view::resolve_figures(
                self.panel_state.changes(),
                None,
                &std::collections::BTreeMap::new(),
                None,
                self.workspace_root(),
                self.workspace().as_deref(),
            );
        }
        // The viewed workspace names the hub workspace on a remote
        // terminal, whose card holds hub workspace paths.
        let viewed = self.workspace();
        match self.session_views.figures.as_ref() {
            Some(answer) => changed_files_view::resolve_figures(
                self.panel_state.changes(),
                Some(answer.raw.as_str()),
                &answer.lines,
                self.session_views.tracking.as_ref(),
                self.workspace_root(),
                viewed.as_deref(),
            ),
            None => changed_files_view::resolve_figures(
                self.panel_state.changes(),
                None,
                &std::collections::BTreeMap::new(),
                None,
                self.workspace_root(),
                viewed.as_deref(),
            ),
        }
    }

    /// Unions the fold's no-diff paths into the view-open set: paths the
    /// numstat answer omits that tracking does not call untracked. Runs
    /// only with both answers stored; until then the rows show the card.
    fn mark_fold_no_diff(&mut self) {
        if self.session_views.git_unavailable {
            return;
        }
        let (Some(figures), Some(tracking)) = (
            self.session_views.figures.as_ref(),
            self.session_views.tracking.as_ref(),
        ) else {
            return;
        };
        let viewed = self.workspace();
        let dim = changed_files_view::resolve_figures(
            self.panel_state.changes(),
            Some(figures.raw.as_str()),
            &figures.lines,
            Some(tracking),
            self.workspace_root(),
            viewed.as_deref(),
        )
        .dim;
        for path in dim {
            self.session_views.no_diff.insert(path);
        }
    }

    /// Whether a session view is open.
    pub(crate) fn session_view_open(&self) -> bool {
        self.session_views.open.is_some()
    }

    /// Hands `key` to the open session view. `None` with no view open or
    /// for Ctrl+C.
    pub(in crate::app) fn session_view_key(&mut self, key: &Key) -> Option<Effect> {
        if !self.session_view_open() || *key == Key::CtrlC {
            return None;
        }
        if matches!(self.session_views.open, Some(Open::Call(_))) {
            return self.call_view_key(key);
        }
        if matches!(self.session_views.open, Some(Open::Rewind(_))) {
            return self.rewind_key(key);
        }
        if *key == Key::Esc && matches!(self.session_views.open, Some(Open::Context(_))) {
            let page = self.session_views.context.page;
            let back = match page {
                context_view::Page::Breakdown => None,
                context_view::Page::ToolDefinition(_) => Some(context_view::Page::ToolDefinitions),
                context_view::Page::SystemPrompt
                | context_view::Page::ToolDefinitions
                | context_view::Page::ToolResults => Some(context_view::Page::Breakdown),
            };
            if let Some(back) = back {
                self.session_views.context.page = back;
                if let Some(Open::Context(list)) = self.session_views.open.as_mut() {
                    *list = List::default();
                }
                self.reseat_context_list();
                return Some(Effect::None);
            }
        }
        if *key == Key::Esc {
            self.close_session_view();
            return Some(Effect::None);
        }
        if *key == Key::Enter
            && let Some(Open::Usage(list)) = self.session_views.open.as_ref()
        {
            self.open_usage_turn(list.selected());
            return Some(Effect::None);
        }
        let (rows, height) = self.session_view_list_metrics()?;
        if matches!(self.session_views.open, Some(Open::Usage(_))) {
            let takes = self.session_view_usage_turn_rows();
            if let Some(Open::Usage(list)) = self.session_views.open.as_mut() {
                if *key == Key::PageUp || *key == Key::PageDown {
                    list.key(key, rows, height);
                    list.rest_on(&takes, rows, height);
                } else {
                    list.key_over(key, rows, height, &takes);
                }
            }
            return Some(Effect::None);
        }
        if matches!(
            self.session_views.open,
            Some(Open::Delegates(_)) | Some(Open::Jobs(_)) | Some(Open::AllDelegates(_))
        ) {
            // Enter resolves the selected row to its serial at key time,
            // where no press/release race exists; opening the item's view
            // closes the list. Only item rows take focus, and the ends stay
            // put rather than wrapping.
            if key.is_enter_or_space() {
                return Some(self.session_view_open_selected());
            }
            let takes = self.session_view_list_takes();
            if let Some(Open::Delegates(list) | Open::Jobs(list) | Open::AllDelegates(list)) =
                self.session_views.open.as_mut()
            {
                let selected = list.selected();
                let stays_at_end = (*key == Key::Up && takes.first() == Some(&selected))
                    || (*key == Key::Down && takes.last() == Some(&selected));
                if stays_at_end {
                    list.rest_on(&takes, rows, height);
                } else {
                    list.key_over(key, rows, height, &takes);
                    if *key == Key::PageUp || *key == Key::PageDown {
                        list.rest_on(&takes, rows, height);
                    }
                }
            }
            return Some(Effect::None);
        }
        if matches!(self.session_views.open, Some(Open::Context(_))) {
            if key.is_enter_or_space() {
                let selected = match self.session_views.open.as_ref() {
                    Some(Open::Context(list)) => list.selected(),
                    _ => usize::MAX,
                };
                if self.open_context_row(selected) {
                    return Some(Effect::None);
                }
            }
            let takes = self.context_action_rows();
            if let Some(Open::Context(list)) = self.session_views.open.as_mut() {
                list.key_over(key, rows, height, &takes);
                if *key == Key::PageUp || *key == Key::PageDown {
                    list.rest_on(&takes, rows, height);
                }
            }
            return Some(Effect::None);
        }
        if let Some(Open::Files(list)) = self.session_views.open.as_ref() {
            if *key == Key::CtrlG {
                // Ctrl+G opens the chosen file in the editor at its first
                // change, through the same path as every other view.
                return Some(self.open_in_editor());
            }
            if self.session_views.diff.is_some() {
                self.session_views.diff_list.key(key, rows, height);
            } else if key.is_enter_or_space() {
                return Some(self.session_view_file_enter(list.selected()));
            } else {
                // Folder and rule rows take no Enter: the selection moves
                // over file rows only.
                let (workspace, viewed) = self.changed_files_roots();
                let takes = changed_files_view::file_takes(
                    self.panel_state.changes(),
                    workspace,
                    viewed.as_deref(),
                );
                if let Some(Open::Files(list)) = self.session_views.open.as_mut() {
                    list.key_over(key, rows, height, &takes);
                }
            }
            return Some(Effect::None);
        }
        if let Some(
            Open::Usage(list)
            | Open::Quota(list)
            | Open::Context(list)
            | Open::Status(list)
            | Open::ReleaseNotes(list)
            | Open::Hooks(list),
        ) = self.session_views.open.as_mut()
        {
            list.key(key, rows, height);
        }
        Some(Effect::None)
    }

    /// Closes `/usage` and scrolls to the selected turn's start when the
    /// selected row is a turn row with a durable start event.
    fn open_usage_turn(&mut self, row: usize) -> bool {
        let Some(target) = self.usage_turn_target(row) else {
            return false;
        };
        self.close_session_view();
        self.jump(target);
        true
    }

    /// The `/usage` turn rows that can take list focus.
    fn session_view_usage_turn_rows(&self) -> Vec<usize> {
        self.session_view_screen(0)
            .map(|frame| {
                frame
                    .rows
                    .iter()
                    .enumerate()
                    .filter_map(|(at, row)| {
                        row.first()
                            .and_then(|cell| usage_view::displayed_turn_number(&cell.0))
                            .map(|_| at)
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Resolves a frame row through its displayed turn number to the
    /// conversation row where that turn started.
    fn usage_turn_target(&self, row: usize) -> Option<usize> {
        let frame = self.session_view_screen(0)?;
        let label = frame.rows.get(row)?.first()?.0.trim();
        let number = usage_view::displayed_turn_number(label)?;
        let turn_index = number.checked_sub(1)?;
        let seq = self.session_views.usage_turn_starts.get(turn_index)?.1?;
        self.pages().seq_row(self.session()?, seq, 0)
    }

    /// Shifts the open session view's window one wheel step through its
    /// own entry point: the call's viewport and the rewind list through
    /// theirs; running lists settle onto an item row, while other lists
    /// keep their selection while shown. `None` with no view open. Never
    /// an Up/Down step: the keys keep their own path.
    pub(in crate::app) fn session_view_wheel(&mut self, up: bool) -> Option<Effect> {
        if matches!(self.session_views.open, Some(Open::Call(_))) {
            return Some(self.call_view_wheel(up));
        }
        if matches!(self.session_views.open, Some(Open::Rewind(_))) {
            return Some(self.rewind_wheel(up));
        }
        let (rows, height) = self.session_view_list_metrics()?;
        if self.session_views.diff.is_some() {
            self.session_views.diff_list.wheel(up, rows, height, 3);
            return Some(Effect::None);
        }
        if matches!(self.session_views.open, Some(Open::Usage(_))) {
            let takes = self.session_view_usage_turn_rows();
            if let Some(Open::Usage(list)) = self.session_views.open.as_mut() {
                list.wheel(up, rows, height, 3);
                list.rest_on(&takes, rows, height);
            }
            return Some(Effect::None);
        }
        let takes = self.session_view_list_takes();
        if let Some(Open::Delegates(list) | Open::Jobs(list) | Open::AllDelegates(list)) =
            self.session_views.open.as_mut()
        {
            list.wheel(up, rows, height, 3);
            list.rest_on(&takes, rows, height);
            return Some(Effect::None);
        }
        if matches!(self.session_views.open, Some(Open::Context(_))) {
            let takes = self.context_action_rows();
            if let Some(Open::Context(list)) = self.session_views.open.as_mut() {
                list.wheel(up, rows, height, 3);
                list.rest_on(&takes, rows, height);
            }
            return Some(Effect::None);
        }
        if let Some(
            Open::Files(list)
            | Open::Usage(list)
            | Open::Quota(list)
            | Open::Context(list)
            | Open::Status(list)
            | Open::ReleaseNotes(list)
            | Open::Hooks(list),
        ) = self.session_views.open.as_mut()
        {
            list.wheel(up, rows, height, 3);
        }
        Some(Effect::None)
    }

    /// Hands the horizontal-left edit key to the diff view. Other editing
    /// keys are swallowed while a session view is open.
    pub(in crate::app) fn session_view_edit(&mut self, edit: &Edit) -> Option<Effect> {
        if !self.session_view_open() {
            return None;
        }
        if *edit != Edit::Left {
            return Some(Effect::None);
        }
        if !matches!(self.session_views.open, Some(Open::Files(_))) {
            return Some(Effect::None);
        }
        if self.session_views.diff.is_none() {
            return Some(Effect::None);
        }
        self.session_views.request = None;
        self.session_views.diff = None;
        self.session_views.diff_list = List::default();
        Some(Effect::None)
    }

    /// Handles a click on the open view's close target or a row.
    pub(in crate::app) fn session_view_click(&mut self, spot: Spot) -> Effect {
        if matches!(
            self.session_views.open,
            Some(Open::Delegates(_)) | Some(Open::Jobs(_)) | Some(Open::AllDelegates(_))
        ) {
            // A click on the text opens the row's serial, running or
            // finished; a row-area click settles focus on an item row.
            match spot {
                Spot::Close => self.close_session_view(),
                Spot::Item(serial) => return self.open_serial(serial),
                Spot::Row(at) => {
                    if let Some((rows, height)) = self.session_view_list_metrics() {
                        let takes = self.session_view_list_takes();
                        if let Some(
                            Open::Delegates(list) | Open::Jobs(list) | Open::AllDelegates(list),
                        ) = self.session_views.open.as_mut()
                        {
                            list.select(at, rows, height);
                            list.rest_on(&takes, rows, height);
                        }
                    }
                }
                Spot::Esc | Spot::Cell(_, _) | Spot::Switch { .. } | Spot::Revoke(_) => {}
            }
            return Effect::None;
        }
        if matches!(self.session_views.open, Some(Open::Call(_))) {
            // The top row closes the view with the call's row still
            // focused, as Esc does; a body row selects it.
            if spot == Spot::Close {
                self.close_call_view_inner();
                return Effect::None;
            }
            return self.call_view_click(&spot);
        }
        if let Spot::Row(at) = spot
            && matches!(self.session_views.open, Some(Open::Context(_)))
        {
            let takes = self.context_action_rows();
            if takes.contains(&at)
                && let Some((rows, height)) = self.session_view_list_metrics()
                && let Some(Open::Context(list)) = self.session_views.open.as_mut()
            {
                list.select(at, rows, height);
            }
            self.open_context_row(at);
            return Effect::None;
        }
        if let Some(Open::Rewind(_)) = self.session_views.open {
            return self.rewind_click(spot);
        }
        if spot == Spot::Close {
            self.close_session_view();
            return Effect::None;
        }
        if let Spot::Row(at) = spot
            && matches!(self.session_views.open, Some(Open::Usage(_)))
        {
            self.open_usage_turn(at);
            return Effect::None;
        }
        let Some((rows, height)) = self.session_view_list_metrics() else {
            return Effect::None;
        };
        if matches!(self.session_views.open, Some(Open::Files(_))) {
            if self.session_views.diff.is_some() {
                match spot {
                    Spot::Row(at) => self.session_views.diff_list.select(at, rows, height),
                    // A click on "Open in editor ›" runs the same editor
                    // path as Ctrl+G.
                    Spot::Cell(_, _) => return self.open_in_editor(),
                    Spot::Esc
                    | Spot::Close
                    | Spot::Switch { .. }
                    | Spot::Revoke(_)
                    | Spot::Item(_) => {}
                }
                return Effect::None;
            }
            if let Spot::Row(at) = spot {
                // A click on a file row does what Enter does on it; a
                // click on a folder or rule row is a no-op, never a diff
                // request for a stale rank.
                let (workspace, viewed) = self.changed_files_roots();
                let takes = changed_files_view::file_takes(
                    self.panel_state.changes(),
                    workspace,
                    viewed.as_deref(),
                );
                if !takes.contains(&at) {
                    return Effect::None;
                }
                if let Some(Open::Files(list)) = self.session_views.open.as_mut() {
                    list.select(at, rows, height);
                }
                return self.session_view_file_enter(at);
            }
            return Effect::None;
        }
        if let Spot::Row(at) = spot
            && let Some(
                Open::Usage(list)
                | Open::Quota(list)
                | Open::Context(list)
                | Open::Status(list)
                | Open::ReleaseNotes(list)
                | Open::Hooks(list),
            ) = self.session_views.open.as_mut()
        {
            list.select(at, rows, height);
        }
        Effect::None
    }

    /// Opens the selected list row's item: the row resolves to its serial
    /// at key time; a serial whose job is gone opens nothing, and a
    /// finished job opens its replay.
    fn session_view_open_selected(&mut self) -> Effect {
        let selected = match self.session_views.open.as_ref() {
            Some(Open::Delegates(list))
            | Some(Open::Jobs(list))
            | Some(Open::AllDelegates(list)) => list.selected(),
            Some(Open::Usage(_))
            | Some(Open::Quota(_))
            | Some(Open::Context(_))
            | Some(Open::Status(_))
            | Some(Open::Files(_))
            | Some(Open::ReleaseNotes(_))
            | Some(Open::Call(_))
            | Some(Open::Rewind(_))
            | Some(Open::Hooks(_))
            | None => {
                return Effect::None;
            }
        };
        let serial = self
            .session_view_list_serials()
            .get(selected)
            .copied()
            .flatten();
        match serial {
            Some(serial) => self.open_serial(serial),
            None => Effect::None,
        }
    }

    /// The open list's rows in frame order: each row's job serial, `None`
    /// where the item fold names none. A delegate fills two rows with one
    /// serial; a job fills one.
    fn session_view_list_serials(&self) -> Vec<Option<u64>> {
        match self.session_views.open.as_ref() {
            Some(Open::Delegates(_) | Open::Jobs(_) | Open::AllDelegates(_)) => self
                .session_view_screen(0)
                .into_iter()
                .flat_map(|frame| frame.rows)
                .map(|cells| {
                    cells.into_iter().find_map(|(_, spot, _)| match spot {
                        Some(Spot::Item(serial)) => Some(serial),
                        _ => None,
                    })
                })
                .collect(),
            Some(Open::Usage(_))
            | Some(Open::Quota(_))
            | Some(Open::Context(_))
            | Some(Open::Status(_))
            | Some(Open::Files(_))
            | Some(Open::ReleaseNotes(_))
            | Some(Open::Call(_))
            | Some(Open::Rewind(_))
            | Some(Open::Hooks(_))
            | None => Vec::new(),
        }
    }

    /// Running-list row indices that can open an item.
    fn session_view_list_takes(&self) -> Vec<usize> {
        self.session_view_list_serials()
            .into_iter()
            .enumerate()
            .filter_map(|(at, serial)| serial.map(|_| at))
            .collect()
    }

    /// The open session view's frame with no window: the Tool results page
    /// leaves its body rows empty, so a caller reading rows or headers
    /// decodes no result. A draw uses [`Self::session_view_window`].
    pub(crate) fn session_view_screen(&self, width: u16) -> Option<Frame> {
        self.session_view_window(width, 0)
    }

    /// The open session view's frame, the Tool results page filled for
    /// `height` rows from the list's top. Every view's row count except the
    /// release notes' and the context view's is independent of `width`,
    /// which lets key handling count rows at width zero; the notes wrap at
    /// the width, so width zero resolves to the width the draw uses, and the
    /// context view's callers pass the column width.
    pub(crate) fn session_view_window(&self, width: u16, height: usize) -> Option<Frame> {
        match self.session_views.open.as_ref()? {
            Open::Usage(list) => Some(crate::usage_view::frame(
                &self.session_views.usage,
                self.panel_state.budget(),
                *list,
            )),
            Open::Quota(list) => Some(crate::quota_view::frame(
                &self.panel_state.quota.rows,
                self.panel_state.quota.notice_at,
                self.panel_state.quota.fetching(),
                *list,
                width,
                epoch_ms(self),
            )),
            Open::Context(list) => {
                let sized = self.session().and_then(|session| {
                    let status = self.panel_state.status_for(session)?;
                    let context = status.context.as_ref()?;
                    Some(Sized {
                        total: context.tokens,
                        window: self.panel_state.window_for(session)?,
                        trigger: self.panel_state.compaction(),
                    })
                });
                Some(context_view::frame(
                    &self.session_views.context,
                    self.session_views.rate.rate(),
                    sized,
                    *list,
                    width,
                    height,
                ))
            }
            Open::Status(list) => Some(crate::status_view::frame(
                &crate::status_view::Facts {
                    session: self.session(),
                    status: self.panel_state.status(),
                    credential: self.panel_state.credential(),
                    hub: match &self.home.launch.location {
                        crate::LaunchLocation::Local { .. } => None,
                        crate::LaunchLocation::Remote { hub } => Some(hub.as_str()),
                    },
                    version: Some(self.home.launch.version.as_str()),
                    mode: crate::view::panel::permission_mode(self),
                },
                *list,
                width,
            )),
            Open::Files(list) => {
                let chosen = self
                    .session_views
                    .diff
                    .as_ref()
                    .map(|(path, diff)| (path.as_str(), diff));
                let list = if chosen.is_some() {
                    self.session_views.diff_list
                } else {
                    *list
                };
                let displayed = if self.session_views.git_unavailable {
                    None
                } else {
                    self.session_views
                        .figures
                        .as_ref()
                        .map(|_| self.displayed_figures())
                };
                let (workspace, viewed) = self.changed_files_roots();
                let mut frame = changed_files_view::frame(
                    self.panel_state.changes(),
                    displayed.as_ref(),
                    chosen,
                    list,
                    &self.session_views.no_diff,
                    workspace,
                    viewed.as_deref(),
                    width,
                );
                if self.session_views.git_unavailable {
                    let chrome = frame.chrome.get_or_insert_with(|| crate::swapped::Chrome {
                        top: Vec::new(),
                        top_placement: crate::swapped::ChromeTopPlacement::AfterTitleGap,
                        draft: None,
                        footer: Vec::new(),
                    });
                    chrome.top.push(vec![(
                        changed_files_view::NEEDS_GIT.to_owned(),
                        crate::swapped::Ink::Plain.style(),
                    )]);
                }
                Some(frame)
            }
            Open::ReleaseNotes(list) => {
                let home = &self.home;
                // Width zero means a metrics call, not a draw: wrap at
                // the width the draw uses.
                let width = if width == 0 {
                    self.notes_width()
                } else {
                    width
                };
                Some(crate::release_notes::frame(
                    home.launch.release_notes,
                    home.launch.version.as_str(),
                    *list,
                    width,
                    self.notes_height(),
                ))
            }
            Open::Delegates(list) => Some(crate::running_view::delegates_frame(self, *list)),
            Open::Jobs(list) => Some(crate::running_view::jobs_frame(self, *list)),
            Open::AllDelegates(list) => Some(crate::running_view::all_delegates_frame(self, *list)),
            Open::Call(view) => Some(view.frame()),
            Open::Rewind(list) => {
                let jobs = self.rewind_stopping();
                let detached = self.rewind_detached();
                Some(super::rewind::frame(&self.rewind, &jobs, &detached, *list))
            }
            Open::Hooks(list) => {
                let rows = self.session_views.hooks_rows.as_deref().unwrap_or(&[]);
                Some(super::hooks_view::frame(rows, *list, width))
            }
        }
    }

    fn session_view_list_metrics(&self) -> Option<(usize, usize)> {
        let width = if matches!(self.session_views.open, Some(Open::Context(_))) {
            self.column_width()
        } else {
            0
        };
        let frame = self.session_view_screen(width)?;
        // The notes page the drawn height: the conversation's attached,
        // the whole screen's on home.
        let height = if matches!(self.session_views.open, Some(Open::ReleaseNotes(_))) {
            self.notes_height()
        } else {
            self.conversation_height()
        };
        Some((
            frame.rows.len(),
            crate::swapped::rows_height(&frame, height),
        ))
    }

    /// The width the release-notes frame wraps at when no draw width is
    /// given: the conversation column attached, the whole screen on
    /// home, matching the draw.
    fn notes_width(&self) -> u16 {
        if self.session().is_some() {
            self.column_width()
        } else {
            self.screen_size().0
        }
    }

    /// The height the release-notes frame pages at: the conversation's
    /// attached, the whole screen's on home, matching the draw.
    fn notes_height(&self) -> usize {
        if self.session().is_some() {
            self.conversation_height()
        } else {
            usize::from(self.screen_size().1)
        }
    }

    /// Whether the Changed files list or diff is open.
    pub(in crate::app) fn changed_files_open(&self) -> bool {
        matches!(self.session_views.open, Some(Open::Files(_)))
    }

    /// The Changed files selection for the editor: the workspace-relative
    /// path with its first line. The selected row reads line 1 from the
    /// list, the shown file its first hunk's new-side start from the
    /// diff, or line 1 with no hunk. None with no Files view open or no
    /// selected row.
    pub(in crate::app) fn changed_file_selection(&self) -> Option<(String, u64)> {
        let Some(Open::Files(list)) = self.session_views.open.as_ref() else {
            return None;
        };
        match self.session_views.diff.as_ref() {
            Some((path, Diff::Lines { lines, .. })) => {
                Some((path.clone(), changed_files_view::first_hunk_line(lines)))
            }
            Some((path, _)) => Some((path.clone(), 1)),
            None => {
                // The grouped row's path: a folder or rule row selects
                // no file, so Ctrl+G opens nothing.
                let (workspace, viewed) = self.changed_files_roots();
                let plan = changed_files_view::list_rows(
                    self.panel_state.changes(),
                    workspace,
                    viewed.as_deref(),
                );
                let path = changed_files_view::row_path(&plan, list.selected())?;
                Some((path.to_owned(), 1))
            }
        }
    }

    /// The Changed files file Ctrl+G opens on a local terminal, with its
    /// first line: the selection below the local launch workspace. None
    /// with no Files view open, no selected row, or no local workspace.
    pub(in crate::app) fn changed_file_for_editor(&self) -> Option<(PathBuf, u64)> {
        let root = self.workspace_root()?;
        let (path, line) = self.changed_file_selection()?;
        Some((root.join(path), line))
    }

    /// Ctrl+G on Changed files on a remote terminal: fetches the hub file
    /// at the session's workspace and opens a temporary copy in the
    /// editor, at the selection's first line. The copy waits in the
    /// holder for the editor's return. A fetch or copy failure is the
    /// notice and nothing opens, as is no selection or no workspace.
    pub(in crate::app) fn open_remote_changed_file(&mut self) -> Effect {
        let Some(remote) = self.remote() else {
            return Effect::None;
        };
        let Some((relative, line)) = self.changed_file_selection() else {
            return Effect::None;
        };
        let Some(workspace) = self.workspace() else {
            self.push_notice(
                ErrorCode::IoFailed,
                super::config_views::UNAVAILABLE.to_owned(),
            );
            return Effect::None;
        };
        let hub = workspace.join(&relative);
        let (text, version) =
            match remote.fetch_workspace_file(&workspace, std::path::Path::new(&relative)) {
                Ok(fetched) => fetched,
                Err(error) => {
                    self.push_notice(ErrorCode::IoFailed, error.message);
                    return Effect::None;
                }
            };
        match crate::remote::RemoteCopy::create(&std::env::temp_dir(), &hub, &text, version) {
            Ok(copy) => {
                let temp = copy.temp.clone();
                self.session_views.copy = Some(copy);
                Effect::OpenFile(crate::editor::OpenFile {
                    path: temp,
                    line: Some(line),
                })
            }
            Err(error) => {
                self.push_notice(ErrorCode::IoFailed, error.to_string());
                Effect::None
            }
        }
    }

    /// The Changed files editor returned: the view reads the file's diff
    /// again, so its hunk shows the edit, and re-reads the numstat
    /// figures, so its row's counts show it. Returns both request lines
    /// to send, the diff line then the figures line. An error is the
    /// notice, and the re-read still runs while the view is open; with
    /// the view closed, or a path outside the workspace, nothing is sent.
    /// A returned remote copy writes back to its hub file first, so the
    /// edit lands on the hub: only while the file still has the fetched
    /// version, else the file stays unwritten with the changed-file
    /// notice, and the re-read still runs.
    pub(crate) fn changed_file_closed(
        &mut self,
        path: &std::path::Path,
        result: Result<(), String>,
    ) -> Vec<String> {
        if let Err(message) = &result {
            self.push_notice(ErrorCode::IoFailed, message.clone());
        }
        let remote_relative = self.close_remote_copy(path, result.is_ok());
        if !self.changed_files_open() {
            return Vec::new();
        }
        let relative = match remote_relative {
            Some(relative) => relative,
            None => match self.workspace_root().map(|root| root.to_path_buf()) {
                Some(root) => match path.strip_prefix(&root).ok().and_then(|path| path.to_str()) {
                    Some(path) => path.to_owned(),
                    None => return Vec::new(),
                },
                None => return Vec::new(),
            },
        };
        let mut lines = Vec::new();
        if let Effect::Send(mut diff) = self.send_diff_request(&relative) {
            lines.append(&mut diff);
        }
        if let Effect::Send(mut figures) = self.send_figures_request() {
            lines.append(&mut figures);
        }
        lines
    }

    /// Takes a returned remote Changed files copy off the holder: with a
    /// clean editor return its text writes back to the hub file, but only
    /// while the file still has the fetched version. A hub-side edit in
    /// between leaves the file unwritten with the hub's message as the
    /// notice. Returns the hub-relative path for the reread, or None when
    /// `path` is not the open copy or nothing addresses it.
    fn close_remote_copy(&mut self, path: &std::path::Path, write: bool) -> Option<String> {
        let held = self.session_views.copy.as_ref()?;
        if held.temp != path {
            return None;
        }
        let copy = self.session_views.copy.take()?;
        let workspace = self.workspace();
        let relative = workspace.as_ref().and_then(|workspace| {
            copy.hub
                .strip_prefix(workspace)
                .ok()
                .and_then(|relative| relative.to_str())
                .map(str::to_owned)
        });
        if write
            && let (Some(workspace), Some(relative)) = (workspace, relative.clone())
            && let Some(remote) = self.remote()
        {
            let written = std::fs::read_to_string(&copy.temp)
                .map_err(|error| error.to_string())
                .and_then(|text| {
                    remote
                        .store_workspace_file(
                            &workspace,
                            std::path::Path::new(&relative),
                            &text,
                            &copy.version,
                        )
                        .map_err(|error| error.message)
                });
            if let Err(message) = written {
                self.push_notice(ErrorCode::IoFailed, message);
            }
        }
        relative
    }

    /// Enter or a click on the grouped list row `at`: the row's path
    /// sends its diff request through its ranked index, while a folder
    /// or rule row sends nothing, and a stale rank leaves an empty list.
    fn session_view_file_enter(&mut self, at: usize) -> Effect {
        let (workspace, viewed) = self.changed_files_roots();
        let plan =
            changed_files_view::list_rows(self.panel_state.changes(), workspace, viewed.as_deref());
        let Some(path) = changed_files_view::row_path(&plan, at).map(str::to_owned) else {
            return Effect::None;
        };
        let displayed = self.displayed_figures();
        let Some(rank) = changed_files_view::ranked(&displayed.figures)
            .iter()
            .position(|(candidate, _, _)| *candidate == path.as_str())
        else {
            return Effect::None;
        };
        self.session_view_file_rank(rank)
    }

    /// Starts the selected file's diff request, or leaves an empty list when
    /// `rank` no longer names a file in the displayed figures ordering.
    fn session_view_file_rank(&mut self, rank: usize) -> Effect {
        let displayed = self.displayed_figures();
        let Some((path, _, _)) = changed_files_view::ranked(&displayed.figures)
            .get(rank)
            .copied()
        else {
            return Effect::None;
        };
        let path = path.to_owned();
        self.send_diff_request(&path)
    }

    /// Starts the diff request for `path`: the answering line fills the
    /// shown diff, a rejection its message, and while disconnected the
    /// diff reads that the terminal is not connected.
    fn send_diff_request(&mut self, path: &str) -> Effect {
        if !self.connected() {
            self.session_views.request = None;
            self.session_views.diff =
                Some((path.to_owned(), Diff::Failed("Not connected.".to_owned())));
            return Effect::None;
        }
        let Some(session) = self.session().cloned() else {
            return Effect::None;
        };
        if !self.changed_files_git_available() {
            self.session_views.git_unavailable = true;
            return Effect::None;
        }
        let id = support::mint("c_");
        let line = shell::command(
            &id,
            &session,
            &changed_files_view::diff_command(path),
            false,
        );
        self.outbox.wait(&id, super::Waiting::Diff);
        self.session_views.request = Some((id, path.to_owned()));
        self.session_views.diff = Some((path.to_owned(), Diff::Reading));
        self.session_views.diff_list = List::default();
        Effect::Send(vec![line])
    }

    /// Folds one line from the attached session into the session views,
    /// returning the call view's follow-up fetch lines.
    pub(in crate::app) fn session_views_line(
        &mut self,
        envelope: &Envelope,
        answer: Option<&super::answer::Answer<'_>>,
    ) -> Vec<String> {
        self.session_views.rate.fold(envelope);
        self.session_views.context.fold(envelope);
        let kind = envelope.kind();
        if kind == contract::events::EventKind::TurnStarted {
            if let Some(turn) = &envelope.turn_id {
                if !self
                    .session_views
                    .usage_turn_starts
                    .iter()
                    .any(|(seen, _)| seen == turn)
                {
                    self.session_views
                        .usage_turn_starts
                        .push((turn.clone(), envelope.seq));
                }
                self.session_views.usage.turn_started(turn.clone());
            }
        } else if kind == contract::events::EventKind::TurnCompleted {
            self.session_views.usage.turn_completed();
        } else if kind == contract::events::EventKind::FiberExited {
            if let Some(exited) = super::read!(envelope, FiberExited) {
                self.session_views
                    .usage
                    .fiber_exited(exited.suspended_on.is_some());
            }
        } else if kind == contract::events::EventKind::FiberStarted {
            if let Some(started) = super::read!(envelope, FiberStarted) {
                self.session_views.usage.fiber_started(started.resumed);
            }
        } else if kind == contract::events::EventKind::JobStarted {
            if let Some(started) = super::read!(envelope, JobStarted) {
                self.session_views
                    .usage
                    .job_started(started.job_id, started.description);
            }
        } else if kind == contract::events::EventKind::DelegateStarted {
            if let Some(started) = super::read!(envelope, DelegateStarted) {
                self.session_views.usage.delegate_started(&started);
            }
        } else if kind == contract::events::EventKind::UsageRecorded {
            if let Some(recorded) = super::read!(envelope, UsageRecorded) {
                self.session_views
                    .usage
                    .recorded(envelope.turn_id.clone(), recorded);
            }
        } else if kind == contract::events::EventKind::CommandAccepted {
            if let Some(accepted) = super::read!(envelope, CommandAccepted) {
                match answer.and_then(|answer| answer.waiting.as_ref()) {
                    Some(waiting @ (super::Waiting::Fork | super::Waiting::RewindSend)) => {
                        return self
                            .rewind_send_accepted(&accepted, waiting)
                            .unwrap_or_default();
                    }
                    Some(super::Waiting::RewindHistory) => {
                        return self.rewind_answered(envelope, &accepted);
                    }
                    Some(super::Waiting::Dismiss(_)) => return Vec::new(),
                    Some(super::Waiting::ChangeWorkspace(_)) => return Vec::new(),
                    Some(super::Waiting::ClearStart) => return Vec::new(),
                    Some(super::Waiting::ClearClose) => return Vec::new(),
                    Some(super::Waiting::History) => return Vec::new(),
                    Some(super::Waiting::ImageFetch { .. })
                    | Some(super::Waiting::ImageDisplay { .. }) => {
                        return Vec::new();
                    }
                    Some(super::Waiting::Sessions) => return Vec::new(),
                    Some(super::Waiting::Abandoned) => return Vec::new(),
                    Some(
                        super::Waiting::Directories(..)
                        | super::Waiting::Subscribe { .. }
                        | super::Waiting::Stop
                        | super::Waiting::Delete
                        | super::Waiting::Archive
                        | super::Waiting::OfferImport
                        | super::Waiting::DeleteDiscovery(..)
                        | super::Waiting::DeleteStop { .. }
                        | super::Waiting::DeleteFinal(..)
                        | super::Waiting::ArchiveDiscovery(..)
                        | super::Waiting::ArchiveStop { .. }
                        | super::Waiting::ArchiveFinal(..)
                        | super::Waiting::Feed
                        | super::Waiting::Recent(..)
                        | super::Waiting::Close,
                    ) => return Vec::new(),
                    Some(super::Waiting::Figures) | Some(super::Waiting::Diff) => {
                        self.outbox.settled(accepted.command_id.0.as_str());
                        self.session_views_answered(&accepted);
                        return Vec::new();
                    }
                    Some(super::Waiting::Hooks) => {
                        self.outbox.settled(accepted.command_id.0.as_str());
                        self.hooks_answered(&accepted);
                        return Vec::new();
                    }
                    Some(super::Waiting::ArtifactPage) => {
                        self.outbox.settled(accepted.command_id.0.as_str());
                        return self.call_view_answered(&accepted);
                    }
                    Some(
                        super::Waiting::Find
                        | super::Waiting::Commands
                        | super::Waiting::Model
                        | super::Waiting::Reply
                        | super::Waiting::OfferFile
                        | super::Waiting::Steer
                        | super::Waiting::Shell,
                    ) => return Vec::new(),
                    Some(
                        super::Waiting::Branch
                        | super::Waiting::Quota
                        | super::Waiting::ConfigAsk
                        | super::Waiting::Credentials
                        | super::Waiting::CredentialSwitch
                        | super::Waiting::JobStop
                        | super::Waiting::JobInput,
                    ) => return Vec::new(),
                    None => {}
                }
                if matches!(self.session_views.open, Some(Open::Call(_))) {
                    return self.call_view_answered(&accepted);
                }
                if matches!(self.session_views.open, Some(Open::Hooks(_))) {
                    self.hooks_answered(&accepted);
                    return Vec::new();
                }
                self.session_views_answered(&accepted);
            }
        } else if kind == contract::events::EventKind::CommandRejected {
            if let Some(rejected) = super::read!(envelope, CommandRejected) {
                match answer.and_then(|answer| answer.waiting.as_ref()) {
                    Some(super::Waiting::Fork) => {
                        self.rewind_fork_refused(&rejected);
                        return Vec::new();
                    }
                    Some(super::Waiting::RewindSend) => {
                        self.rewind_refused(&rejected);
                        return Vec::new();
                    }
                    Some(super::Waiting::RewindHistory) => {
                        self.rewind_refused(&rejected);
                        return Vec::new();
                    }
                    Some(super::Waiting::Dismiss(_)) => return Vec::new(),
                    Some(super::Waiting::ChangeWorkspace(_)) => return Vec::new(),
                    Some(super::Waiting::ClearStart) => return Vec::new(),
                    Some(super::Waiting::ClearClose) => return Vec::new(),
                    Some(super::Waiting::History) => return Vec::new(),
                    Some(super::Waiting::ImageFetch { .. })
                    | Some(super::Waiting::ImageDisplay { .. }) => {
                        return Vec::new();
                    }
                    Some(super::Waiting::Sessions) => return Vec::new(),
                    Some(super::Waiting::Abandoned) => return Vec::new(),
                    Some(
                        super::Waiting::Directories(..)
                        | super::Waiting::Subscribe { .. }
                        | super::Waiting::Stop
                        | super::Waiting::Delete
                        | super::Waiting::Archive
                        | super::Waiting::OfferImport
                        | super::Waiting::DeleteDiscovery(..)
                        | super::Waiting::DeleteStop { .. }
                        | super::Waiting::DeleteFinal(..)
                        | super::Waiting::ArchiveDiscovery(..)
                        | super::Waiting::ArchiveStop { .. }
                        | super::Waiting::ArchiveFinal(..)
                        | super::Waiting::Feed
                        | super::Waiting::Recent(..)
                        | super::Waiting::Close,
                    ) => return Vec::new(),
                    Some(super::Waiting::Figures) | Some(super::Waiting::Diff) => {
                        let Some(id) = rejected.command_id.as_ref() else {
                            return Vec::new();
                        };
                        self.outbox.settled(id.0.as_str());
                        self.session_views_rejected(&rejected);
                        return Vec::new();
                    }
                    Some(super::Waiting::Hooks) => {
                        let Some(id) = rejected.command_id.as_ref() else {
                            return Vec::new();
                        };
                        self.outbox.settled(id.0.as_str());
                        self.hooks_refused(&rejected);
                        return Vec::new();
                    }
                    Some(super::Waiting::ArtifactPage) => {
                        let Some(id) = rejected.command_id.as_ref() else {
                            return Vec::new();
                        };
                        self.outbox.settled(id.0.as_str());
                        self.call_view_refused(&rejected);
                        return Vec::new();
                    }
                    Some(
                        super::Waiting::Find
                        | super::Waiting::Commands
                        | super::Waiting::Model
                        | super::Waiting::Reply
                        | super::Waiting::OfferFile
                        | super::Waiting::Steer
                        | super::Waiting::Shell,
                    ) => return Vec::new(),
                    Some(
                        super::Waiting::Branch
                        | super::Waiting::Quota
                        | super::Waiting::ConfigAsk
                        | super::Waiting::Credentials
                        | super::Waiting::CredentialSwitch
                        | super::Waiting::JobStop
                        | super::Waiting::JobInput,
                    ) => return Vec::new(),
                    None => {}
                }
                if matches!(self.session_views.open, Some(Open::Call(_))) {
                    self.call_view_refused(&rejected);
                } else if matches!(self.session_views.open, Some(Open::Hooks(_))) {
                    self.hooks_refused(&rejected);
                } else {
                    self.session_views_rejected(&rejected);
                }
            }
        } else if kind == contract::events::EventKind::ToolCallCompleted
            && let Some(done) = super::read!(envelope, ToolCallCompleted)
            && matches!(self.session_views.open, Some(Open::Call(_)))
            && let Some(action) = envelope.action_id.as_ref()
        {
            return self.refresh_call_view(&envelope.session_id, &action.0, &done);
        }
        Vec::new()
    }

    /// A session answer fills only the diff request that still owns its id.
    fn session_views_answered(&mut self, accepted: &CommandAccepted) {
        if self.session_views.figures_request.as_deref() == Some(accepted.command_id.0.as_str()) {
            self.session_views.figures_request = None;
            self.session_views.figures = self.answered_figures(accepted);
            self.mark_fold_no_diff();
        }
        if self.session_views.tracking_request.as_deref() == Some(accepted.command_id.0.as_str()) {
            self.session_views.tracking_request = None;
            self.session_views.tracking = self.answered_tracking(accepted);
            self.mark_fold_no_diff();
        }
        let Some((id, path)) = self.session_views.request.as_ref() else {
            return;
        };
        if id != &accepted.command_id.0 {
            return;
        }
        let path = path.clone();
        self.session_views.request = None;
        let diff = changed_files_view::answer(accepted.result.as_ref());
        // The view learns a path is no-diff only from an `Empty` answer:
        // a committed or undone file stays listed and dim, while a fresh
        // diff unmarks it. An untracked file never lands in the set: its
        // diff reads through --no-index as lines, never empty, per
        // `changed_files_view::diff_command`.
        match &diff {
            Diff::Empty => {
                self.session_views.no_diff.insert(path.clone());
            }
            Diff::Reading | Diff::Lines { .. } | Diff::Failed(_) => {
                self.session_views.no_diff.remove(&path);
            }
        }
        self.session_views.diff = Some((path, diff));
    }

    /// Folds a numstat answer into stored figures: git's raw output
    /// plus the workspace line counts for the paths it omits.
    /// Anything but a readable numstat answer stores nothing, so
    /// the rows keep the card's figures and the view opens normally.
    fn answered_figures(
        &self,
        accepted: &CommandAccepted,
    ) -> Option<changed_files_view::NumstatAnswer> {
        let Some(contract::events::CommandResult::Shell {
            output, process, ..
        }) = accepted.result.as_ref()
        else {
            return None;
        };
        if process.signal.is_some() || process.timed_out {
            return None;
        }
        // Only a clean run counts: any other exit leaves the rows on the
        // card's figures with the view opening normally.
        if process.exit_code != Some(0) {
            return None;
        }
        let body = changed_files_view::numstat_body(output, process.exit_code);
        if !changed_files_view::numstat_fully_parsed(body) {
            return None;
        }
        let raw = body.to_owned();
        let parsed = changed_files_view::parse_numstat(&raw);
        let viewed = self.workspace();
        let omitted: Vec<&str> = self
            .panel_state
            .changes()
            .keys()
            .filter(|path| {
                changed_files_view::lookup(&parsed, path, self.workspace_root(), viewed.as_deref())
                    .is_none()
            })
            .map(String::as_str)
            .collect();
        let lines = match self.workspace_root() {
            Some(root) => changed_files_view::count_lines(root, &omitted),
            None => std::collections::BTreeMap::new(),
        };
        Some(changed_files_view::NumstatAnswer { raw, lines })
    }

    /// Folds a tracking answer into per-path classes: anything but a
    /// readable tracking answer stores nothing, so the rows keep the
    /// card's figures with no class applied.
    fn answered_tracking(
        &self,
        accepted: &CommandAccepted,
    ) -> Option<changed_files_view::Tracking> {
        let Some(contract::events::CommandResult::Shell {
            output, process, ..
        }) = accepted.result.as_ref()
        else {
            return None;
        };
        if process.signal.is_some() || process.timed_out {
            return None;
        }
        // Only a clean run counts, as with the numstat answer.
        if process.exit_code != Some(0) {
            return None;
        }
        let body = changed_files_view::numstat_body(output, process.exit_code);
        changed_files_view::parse_tracking(body)
    }

    /// The local launch workspace, when the terminal has one: the
    /// root the Changed files paths read against.
    pub(super) fn workspace_root(&self) -> Option<&std::path::Path> {
        match &self.home.launch.location {
            crate::LaunchLocation::Local { workspace, .. } => Some(workspace),
            crate::LaunchLocation::Remote { .. } => None,
        }
    }

    /// The roots the Changed files list shows paths against: the local
    /// launch workspace, else the viewed one on a remote terminal, like
    /// the figures lookup.
    fn changed_files_roots(&self) -> (Option<&std::path::Path>, Option<std::path::PathBuf>) {
        (self.workspace_root(), self.workspace())
    }

    /// A session rejection fills only the diff request that still owns its id.
    fn session_views_rejected(&mut self, rejected: &CommandRejected) {
        let Some(id) = rejected.command_id.as_ref() else {
            return;
        };
        self.session_views_refused(&id.0, &rejected.message);
    }

    /// A hub `command_rejected` for the current diff request shows its message.
    pub(in crate::app) fn session_views_refused(&mut self, id: &str, message: &str) {
        if self.session_views.figures_request.as_deref() == Some(id) {
            self.session_views.figures_request = None;
        }
        if self.session_views.tracking_request.as_deref() == Some(id) {
            self.session_views.tracking_request = None;
        }
        let Some((request, path)) = self.session_views.request.as_ref() else {
            return;
        };
        if request != id {
            return;
        }
        let path = path.clone();
        self.session_views.request = None;
        self.session_views.diff = Some((path, Diff::Failed(message.to_owned())));
    }

    /// Closes the view and empties its fold for the next attachment.
    pub(in crate::app) fn session_views_reset(&mut self) {
        self.session_views = SessionViews::default();
        // Leaving the session drops the rewind view's fold with it: the
        // next open pages the new session's chain from its tip.
        self.rewind = super::rewind::Rewind::default();
    }

    /// Opens the hooks view on the attached session and sends its `hooks`
    /// query. A late answer after another view replaces it folds nowhere,
    /// as does an answer to an older query after a newer one.
    pub(in crate::app) fn open_hooks(&mut self) -> Effect {
        self.session_views.hooks_request = None;
        self.session_views.hooks_rows = None;
        let Some(session) = self.session().cloned() else {
            return Effect::None;
        };
        if !self.connected() {
            return Effect::None;
        }
        let id = support::mint("c_");
        let line = super::session_line(&contract::CommandId(id.clone()), &session, Command::Hooks);
        self.outbox.wait(&id, super::Waiting::Hooks);
        self.session_views.hooks_request = Some(id);
        Effect::Send(vec![line])
    }

    /// Folds a `command_accepted` into the open hooks view when it answers
    /// the pending `hooks` query: a late answer, another view's answer, or
    /// another command's shape folds nowhere.
    pub(in crate::app) fn hooks_answered(&mut self, accepted: &CommandAccepted) {
        let Some(request) = self.session_views.hooks_request.as_ref() else {
            return;
        };
        if request != &accepted.command_id.0 {
            return;
        }
        let Some(contract::events::CommandResult::Hooks { hooks }) = accepted.result.as_ref()
        else {
            return;
        };
        self.session_views.hooks_request = None;
        self.session_views.hooks_rows = Some(hooks.clone());
    }

    /// A `command_rejected` for the pending `hooks` query drops the wait:
    /// the view keeps showing what it holds, if anything.
    pub(in crate::app) fn hooks_refused(&mut self, rejected: &CommandRejected) {
        let Some(id) = rejected.command_id.as_ref() else {
            return;
        };
        if self.session_views.hooks_request.as_deref() != Some(&id.0) {
            return;
        }
        self.session_views.hooks_request = None;
    }

    /// A hub `command_rejected` for the pending `hooks` query drops the
    /// wait before its tag settles: the view keeps showing what it holds,
    /// if anything, and a late session answer finds no entry.
    pub(in crate::app) fn hooks_hub_refused(&mut self, id: &str) {
        if self.session_views.hooks_request.as_deref() == Some(id) {
            self.session_views.hooks_request = None;
        }
    }

    /// Moves the open rewind view's list to `at`: the fold's selection.
    /// A closed or missing view moves nothing. The height is the view's
    /// own shown height, so a reseat below the window scrolls into view.
    pub(in crate::app) fn rewind_list_to(&mut self, at: usize, rows: usize) {
        let Some((_, height)) = self.session_view_list_metrics() else {
            return;
        };
        if let Some(Open::Rewind(list)) = self.session_views.open.as_mut() {
            list.select(at, rows, height);
        }
    }

    /// The open rewind view's list, to move with the cursor.
    pub(in crate::app) fn rewind_list_mut(&mut self) -> Option<&mut List> {
        match self.session_views.open.as_mut() {
            Some(Open::Rewind(list)) => Some(list),
            _ => None,
        }
    }

    /// Closes the view and drops any answer that arrives for its diff request.
    pub(in crate::app) fn close_session_view(&mut self) {
        self.session_views.open = None;
        self.session_views.request = None;
        self.session_views.diff = None;
        self.session_views.diff_list = List::default();
        self.session_views.hooks_request = None;
        self.session_views.hooks_rows = None;
        self.rewind = super::rewind::Rewind::default();
    }
}

/// The wall clock in milliseconds since the epoch, for the quota view's
/// reset times: the frame's injected wall time, zero before it is set.
fn epoch_ms(app: &App) -> u64 {
    app.motion().wall_ms().unwrap_or(0)
}

#[cfg(test)]
#[path = "session_views_tests.rs"]
mod tests;
