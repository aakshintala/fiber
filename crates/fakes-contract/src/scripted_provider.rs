//! A provider plugged straight into the provider seam (`contract::provider`),
//! with no protocol and no socket: each call streams a scripted reply and
//! records the request it was given. The loop's tests and its `turn` jig run
//! against it (`docs/testing.md`, "Levels", "Across crates").

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use support::lock;

use contract::events::{TextCompleted, ToolCallRequested};
use contract::provider::{
    CallError, CallUsage, Delta, Finish, InputSize, ModelCall, ModelRequest, Provider, Reply,
    ReplyAction, ToolChoiceSupport, ToolDefinition,
};
use contract::shapes::{Failure, Tokens};
use contract::{ErrorCode, GenerationId, ThinkingLevel};
use serde_json::{Map, Value};

/// One scripted model call: the fragments it streams, then how it ends.
#[derive(Debug, Clone, PartialEq)]
pub struct Scripted {
    /// Streamed in order before the call ends.
    pub deltas: Vec<Delta>,
    /// The reply, or the failure.
    pub end: Result<Reply, CallError>,
}

impl Scripted {
    /// A reply of `text` alone, streamed in two fragments.
    pub fn text(text: &str) -> Self {
        let middle = text.char_indices().nth(text.chars().count() / 2);
        let (head, tail) = text.split_at(middle.map_or(text.len(), |(i, _)| i));
        Self {
            deltas: [head, tail]
                .into_iter()
                .filter(|part| !part.is_empty())
                .map(|part| Delta::Text(contract::events::TextDelta { text: part.into() }))
                .collect(),
            end: Ok(reply(text)),
        }
    }

    /// A reply that is one call to the tool `name` with `arguments`, no text,
    /// with the counts `text` reports.
    pub fn tool_call(name: &str, arguments: Value) -> Self {
        let mut end = reply("");
        end.actions.push(ReplyAction::ToolCall(ToolCallRequested {
            name: name.into(),
            arguments,
            provider_id: None,
            repair: None,
            ran_by: None,
            provider_item: None,
        }));
        Self {
            deltas: Vec::new(),
            end: Ok(end),
        }
    }

    /// A call that fails with `failure` before any generation, having sent
    /// 1000 input bytes, as `reply` does.
    pub fn failed(failure: Failure) -> Self {
        Self {
            deltas: Vec::new(),
            end: Err(CallError::Failed {
                failure,
                should_retry: None,
                usage: Box::new(unnamed()),
            }),
        }
    }

    /// A call that fails with `failure` after reporting `usage`.
    pub fn failed_after(failure: Failure, usage: CallUsage) -> Self {
        Self {
            deltas: Vec::new(),
            end: Err(CallError::Failed {
                failure,
                should_retry: None,
                usage: Box::new(usage),
            }),
        }
    }

    /// A call cancelled after reporting `usage`.
    pub fn cancelled_after(usage: CallUsage) -> Self {
        Self {
            deltas: Vec::new(),
            end: Err(CallError::Cancelled {
                usage: Box::new(usage),
            }),
        }
    }
}

/// A completed reply of one text part, or none when `text` is `""`,
/// generation `gen_1`, 10 input and 3 output tokens, and 1000 input bytes.
pub fn reply(text: &str) -> Reply {
    Reply {
        actions: if text.is_empty() {
            Vec::new()
        } else {
            vec![ReplyAction::Text(TextCompleted {
                text: text.into(),
                provider_item: None,
            })]
        },
        finish: Finish::Completed,
        generation_id: Some(GenerationId("gen_1".into())),
        tokens: tokens(),
        web_searches: None,
        cost: None,
        input_size: input_size(),
    }
}

/// The counts every scripted answer reports: 10 input and 3 output tokens.
fn tokens() -> Tokens {
    Tokens {
        input: 10,
        cache_read: 0,
        cache_write: Default::default(),
        output: 3,
    }
}

/// The input size every scripted answer reports: 1000 input bytes, no media.
fn input_size() -> InputSize {
    InputSize {
        bytes: 1000,
        media: false,
    }
}

/// A call's generation and what it reported: 10 input and 3 output tokens
/// with 1000 input bytes, as `reply` uses.
pub fn call_usage(generation: &str) -> CallUsage {
    CallUsage {
        generation_id: Some(GenerationId(generation.into())),
        tokens: tokens(),
        web_searches: None,
        input_size: input_size(),
    }
}

/// What a call the provider never named had seen: 10 input and 3 output
/// tokens with 1000 input bytes, the counts `call_usage` uses.
pub fn unnamed_usage() -> CallUsage {
    CallUsage {
        generation_id: None,
        ..call_usage("")
    }
}

/// A call that ended before any stream: no generation, no tokens, and 1000
/// input bytes, as `reply` sends.
fn unnamed() -> CallUsage {
    CallUsage::unnamed(input_size())
}

/// Each tool as its own definition serialised to a JSON object, in name
/// order: what the scripted fakes put in a request for that tool.
pub fn wire_tools(tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
    let mut sorted: Vec<&ToolDefinition> = tools.iter().collect();
    sorted.sort_by(|a, b| a.name.cmp(&b.name));
    sorted
        .into_iter()
        .filter_map(|tool| serde_json::to_value(tool).ok()?.as_object().cloned())
        .collect()
}

/// A position in one `ScriptedProvider` request log. Its private count
/// prevents callers from manufacturing a request baseline from a length.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestMark {
    count: usize,
}

/// Answers each call with the next scripted one, in order. A call past the
/// end of the script fails with code `script_exhausted`.
#[derive(Debug, Default)]
pub struct ScriptedProvider {
    script: Mutex<VecDeque<Scripted>>,
    requests: Mutex<Vec<ModelRequest>>,
    calls: AtomicUsize,
    before: Mutex<Option<BeforeHook>>,
    after: Mutex<Option<AfterHook>>,
    answer_mode: Option<AnswerMode>,
    tool_choice_support: Option<fn(Option<ThinkingLevel>) -> ToolChoiceSupport>,
}

/// A reusable answer mode for requests whose tools are determined at call time.
#[derive(Debug)]
enum AnswerMode {
    CallFirstOfferedTool { arguments: Value, text: String },
}

/// What a before-call hook runs: it sees the request, then the script
/// still answers the call.
type BeforeFire = dyn Fn(&ModelRequest) + Send + Sync;

/// What an after-reply hook runs: it sees the call's end, then the call
/// still returns that end.
type AfterFire = dyn Fn(&Result<Reply, CallError>) + Send + Sync;

/// A hook that observes a call without replacing it, firing on every call
/// or on one 1-based call.
struct Hook<F: ?Sized> {
    at: Option<usize>,
    fire: Arc<F>,
}

impl<F: ?Sized> Clone for Hook<F> {
    fn clone(&self) -> Self {
        Self {
            at: self.at,
            fire: Arc::clone(&self.fire),
        }
    }
}

impl<F: ?Sized> fmt::Debug for Hook<F> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hook").field("at", &self.at).finish()
    }
}

/// A hook that sees the request: the script still answers the call.
type BeforeHook = Hook<BeforeFire>;

/// A hook that sees the call's end: the call still returns that end.
type AfterHook = Hook<AfterFire>;

impl ScriptedProvider {
    /// A provider that answers with `script`, one entry per call.
    pub fn new(script: impl IntoIterator<Item = Scripted>) -> Self {
        Self {
            script: Mutex::new(script.into_iter().collect()),
            requests: Mutex::default(),
            calls: AtomicUsize::new(0),
            before: Mutex::default(),
            after: Mutex::default(),
            answer_mode: None,
            tool_choice_support: None,
        }
    }

    /// Calls the first tool offered on each request, or answers with `text`
    /// when the request offers no tools.
    pub fn calling_offered_tool(arguments: Value, text: &str) -> Self {
        let mut provider = Self::new([]);
        provider.answer_mode = Some(AnswerMode::CallFirstOfferedTool {
            arguments,
            text: text.to_owned(),
        });
        provider
    }

    /// Reports `by(thinking)` as the route's `tool_choice` support. Without
    /// it the provider reports `Ignored`, as a provider that does not say.
    #[must_use]
    pub fn with_tool_choice_support(
        mut self,
        by: fn(Option<ThinkingLevel>) -> ToolChoiceSupport,
    ) -> Self {
        self.tool_choice_support = Some(by);
        self
    }

    /// Every request it was given, in order.
    pub fn requests(&self) -> Vec<ModelRequest> {
        lock(&self.requests).clone()
    }

    /// The current end of this provider's request log.
    pub fn request_mark(&self) -> RequestMark {
        RequestMark {
            count: lock(&self.requests).len(),
        }
    }

    /// Requests recorded after `mark`, in call order.
    pub fn requests_since(&self, mark: RequestMark) -> Vec<ModelRequest> {
        lock(&self.requests)
            .iter()
            .skip(mark.count)
            .cloned()
            .collect()
    }

    /// Runs `hook` with each request inside [`Provider::call`], before the
    /// script pop, on the caller's thread. The hook observes only: the
    /// script still answers the call.
    pub fn on_before_call(&self, hook: impl Fn(&ModelRequest) + Send + Sync + 'static) {
        *lock(&self.before) = Some(BeforeHook {
            at: None,
            fire: Arc::new(hook),
        });
    }

    /// As [`ScriptedProvider::on_before_call`], firing only on the `at`-th
    /// call (1-based).
    pub fn on_before_call_at(
        &self,
        at: usize,
        hook: impl Fn(&ModelRequest) + Send + Sync + 'static,
    ) {
        *lock(&self.before) = Some(BeforeHook {
            at: Some(at),
            fire: Arc::new(hook),
        });
    }

    /// Runs `hook` with each call's end inside [`ModelCall::run`], after the
    /// scripted end is in hand and before returning it, on the caller's
    /// thread. The hook observes only: the call still returns that end.
    pub fn on_after_reply(&self, hook: impl Fn(&Result<Reply, CallError>) + Send + Sync + 'static) {
        *lock(&self.after) = Some(AfterHook {
            at: None,
            fire: Arc::new(hook),
        });
    }

    /// As [`ScriptedProvider::on_after_reply`], firing only on the `at`-th
    /// call (1-based).
    pub fn on_after_reply_at(
        &self,
        at: usize,
        hook: impl Fn(&Result<Reply, CallError>) + Send + Sync + 'static,
    ) {
        *lock(&self.after) = Some(AfterHook {
            at: Some(at),
            fire: Arc::new(hook),
        });
    }
}

impl Provider for ScriptedProvider {
    fn wire_tools(&self, tools: &[ToolDefinition]) -> Vec<Map<String, Value>> {
        wire_tools(tools)
    }

    fn tool_choice_support(&self, thinking: Option<ThinkingLevel>) -> ToolChoiceSupport {
        self.tool_choice_support
            .map_or(ToolChoiceSupport::Ignored, |by| by(thinking))
    }

    fn call(&self, request: &ModelRequest) -> Box<dyn ModelCall> {
        lock(&self.requests).push(request.clone());
        let index = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(hook) = lock(&self.before).as_ref()
            && hook.at.is_none_or(|at| at == index)
        {
            (hook.fire)(request);
        }
        let next = match &self.answer_mode {
            Some(AnswerMode::CallFirstOfferedTool { arguments, text }) => {
                request.tools.first().map_or_else(
                    || Scripted::text(text),
                    |tool| Scripted::tool_call(&tool.name, arguments.clone()),
                )
            }
            None => lock(&self.script).pop_front().unwrap_or_else(|| {
                Scripted::failed(Failure {
                    code: ErrorCode::Other("script_exhausted".into()),
                    message: "The scripted provider has no reply left.".into(),
                    retry_after_ms: None,
                    provider: None,
                })
            }),
        };
        Box::new(Call {
            scripted: Mutex::new(Some(next)),
            cancelled: AtomicBool::new(false),
            index,
            after: lock(&self.after).clone(),
        })
    }
}

/// One scripted call. It runs once; cancelling it before `run` makes `run`
/// return at once.
struct Call {
    scripted: Mutex<Option<Scripted>>,
    cancelled: AtomicBool,
    index: usize,
    after: Option<AfterHook>,
}

impl ModelCall for Call {
    fn run(&self, sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        let end = self.run_inner(sink);
        if let Some(hook) = self.after.as_ref()
            && hook.at.is_none_or(|at| at == self.index)
        {
            (hook.fire)(&end);
        }
        end
    }

    fn cancel(&self) {
        self.cancelled.store(true, Ordering::SeqCst);
    }
}

impl Call {
    #[allow(
        clippy::result_large_err,
        reason = "the seam returns the call's error by value; the test fake mirrors it"
    )]
    fn run_inner(&self, sink: &mut dyn FnMut(Delta)) -> Result<Reply, CallError> {
        let scripted = lock(&self.scripted).take();
        let Some(scripted) = scripted else {
            return Err(CallError::Cancelled {
                usage: Box::new(unnamed()),
            });
        };
        for delta in scripted.deltas {
            if self.cancelled.load(Ordering::SeqCst) {
                return cancelled_end(scripted.end);
            }
            sink(delta);
        }
        if self.cancelled.load(Ordering::SeqCst) {
            return cancelled_end(scripted.end);
        }
        scripted.end
    }
}

/// What a cancelled scripted call returns: its scripted end when that end
/// is itself `Cancelled` (what the call saw when the cancel landed), and
/// `Cancelled` with an unnamed usage otherwise.
#[allow(
    clippy::result_large_err,
    reason = "the seam returns the call's error by value; the test fake mirrors it"
)]
fn cancelled_end(end: Result<Reply, CallError>) -> Result<Reply, CallError> {
    match end {
        Err(CallError::Cancelled { .. }) => end,
        _ => Err(CallError::Cancelled {
            usage: Box::new(unnamed()),
        }),
    }
}

#[cfg(test)]
#[path = "scripted_provider_tests.rs"]
mod tests;
