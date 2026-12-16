//! Quota query state for one terminal attachment (`docs/tui.md`, "The panel").

use std::time::{Duration, Instant};

use contract::{CommandId, Envelope};

use super::super::{App, Effect, session_line};
use crate::view::panel::{Card, cards};
use contract::commands::{Command, QuotaArgs};
use contract::events::{CommandAccepted, CommandRejected, CommandResult, QuotaInfo};

/// The cache age in `docs/tools.md`, "Fetching".
const FRESH_FOR: Duration = Duration::from_secs(5 * 60);

/// One attachment's query: never put in the conversation's pending commands.
#[derive(Debug, Default)]
enum Ask {
    Due,
    #[default]
    Idle,
    /// The panel's own fetch-less query.
    Asked(CommandId),
    /// The quota view's `fetch: true` query.
    Fetching(CommandId),
    /// One more view open arrived while the current fetch was in flight.
    FetchingQueued(CommandId),
    Refused,
}

#[derive(Debug, Default)]
pub(crate) struct Query {
    ask: Ask,
    answered: Option<Instant>,
    /// The last answer's provider credential labels, in wire order.
    pub(crate) rows: Vec<QuotaInfo>,
    /// The session's percent-used threshold, from the same answer.
    pub(crate) notice_at: f64,
}

impl Query {
    pub(super) fn attached(&mut self) {
        *self = Self {
            ask: Ask::Due,
            ..Self::default()
        };
    }

    /// A refusal ends the flight but leaves the cached rows drawn: the
    /// view keeps showing its last answer under a rejected refetch.
    pub(super) fn refuse(&mut self, id: &str) {
        if matches!(
            &self.ask,
            Ask::Asked(asked) | Ask::Fetching(asked) | Ask::FetchingQueued(asked)
                if asked.0 == id
        ) {
            self.ask = Ask::Refused;
        }
    }

    /// A `closing` answer is no answer: the flight ends and the next
    /// trigger asks again, with nothing sent now.
    pub(super) fn unanswered(&mut self, id: &str) {
        if matches!(
            &self.ask,
            Ask::Asked(asked) | Ask::Fetching(asked) | Ask::FetchingQueued(asked)
                if asked.0 == id
        ) {
            self.ask = Ask::Idle;
        }
    }

    /// Whether a query is in flight: the quota view shows `fetching`
    /// over the cached answer until its answer lands.
    pub(crate) fn fetching(&self) -> bool {
        matches!(
            self.ask,
            Ask::Asked(_) | Ask::Fetching(_) | Ask::FetchingQueued(_)
        )
    }
}

impl App {
    /// Sends on focus regardless of the last answer's age.
    pub(crate) fn quota_focus(&mut self) -> Option<String> {
        self.quota_query()
    }

    /// Sends on a keypress once the last answer is at least five minutes old.
    pub(crate) fn quota_keypress(&mut self) -> Option<String> {
        let stale = self
            .panel_state
            .quota
            .answered
            .zip(self.motion().now_instant())
            .is_some_and(|(answered, now)| now.saturating_duration_since(answered) >= FRESH_FOR);
        if stale { self.quota_query() } else { None }
    }

    pub(super) fn panel_quota(&mut self, envelope: &Envelope, ended: bool) -> Option<String> {
        match envelope.kind().section() {
            contract::events::Section::ProcessBoundary(_) => {}
            contract::events::Section::SessionAndTurn(_) => {}
            contract::events::Section::Actions(_) => {}
            contract::events::Section::Approval(_) => {}
            contract::events::Section::Interactions(_) => {}
            contract::events::Section::RepositoryCode(_) => {}
            contract::events::Section::UsageAndNotices(_) => {}
            contract::events::Section::Preamble(_) => {}
            contract::events::Section::OpeningMessage(_) => {}
            contract::events::Section::Compaction(_) => {}
            contract::events::Section::McpServers(_) => {}
            contract::events::Section::Extensions(_) => {}
            contract::events::Section::Jobs(_) => {}
            contract::events::Section::CommandAcknowledgements(kind) => match kind {
                contract::events::CommandAcknowledgement::CommandAccepted => {
                    if let Some(accepted) = super::super::read!(envelope, CommandAccepted) {
                        let mut refetch = false;
                        // Every quota answer folds into the card, whatever
                        // asked for it: the view's fetch redraws the panel
                        // card too. Only the matching command id clears the
                        // flight.
                        if let Some(CommandResult::Quota { quota, notice_at }) = accepted.result {
                            self.panel_state.quota.rows = quota;
                            self.panel_state.quota.notice_at = notice_at;
                        }
                        if matches!(
                            &self.panel_state.quota.ask,
                            Ask::Asked(id) | Ask::Fetching(id) | Ask::FetchingQueued(id)
                                if *id == accepted.command_id
                        ) {
                            refetch = matches!(
                                &self.panel_state.quota.ask,
                                Ask::FetchingQueued(id) if *id == accepted.command_id
                            );
                            self.panel_state.quota.ask = Ask::Idle;
                            self.panel_state.quota.answered = self.motion().now_instant();
                        }
                        if refetch {
                            return self.quota_fetch();
                        }
                    }
                }
                contract::events::CommandAcknowledgement::CommandRejected => {
                    if let Some(rejected) = super::super::read!(envelope, CommandRejected)
                        && let Some(id) = rejected.command_id
                    {
                        if rejected.code == contract::ErrorCode::Closing {
                            self.panel_state.quota.unanswered(&id.0);
                            return None;
                        }
                        let refetch = matches!(
                            &self.panel_state.quota.ask,
                            Ask::FetchingQueued(asked) if asked.0 == id.0
                        );
                        self.panel_state.quota.refuse(&id.0);
                        if refetch {
                            return self.quota_fetch();
                        }
                    }
                }
            },
            contract::events::Section::Unknown => {}
        }
        if matches!(self.panel_state.quota.ask, Ask::Due) || ended {
            self.quota_query()
        } else {
            None
        }
    }

    fn quota_query(&mut self) -> Option<String> {
        if !cards(self.panel_cards(), &[]).contains(&Card::Quota) {
            return None;
        }
        if !self.outbox.is_up() {
            return None;
        }
        if self.attached_row().is_some_and(|row| row.left.is_some()) {
            return None;
        }
        let query = &self.panel_state.quota;
        if matches!(
            query.ask,
            Ask::Asked(_) | Ask::Fetching(_) | Ask::FetchingQueued(_) | Ask::Refused
        ) {
            return None;
        }
        let session = self.session()?.clone();
        let id = CommandId(support::mint("c_"));
        let line = session_line(&id, &session, Command::Quota(QuotaArgs { fetch: false }));
        self.outbox.wait(&id.0, super::super::Waiting::Quota);
        self.panel_state.quota.ask = Ask::Asked(id);
        Some(line)
    }

    /// Opens the quota view and fetches every label's quota: the view
    /// draws the cached answer at once and redraws on the fetch's answer,
    /// which also updates the panel card. The draft is left for panel
    /// and status-line clicks; a slash command clears it before calling
    /// this method.
    pub(crate) fn quota_view(&mut self) -> Effect {
        self.open_session_view(super::super::SessionView::Quota);
        match self.quota_fetch() {
            Some(line) => Effect::Send(vec![line]),
            None => Effect::None,
        }
    }

    /// Sends one `quota` with `fetch: true`, unless a fetch is already in
    /// flight: a later open queues one fresh fetch after that answer, since
    /// the provider may join concurrent fetches. A panel fetch-less query in
    /// flight is replaced by the view fetch. An explicit open retries after
    /// a refusal. Never put in the conversation's pending commands: the
    /// answer folds into the panel card's rows by its id.
    fn quota_fetch(&mut self) -> Option<String> {
        if !self.outbox.is_up() {
            return None;
        }
        if self.attached_row().is_some_and(|row| row.left.is_some()) {
            return None;
        }
        let query = &mut self.panel_state.quota;
        if let Ask::Fetching(id) = &query.ask {
            query.ask = Ask::FetchingQueued(id.clone());
            return None;
        }
        if matches!(query.ask, Ask::FetchingQueued(_)) {
            return None;
        }
        let session = self.session()?.clone();
        let id = CommandId(support::mint("c_"));
        let line = session_line(&id, &session, Command::Quota(QuotaArgs { fetch: true }));
        self.outbox.wait(&id.0, super::super::Waiting::Quota);
        self.panel_state.quota.ask = Ask::Fetching(id);
        Some(line)
    }
}

#[cfg(test)]
#[path = "quota_tests.rs"]
mod tests;
