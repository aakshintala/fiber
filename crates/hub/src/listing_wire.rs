//! The default `sessions` result, written straight to bytes: no `Value`
//! tree stands between a listing's rows and the line that carries them.
//! serde_json writes an object's keys sorted, and a listing keeps those
//! bytes, so every struct here declares its fields in key order. Each
//! `From` takes its source apart field by field, so a new field does not
//! compile until it is placed.

use std::collections::BTreeMap;

use contract::events::{ContextFill, Git, SessionState, SessionStatus, Waiting, WaitingKind};
use contract::shapes::{Tokens, Usage};
use contract::{RequestId, SessionId};
use serde::ser::{Serialize, SerializeSeq, Serializer};

use crate::recent::{Left, RecentRow};

/// The rows of a default listing: the live sessions, then the exited.
pub(crate) struct Listing {
    pub(crate) live: Vec<(String, SessionStatus)>,
    pub(crate) exited: Vec<RecentRow>,
}

#[derive(serde::Serialize)]
struct Both<'a> {
    exited: Exited<'a>,
    live: Live<'a>,
}

impl Serialize for Listing {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Both {
            exited: Exited(&self.exited),
            live: Live(&self.live),
        }
        .serialize(serializer)
    }
}

struct Exited<'a>(&'a [RecentRow]);

impl Serialize for Exited<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut rows = serializer.serialize_seq(Some(self.0.len()))?;
        for row in self.0 {
            rows.serialize_element(&Row::from(row))?;
        }
        rows.end()
    }
}

struct Live<'a>(&'a [(String, SessionStatus)]);

impl Serialize for Live<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut entries = serializer.serialize_seq(Some(self.0.len()))?;
        for (session_id, status) in self.0 {
            entries.serialize_element(&Entry {
                session_id,
                status: Status::from(status),
            })?;
        }
        entries.end()
    }
}

#[derive(serde::Serialize)]
struct Entry<'a> {
    session_id: &'a str,
    status: Status<'a>,
}

#[derive(serde::Serialize)]
struct Row<'a> {
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    archived: bool,
    how: Left,
    name: &'a str,
    project: &'a str,
    session_id: &'a SessionId,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<Status<'a>>,
    ts: u64,
    workspace: &'a str,
}

impl<'a> From<&'a RecentRow> for Row<'a> {
    fn from(row: &'a RecentRow) -> Self {
        let RecentRow {
            session_id,
            ts,
            project,
            workspace,
            name,
            how,
            status,
            archived,
        } = row;
        Self {
            archived: *archived,
            how: *how,
            name,
            project,
            session_id,
            status: status.as_ref().map(Status::from),
            ts: *ts,
            workspace,
        }
    }
}

#[derive(serde::Serialize)]
struct Status<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_expires: Option<u64>,
    calls: u64,
    clients: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    closing: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<Context>,
    delegates: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    git: Option<Branch<'a>>,
    jobs: u32,
    model: &'a str,
    name: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    named: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent: Option<&'a SessionId>,
    project: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_path: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repeats: Option<u64>,
    since: u64,
    spend: Spend<'a>,
    started: u64,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<&'a str>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    supervised: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_output_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turns: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    waiting: Option<Pending<'a>>,
    workspace: &'a str,
}

impl<'a> From<&'a SessionStatus> for Status<'a> {
    fn from(status: &'a SessionStatus) -> Self {
        let SessionStatus {
            name,
            named,
            workspace,
            project,
            project_path,
            parent,
            supervised,
            model,
            thinking,
            state,
            closing,
            since,
            output_at,
            tool_output_at,
            started,
            calls,
            repeats,
            turns,
            step,
            git,
            context,
            cache_expires,
            spend,
            delegates,
            jobs,
            clients,
        } = status;
        let (state, tool, waiting) = match state {
            SessionState::Streaming => ("streaming", None, None),
            SessionState::Tool { tool } => ("tool", Some(tool.as_str()), None),
            SessionState::Retrying => ("retrying", None, None),
            SessionState::Waiting { waiting } => ("waiting", None, Some(Pending::from(waiting))),
            SessionState::Jobs => ("jobs", None, None),
            SessionState::Idle => ("idle", None, None),
        };
        Self {
            cache_expires: *cache_expires,
            calls: *calls,
            clients: *clients,
            closing: *closing,
            context: context.as_ref().map(Context::from),
            delegates: *delegates,
            git: git.as_ref().map(Branch::from),
            jobs: *jobs,
            model,
            name,
            named: *named,
            output_at: *output_at,
            parent: parent.as_ref(),
            project,
            project_path: project_path.as_deref(),
            repeats: *repeats,
            since: *since,
            spend: Spend::from(spend),
            started: *started,
            state,
            step: step.as_deref(),
            supervised: *supervised,
            thinking: thinking.as_deref(),
            tool,
            tool_output_at: *tool_output_at,
            turns: *turns,
            waiting,
            workspace,
        }
    }
}

#[derive(serde::Serialize)]
struct Context {
    tokens: u64,
    window: u64,
}

impl From<&ContextFill> for Context {
    fn from(context: &ContextFill) -> Self {
        let ContextFill { tokens, window } = *context;
        Self { tokens, window }
    }
}

#[derive(serde::Serialize)]
struct Branch<'a> {
    branch: Option<&'a str>,
}

impl<'a> From<&'a Git> for Branch<'a> {
    fn from(git: &'a Git) -> Self {
        let Git { branch } = git;
        Self {
            branch: branch.as_deref(),
        }
    }
}

#[derive(serde::Serialize)]
struct Pending<'a> {
    kind: WaitingKind,
    request_id: &'a RequestId,
    summary: &'a str,
}

impl<'a> From<&'a Waiting> for Pending<'a> {
    fn from(waiting: &'a Waiting) -> Self {
        let Waiting {
            request_id,
            kind,
            summary,
        } = waiting;
        Self {
            kind: *kind,
            request_id,
            summary,
        }
    }
}

#[derive(serde::Serialize)]
struct Spend<'a> {
    cost: Option<f64>,
    subscription_cost: f64,
    tokens: Counts<'a>,
}

impl<'a> From<&'a Usage> for Spend<'a> {
    fn from(usage: &'a Usage) -> Self {
        let Usage {
            tokens,
            cost,
            subscription_cost,
        } = usage;
        Self {
            cost: *cost,
            subscription_cost: *subscription_cost,
            tokens: Counts::from(tokens),
        }
    }
}

#[derive(serde::Serialize)]
struct Counts<'a> {
    cache_read: u64,
    cache_write: &'a BTreeMap<String, u64>,
    input: u64,
    output: u64,
}

impl<'a> From<&'a Tokens> for Counts<'a> {
    fn from(tokens: &'a Tokens) -> Self {
        let Tokens {
            input,
            cache_read,
            cache_write,
            output,
        } = tokens;
        Self {
            cache_read: *cache_read,
            cache_write,
            input: *input,
            output: *output,
        }
    }
}

#[cfg(test)]
#[path = "listing_wire_tests.rs"]
mod tests;
