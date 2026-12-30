//! Home's foot question: deleting or archiving a session through the
//! hub, and the stops, deletes and archives waiting for their answers.

use std::collections::HashMap;

use ratatui::layout::Rect;
use serde_json::{Map, Value, json};

use super::super::reconnect::UNANSWERED;
use super::super::{App, Effect, Kind, Sent, hub_line, session_line};
use super::{refusal, refusal_code};
use crate::home::{Spot, State, title};
use crate::import_report::parse_import;
use crate::input::Draft;
use crate::keys::Key;
use crate::mouse::TargetId;
use crate::view::max_question_scroll;
use contract::ErrorCode;
use contract::commands::SubscribeLevel;
use contract::commands::hub::{Delete, HubCommand};
use contract::commands::{CloseArgs, Command, ImportArgs};
use contract::events::CommandAccepted;
use contract::{CommandId, SessionId};

mod exit;

mod clear;

mod delete;

mod archive;
mod stop;

mod hooks_offer;

use archive::ArchiveCommand;
use delete::DeleteCommand;

/// A stop, delete, archive, keeper-stop or import waiting for its
/// answer: a refusal becomes the row's note and a notice, an accepted
/// delete or archive drops the row, an accepted import closes the
/// first-run offer, an accepted keeper-stop changes nothing.
pub(super) enum Ask {
    /// A `close` with `now` for a live row: stopping one session.
    Stop(SessionId),
    /// A `delete` for an exited row, carrying every session named by
    /// its question so an accepted cascade removes the same rows.
    Delete {
        id: SessionId,
        sessions: Vec<SessionId>,
    },
    /// An `archive` for an exited row that is not archived: archiving
    /// asks nothing first.
    Archive(SessionId),
    /// A `stop_keepers` for the close-all question's counted keepers: a
    /// hub command answered once, never resent, never on a session line.
    Keepers,
    /// An `import` from the first-run offer, carrying its source: a hub command answered
    /// once, never resent, never on a session line.
    Import { source: String },
}

/// The foot's question: deleting an exited session through the hub.
/// Delete is permanent, so the terminal asks first, naming the session
/// and everything `--cascade` would add.
pub(super) enum Prompt {
    /// Asking to delete `id`: without `expect` the plain question, with
    /// it the cascade question naming the sessions the delete removes.
    /// `scroll` shows later wrapped rows past the screen.
    Delete {
        id: SessionId,
        expect: Option<Vec<SessionId>>,
        scroll: usize,
    },
    /// Asking to quit while sessions work: Enter leaves them running,
    /// `c` closes them all now, Esc stays. It stores nothing: the
    /// question recomputes from the current rows on every frame.
    Quit,
    /// Asking to close every live top-level session: Enter closes them
    /// now, Esc cancels. It holds the sessions counted when the question
    /// opened, with the counts it drew: Enter closes those still live,
    /// and the overlay never live-updates.
    CloseAll {
        /// The live top-level sessions counted when the question opened,
        /// in list order with the attached one last.
        sessions: Vec<SessionId>,
        /// The counts drawn under the title: working, elsewhere, keepers.
        /// Sessions is `sessions.len()`; keepers is `keepers.len()`.
        counts: (usize, usize, usize),
        /// The keepers counted when the question opened, in id order:
        /// Enter stops each still present direct.
        keepers: Vec<SessionId>,
    },
    /// Asking to stop one live session: Enter sends it `close` with
    /// `now`, Esc cancels. It holds what the question drew when it
    /// opened, and the overlay never live-updates.
    Stop {
        id: SessionId,
        /// The session's name, or its id without one.
        name: String,
        /// Whether the session was working when the question opened.
        working: bool,
        /// Whether the session was open elsewhere when it opened.
        elsewhere: bool,
    },
    /// Asking to clear while the old session waits: Enter sends the
    /// staged `start`, and its `close` goes with `now` only then; Esc
    /// stays. It holds what the question drew when it opened.
    Clear {
        /// The session `/clear` clears from.
        id: SessionId,
        /// The session's name, or its id without one.
        name: String,
        /// What the old session waits on: "approval" or "question".
        waiting: String,
        /// Whether Enter staged the `start`: its `close` goes with
        /// `now`.
        now: bool,
    },
    /// Offering to install `hooks` after the hub refused a `start`
    /// for missing blocking hooks: Enter installs and retries the
    /// refused start, Esc cancels. It holds the refused start behind
    /// the offer until one of them settles it.
    HooksOffer(hooks_offer::State),
}

impl Prompt {
    /// The session the delete question asks about; none for quitting,
    /// stopping, or clearing, whose answers never clear a delete.
    fn id(&self) -> Option<&SessionId> {
        match self {
            Prompt::Delete { id, .. } => Some(id),
            Prompt::Quit | Prompt::CloseAll { .. } | Prompt::Stop { .. } => None,
            Prompt::Clear { .. } => None,
            Prompt::HooksOffer { .. } => None,
        }
    }
}

/// The foot's question, the stops and deletes waiting for their
/// answers, and the quit question's closes.
#[derive(Default)]
pub(super) struct Questions {
    /// The foot's question, while one is open: deleting a session.
    prompt: Option<Prompt>,
    /// The stops and deletes waiting for their answers, by command id.
    asks: HashMap<String, Ask>,
    /// The sessions `close` went out for from the quit question, with
    /// their close ids: a close never written keeps its resume line.
    closing: Vec<(SessionId, String)>,
    /// `/delete` for the session on screen: its discovery, question and
    /// confirmed stops, beside the asks they correlate. The module owns
    /// the field; the rest of the app goes through its methods.
    delete_command: DeleteCommand,
    /// `/archive` for the session on screen: its discovery and
    /// confirmed stops, beside the ask the one archive correlates. The
    /// module owns the field; the rest of the app goes through its
    /// methods.
    archive_command: ArchiveCommand,
}

impl Questions {
    /// The foot's question, while one is open.
    pub(super) fn prompt(&self) -> Option<&Prompt> {
        self.prompt.as_ref()
    }
}

impl App {
    /// The import offer's keys: `1` imports from Claude Code, `2`
    /// from Codex and Esc dismisses for the run. Ctrl+C passes through
    /// to quit, and any other character passes through to the box, which
    /// puts the offer away while it holds text; a focused row or chip
    /// gives up its focus first, so none takes it. Every other key is
    /// swallowed, Enter included.
    fn import_key(&mut self, key: &Key) -> Option<Effect> {
        match key {
            Key::Char('1') => Some(self.send_import("claude-code")),
            Key::Char('2') => Some(self.send_import("codex")),
            Key::Esc => {
                self.close_import_prompt();
                Some(Effect::None)
            }
            Key::Char(_) => {
                self.focus = None;
                None
            }
            Key::CtrlC => None,
            Key::Backspace
            | Key::Enter
            | Key::PageUp
            | Key::PageDown
            | Key::End
            | Key::Up
            | Key::Down
            | Key::AltA
            | Key::Tab
            | Key::BackTab
            | Key::F1
            | Key::CtrlO
            | Key::CtrlG
            | Key::CtrlR
            | Key::CtrlV
            | Key::CtrlL
            | Key::CtrlF
            | Key::AltUp
            | Key::AltDown
            | Key::ShiftUp
            | Key::ShiftDown
            | Key::AltX
            | Key::AltP
            | Key::AltR
            | Key::AltDigit(_) => Some(Effect::None),
        }
    }

    /// The delete question's keys, which it takes before any key below
    /// it: Enter deletes, Esc keeps the
    /// session, Up and Down scroll its wrapped rows past the screen,
    /// Ctrl+C passes through to quit, and anything else is swallowed.
    pub(in crate::app) fn question_key(&mut self, key: &Key) -> Option<Effect> {
        if self.import_offer_open() {
            return self.import_key(key);
        }
        match key {
            Key::Enter => Some(self.delete_question_enter()),
            Key::Esc => {
                self.close_prompt();
                Some(Effect::None)
            }
            Key::Up => {
                self.scroll_question(false);
                Some(Effect::None)
            }
            Key::Down => {
                self.scroll_question(true);
                Some(Effect::None)
            }
            Key::CtrlC => None,
            Key::Char(_)
            | Key::Backspace
            | Key::PageUp
            | Key::PageDown
            | Key::End
            | Key::AltA
            | Key::Tab
            | Key::BackTab
            | Key::F1
            | Key::CtrlO
            | Key::CtrlG
            | Key::CtrlR
            | Key::CtrlV
            | Key::CtrlL
            | Key::CtrlF
            | Key::AltUp
            | Key::AltDown
            | Key::ShiftUp
            | Key::ShiftDown
            | Key::AltX
            | Key::AltP
            | Key::AltR
            | Key::AltDigit(_) => Some(Effect::None),
        }
    }

    /// Settles every delete waiting after a dropped connection: a
    /// delete is a hub command and is not resent, so each one settles
    /// as unanswered, in id order, and the command's unanswered stops
    /// end in its stop uncertainty.
    pub(super) fn settle_deletes(&mut self) {
        self.delete_command_disconnected();
        self.archive_command_disconnected();
        let home = &self.home;
        let mut deletes: Vec<String> = home
            .questions
            .asks
            .iter()
            .filter(|(_, ask)| matches!(ask, Ask::Delete { .. }))
            .map(|(id, _)| id.clone())
            .collect();
        deletes.sort();
        let payload =
            Map::from_iter([("message".to_owned(), Value::String(UNANSWERED.to_owned()))]);
        for id in deletes {
            if let Some(ask) = self.take_ask(&id) {
                self.answer_ask(ask, false, &payload);
            }
        }
    }

    /// A row's ✕: `close` with `now` for a live session, stopping it,
    /// with a `summary` subscribe first when this connection holds
    /// nothing for it; one `archive` line for an exited row, asking
    /// nothing. An archived row has no ✕, so a Stop click there sends
    /// nothing. With the link down nothing goes out. A refusal of the
    /// close becomes the row's note and a notice.
    pub(super) fn stop_or_ask(&mut self, key: u64) -> Effect {
        if !self.on_home() || !self.outbox.is_up() {
            return Effect::None;
        }
        let row = self.home.sessions.by_key(key).cloned();
        let Some(row) = row else {
            return Effect::None;
        };
        if row.state == State::Unreadable {
            let text = format!("{}.", self.unreadable_reason());
            self.notices.push(ErrorCode::SessionHeld, text);
            return Effect::None;
        }
        if row.left.is_some() {
            if self.home.sessions.is_archived(&row.id) {
                return Effect::None;
            }
            return self.send_archive(row.id);
        }
        let session = row.id.clone();
        let mut lines = Vec::new();
        if self.subscribed_level(&session).is_none() {
            lines.push(self.subscribe(&session, SubscribeLevel::Summary));
        }
        let id = support::mint("c_");
        lines.push(session_line(
            &contract::CommandId(id.clone()),
            &session,
            Command::Close(CloseArgs { now: true }),
        ));
        self.home
            .questions
            .asks
            .insert(id.clone(), Ask::Stop(session));
        self.outbox.wait(&id, super::super::Waiting::Stop);
        Effect::Send(lines)
    }

    /// Starts the Hub-validated cascade preview for the exited row with
    /// `key`. Its first question opens only after the exact answer arrives.
    fn ask_delete(&mut self, key: u64) -> Effect {
        let Some(row) = self.home.sessions.by_key(key).cloned() else {
            return Effect::None;
        };
        self.delete_home_row(row.id.clone(), title(&row))
    }

    /// Closes the foot's question, keeping the session. Esc on the
    /// command's question cancels the command with it.
    fn close_prompt(&mut self) {
        if self.command_owns_prompt() {
            self.delete_command_cancel();
        }
        self.home.questions.prompt = None;
    }

    /// Closes the delete question, keeping the session: a
    /// `Prompt::Delete` only. The quit question and no prompt stay as
    /// they are. The ✕ on the command's question cancels the command
    /// with it.
    pub(super) fn close_delete_prompt(&mut self) {
        if self.command_owns_prompt() {
            self.delete_command_cancel();
        }
        if matches!(self.home.questions.prompt, Some(Prompt::Delete { .. })) {
            self.home.questions.prompt = None;
        }
    }

    /// Whether the unseen import offer owns Home: it stays out of the
    /// question slot until Home has an empty box and no other prompt.
    pub(crate) fn import_offer_open(&self) -> bool {
        self.on_home()
            && self.home.import_offer
            && self.home.questions.prompt.is_none()
            && self.input().is_empty()
    }

    /// Closes the import offer for this run, by Esc or by its accepted
    /// answer. The offer is not stored in the question slot, so closing
    /// another prompt cannot dismiss it.
    pub(super) fn close_import_prompt(&mut self) {
        self.home.import_offer = false;
    }

    /// Scrolls the delete question one row: Up toward its first rows,
    /// Down toward its later ones, clamped to the wrapped rows past the
    /// screen. Scrolling a short question changes nothing drawn, and
    /// Down past the end holds, so one Up steps back one row.
    fn scroll_question(&mut self, down: bool) {
        let max = self
            .home_screen()
            .map(|screen| {
                max_question_scroll(
                    self,
                    &screen,
                    Rect::new(0, 0, self.screen.width(), self.screen.height()),
                )
            })
            .unwrap_or(0);
        if let Some(Prompt::Delete { scroll, .. }) = self.home.questions.prompt.as_mut() {
            let clamped = (*scroll).min(max);
            *scroll = if down {
                clamped.saturating_add(1).min(max)
            } else {
                clamped.saturating_sub(1)
            };
        }
    }

    /// Delete through `home_edit`, on a focused row: the delete
    /// question when it exited, archived rows included, since an
    /// archived row has no ✕ and deleting is its only removal. On a
    /// focused live or unreadable row it does nothing, and on any
    /// other focused stop it is swallowed; with the box focused the
    /// draft keeps the key.
    pub(super) fn delete_key(&mut self) -> Option<Effect> {
        let key = match self.focus {
            None => return None,
            Some(TargetId::Home(Spot::Entry(key) | Spot::Stop(key))) => key,
            Some(_) => return Some(Effect::None),
        };
        if self
            .home
            .sessions
            .by_key(key)
            .is_some_and(|row| row.state == State::Unreadable)
        {
            return Some(Effect::None);
        }
        if self
            .home
            .sessions
            .by_key(key)
            .is_some_and(|row| row.left.is_some())
        {
            return Some(self.ask_delete(key));
        }
        Some(Effect::None)
    }

    /// Sends one `archive` hub line for the exited row `id`, asking
    /// nothing. The answer settles as `Ask::Archive`, beside the
    /// delete asks. The wait tag routes the answer to the same
    /// take-ask fold as a delete, which dispatches on the ask.
    fn send_archive(&mut self, id: SessionId) -> Effect {
        let (command, line) = archive_line(&id);
        self.home
            .questions
            .asks
            .insert(command.clone(), Ask::Archive(id));
        self.outbox.wait(&command, super::super::Waiting::Archive);
        Effect::Send(vec![line])
    }

    /// Backspace on a focused row: one `archive` hub line for an
    /// exited row that is not archived, asking nothing, since opening
    /// it undoes the archive. Backspace on a live, unreadable or
    /// archived row does nothing, and on any other focused stop it is
    /// swallowed; with the box focused the draft keeps the key. With
    /// the link down nothing goes out.
    pub(super) fn archive_key(&mut self) -> Option<Effect> {
        let key = match self.focus {
            None => return None,
            Some(TargetId::Home(Spot::Entry(key) | Spot::Stop(key))) => key,
            Some(_) => return Some(Effect::None),
        };
        if !self.outbox.is_up() {
            return Some(Effect::None);
        }
        let row = self.home.sessions.by_key(key).cloned();
        let Some(row) = row else {
            return Some(Effect::None);
        };
        if row.left.is_none() || row.state == State::Unreadable {
            return Some(Effect::None);
        }
        if self.home.sessions.is_archived(&row.id) {
            return Some(Effect::None);
        }
        self.note_removing(std::slice::from_ref(&row.id));
        Some(self.send_archive(row.id))
    }

    /// Enter in the delete question: `delete` for its session, cascading
    /// with the confirmed set from the cascade question. With the link
    /// down nothing goes out and the question stays.
    fn send_delete(&mut self) -> Effect {
        let ask = match &self.home.questions.prompt {
            Some(Prompt::Delete { id, expect, .. }) => Some((id.clone(), expect.clone())),
            Some(
                Prompt::Quit
                | Prompt::CloseAll { .. }
                | Prompt::Stop { .. }
                | Prompt::Clear { .. }
                | Prompt::HooksOffer { .. },
            )
            | None => None,
        };
        let Some((id, expect)) = ask else {
            return Effect::None;
        };
        if !self.outbox.is_up() {
            return Effect::None;
        }
        // The question stays up until the hub answers. Confirmation is
        // one-shot even after the discovery continuation has finished.
        if self
            .home
            .questions
            .asks
            .values()
            .any(|ask| matches!(ask, Ask::Delete { id: pending, .. } if pending == &id))
        {
            return Effect::None;
        }
        let sent = delete_line(&id, expect.as_deref());
        let sessions = expect.clone().unwrap_or_else(|| vec![id.clone()]);
        self.note_removing(&sessions);
        self.home
            .questions
            .asks
            .insert(sent.id.0.clone(), Ask::Delete { id, sessions });
        self.outbox.wait(&sent.id.0, super::super::Waiting::Delete);
        Effect::SendTracked(vec![sent])
    }

    /// `1` or `2` in the import offer: the hub `import` for `source`,
    /// answered once and never resent, like the offer. With the link
    /// down the line waits in the outbox and goes out with the
    /// hello pass, so the offer stays until its answer.
    fn send_import(&mut self, source: &str) -> Effect {
        // An early press is held until the hub connects, like `start`:
        // the offer shows on the first frame, before the link is up,
        // and a swallowed press would read as a dead key. The held
        // line goes out with the hello pass, and the answer folds as
        // usual; a rejection returns an empty draft, keeping the box.
        let id = CommandId(support::mint("c_"));
        let sent = Sent {
            line: hub_line(
                &id,
                HubCommand::Import(ImportArgs {
                    source: parse_import(source).flatten(),
                }),
            ),
            id: id.clone(),
        };
        self.home.questions.asks.insert(
            sent.id.0.clone(),
            Ask::Import {
                source: source.to_owned(),
            },
        );
        self.outbox
            .wait(&sent.id.0, super::super::Waiting::OfferImport);
        match self.outbox.send(
            sent.id.0.clone(),
            Kind::Command,
            Draft::default(),
            sent.line.clone(),
        ) {
            Some(_) => Effect::SendTracked(vec![sent]),
            None => Effect::None,
        }
    }

    /// Resolves the first-run import offer once from startup: pending
    /// marks it available, but another view or prompt may own the
    /// question slot until Home can show it.
    pub(crate) fn set_import_offer(&mut self, pending: bool) {
        self.home.import_offer = pending;
    }

    /// Resolves a remote home's offer from the hub machine's home, on
    /// the first outgoing pass once the link is up: the startup
    /// resolve cannot reach past it, so the offer waits for the hub.
    /// A refused or unreadable answer is one notice and the offer
    /// stays down; the read never re-runs, so a receipt landing
    /// mid-run neither retracts a shown offer nor re-fires a
    /// dismissed one.
    pub(super) fn resolve_import_offer(&mut self) {
        if !self.home.import_owed {
            return;
        }
        let pending = match self.remote() {
            Some(remote) => match remote.import_pending_hub() {
                Ok(pending) => Some(pending),
                Err(error) => {
                    self.home.import_owed = false;
                    self.push_notice(error.code.clone(), error.message);
                    return;
                }
            },
            None => None,
        };
        self.home.import_owed = false;
        if let Some(pending) = pending {
            self.set_import_offer(pending);
        }
    }

    /// Folds the offer's hub `import` answer: an acceptance opens the
    /// import report and closes the offer, a rejection takes the ask
    /// and falls through to the existing refused path with the offer
    /// open. A malformed acceptance takes the ask and refuses the same
    /// way, with the offer open, as does an acceptance without the
    /// import's report (a null, missing or foreign `result`). `None`
    /// when `id` is no offer import.
    pub(super) fn import_answer(
        &mut self,
        id: &str,
        accepted: bool,
        payload: &Map<String, Value>,
    ) -> Option<Vec<String>> {
        if !matches!(self.home.questions.asks.get(id), Some(Ask::Import { .. })) {
            return None;
        }
        let source = match self.take_ask(id) {
            Some(Ask::Import { source }) => source,
            _ => return None,
        };
        if !accepted {
            // The hub refused the offer's import: the feed and recent
            // rows' notice, with the offer staying open for a retry.
            let code = refusal_code(payload);
            self.notices.push(code, refusal(payload));
            return Some(Vec::new());
        }
        let Ok(accepted) =
            serde_json::from_value::<CommandAccepted>(Value::Object(payload.clone()))
        else {
            // The hub answered what the terminal cannot read as a
            // command answer: the refused path with the offer open.
            let code = refusal_code(payload);
            self.notices.push(code, refusal(payload));
            return Some(Vec::new());
        };
        if !self.import_answered(Some(source), &accepted) {
            // The hub accepted without the import's report: the
            // refused path with the offer open, as for an
            // unparseable payload.
            let code = refusal_code(payload);
            self.notices.push(code, refusal(payload));
            return Some(Vec::new());
        }
        self.close_import_prompt();
        Some(Vec::new())
    }

    /// Takes the stop or delete waiting on command `id`, if any. A
    /// taken ask's answer settles its kept line, which no fold path
    /// pops a pending entry for; any other command's entry stays for
    /// its own answer.
    pub(super) fn take_ask(&mut self, id: &str) -> Option<Ask> {
        let ask = self.home.questions.asks.remove(id);
        if ask.is_some() {
            self.outbox.settled(id);
            self.outbox.answered(id);
        }
        ask
    }

    /// A refusal shows on the row, in place of its detail.
    fn note(&mut self, id: &SessionId, note: String) {
        self.home.sessions.note(id, note);
    }

    /// Removes every confirmed session after an accepted row delete, or
    /// one row after an accepted archive, then refetches the target's
    /// project page. The target's project must be read before removal.
    /// The refill cruises the fold: each id rides paired, so a failed
    /// write settles by the carried id.
    fn accept_row_removal(&mut self, id: &SessionId, sessions: &[SessionId]) -> Vec<String> {
        self.clear_prompt(id);
        let project = self.home.sessions.row(id).map(|row| row.project.clone());
        for session in sessions {
            self.home.sessions.remove(session);
        }
        self.ask_recent_first(project.as_deref())
            .into_iter()
            .map(|sent| {
                self.outbox.note_hub_sent(&sent.id, &sent.line);
                sent.line
            })
            .collect()
    }

    /// Forgets the removal of the rows a refused request named, keeping
    /// any that another request still waiting for its answer names.
    fn forget_removing(&mut self, refused: &[SessionId]) {
        for session in refused {
            let pending = self.home.questions.asks.values().any(|ask| match ask {
                Ask::Archive(id) => id == session,
                Ask::Delete { sessions, .. } => sessions.contains(session),
                Ask::Import { .. } | Ask::Keepers | Ask::Stop(_) => false,
            });
            if let (false, Some(row)) = (pending, self.home.sessions.row(session)) {
                self.home.removing.remove(&row.key);
            }
        }
    }

    /// Answers a stop or delete. An accepted row delete removes its
    /// confirmed set; a refusal stays on the row and in a notice without
    /// retrying. An accepted archive drops only its row.
    pub(super) fn answer_ask(
        &mut self,
        ask: Ask,
        accepted: bool,
        payload: &serde_json::Map<String, Value>,
    ) -> Vec<String> {
        match ask {
            // The hub answers an import, never a session line: the
            // hub fold takes the ask there, so nothing lands here.
            Ask::Import { .. } => Vec::new(),
            // A keeper-stop refusal names its sessions and keepers in
            // the hub's message, beside the stop refusal above: the
            // open ones stay, and the terminal stays open with them.
            Ask::Keepers => {
                if !accepted {
                    let code = refusal_code(payload);
                    let message = refusal(payload);
                    self.notices.push(code, message);
                }
                Vec::new()
            }
            Ask::Stop(session) => {
                if !accepted {
                    let code = refusal_code(payload);
                    let message = refusal(payload);
                    self.note(&session, message.clone());
                    self.notices.push(code, message);
                }
                Vec::new()
            }
            Ask::Archive(id) => {
                if accepted {
                    return self.accept_row_removal(&id, std::slice::from_ref(&id));
                }
                self.forget_removing(std::slice::from_ref(&id));
                let (code, message) = refusal_parts(payload);
                self.note(&id, message.clone());
                self.notices.push(code, message);
                self.clear_prompt(&id);
                Vec::new()
            }
            Ask::Delete { id, sessions } => {
                if accepted {
                    return self.accept_row_removal(&id, &sessions);
                }
                self.forget_removing(&sessions);
                let (code, message) = refusal_parts(payload);
                let message = if code == ErrorCode::StaleRequest
                    && !message.ends_with("Nothing was deleted.")
                {
                    format!("{message} Nothing was deleted.")
                } else {
                    message
                };
                self.note(&id, message.clone());
                self.notices.push(code, message);
                if !self.command_owns_prompt() {
                    self.clear_prompt(&id);
                }
                Vec::new()
            }
        }
    }

    /// Closes the foot's question when it asks about `id`: an answer for
    /// an older question leaves a newer one open.
    fn clear_prompt(&mut self, id: &SessionId) {
        let clears = self
            .home
            .questions
            .prompt
            .as_ref()
            .is_some_and(|prompt| prompt.id() == Some(id));
        if clears && self.command_owns_prompt() {
            self.delete_command_cancel();
        }
        if clears {
            self.home.questions.prompt = None;
        }
    }
}

/// Builds the row archive command line and its correlation id.
fn archive_line(id: &SessionId) -> (String, String) {
    let command = support::mint("c_");
    let line = json!({"id": command, "command": "archive", "args": {"session": id.0}}).to_string();
    (command, line)
}

/// Builds the existing delete command line with its command id
/// carried alongside, and the correlation id the answer settles.
fn delete_line(id: &SessionId, expect: Option<&[SessionId]>) -> Sent {
    let command = CommandId(support::mint("c_"));
    let delete = match expect {
        None => Delete {
            session: id.clone(),
            cascade: None,
            expect: None,
            dry_run: None,
        },
        Some(expect) => Delete {
            session: id.clone(),
            cascade: Some(true),
            expect: Some(expect.to_vec()),
            dry_run: None,
        },
    };
    Sent {
        line: hub_line(&command, HubCommand::Delete(delete)),
        id: command,
    }
}

/// A refusal's code and message.
fn refusal_parts(payload: &serde_json::Map<String, Value>) -> (ErrorCode, String) {
    let code = payload
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    (ErrorCode::from_name(code), refusal(payload))
}
