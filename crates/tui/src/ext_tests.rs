//! Tests for the seam types: the input key and the renderer handle.

use super::{
    AnswerDisposition, CallState, Failure, FocusedInput, Handle, Input, KeyOutcome, LayoutInput,
    LedgerResult, LedgerRow, PromptImage, RawRect, RawSpan, Renderer, RowError, ThinkingLine,
    TurnCallResult, TurnCard, TurnCardState, TurnEnded, TurnGroupState,
};
use super::{Decision, Ext, FailureKind, SessionCtx, SlotSelection};
use crate::layout::Region;
use contract::events::FileChange;
use std::cell::{Cell, RefCell};

/// Converts legacy fake render callbacks while preserving early error returns.
pub(crate) fn decide(
    extension: &str,
    call: impl FnOnce() -> Result<Vec<Vec<RawSpan>>, Failure>,
) -> Decision {
    match call() {
        Ok(lines) => Decision::Draw {
            extension: extension.into(),
            lines,
        },
        Err(failure) => Decision::Fail(failure),
    }
}

/// Session-aware fake shared by paging, fold and delegate regressions.
#[derive(Debug)]
pub(crate) struct SessionRenderer {
    pub(crate) label: String,
    pub(crate) gated: bool,
    pub(crate) failure: Option<FailureKind>,
    pub(crate) calls: RefCell<Vec<Option<String>>>,
    pending: RefCell<Vec<(String, String)>>,
    reported: Cell<bool>,
}
impl SessionRenderer {
    pub(crate) fn new(label: &str) -> Self {
        Self {
            label: label.into(),
            gated: false,
            failure: None,
            calls: RefCell::new(Vec::new()),
            pending: RefCell::new(Vec::new()),
            reported: Cell::new(false),
        }
    }
}
impl Renderer for SessionRenderer {
    fn name(&self) -> &str {
        "session-test"
    }
    fn fills(&self, slot: &str) -> bool {
        !self.label.is_empty() && slot == "ledger_row"
    }
    fn fills_for(&self, ctx: &SessionCtx, slot: &str) -> SlotSelection {
        if !self.fills(slot) {
            return SlotSelection::Absent;
        }
        if self.gated
            && ctx
                .halves
                .as_ref()
                .and_then(|map| map.get(self.name()))
                .is_none_or(|version| !version.starts_with("v1."))
        {
            if ctx.halves.is_some() && !self.reported.replace(true) {
                self.pending.borrow_mut().push((
                    "extension_incompatible".into(),
                    "session-test TUI v3.0.0: not loaded or incompatible".into(),
                ));
            }
            return SlotSelection::Absent;
        }
        SlotSelection::Draw {
            extension: self.name().into(),
        }
    }
    fn half(&self, ctx: &SessionCtx, _: &str) -> Option<String> {
        if self.gated {
            ctx.halves.as_ref()?.get(self.name()).cloned()
        } else {
            None
        }
    }
    fn take_pending(&self) -> Vec<(String, String)> {
        std::mem::take(&mut *self.pending.borrow_mut())
    }
    fn render(
        &self,
        ctx: &SessionCtx,
        _: &str,
        _: &Input<'_>,
        _: u16,
        _: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        self.calls
            .borrow_mut()
            .push(ctx.session_id.clone().map(|id| id.0));
        if let Some(kind) = self.failure {
            return Decision::Fail(Failure {
                kind,
                extension: self.name().into(),
                message: "fixture failure".into(),
            });
        }
        Decision::Draw {
            extension: self.name().into(),
            lines: vec![
                vec![RawSpan {
                    text: self.label.clone(),
                    ..RawSpan::default()
                }];
                3
            ],
        }
    }
}

#[test]
fn renderer_without_a_focused_key_handler_falls_through() {
    let renderer = SessionRenderer::new("rows");
    for input in [
        FocusedInput::Key("ctrl+o"),
        FocusedInput::Text("x"),
        FocusedInput::Paste("whole paste"),
    ] {
        assert_eq!(
            renderer.on_key(
                &SessionCtx {
                    session_id: None,
                    halves: None,
                },
                "input_box",
                input,
            ),
            KeyOutcome::NotHandled,
        );
    }
}

/// Rebuilds a fresh terminal-thread renderer for command and startup tests.
pub(crate) struct TestLoad {
    pub(crate) calls: std::sync::atomic::AtomicUsize,
    pub(crate) enabled: std::sync::atomic::AtomicBool,
    pub(crate) label: &'static str,
}
impl TestLoad {
    pub(crate) fn new(label: &'static str) -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            calls: std::sync::atomic::AtomicUsize::new(0),
            enabled: std::sync::atomic::AtomicBool::new(true),
            label,
        })
    }
}
impl super::Load for TestLoad {
    fn load(&self) -> (std::rc::Rc<dyn Renderer>, Vec<(String, String)>) {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let label = if self.enabled.load(std::sync::atomic::Ordering::SeqCst) {
            self.label
        } else {
            ""
        };
        (
            std::rc::Rc::new(SessionRenderer::new(label)),
            vec![("extension_failed".into(), "load fixture notice".into())],
        )
    }
}

#[derive(Debug)]
struct Fake;

impl Renderer for Fake {
    fn name(&self) -> &str {
        ""
    }

    fn fills(&self, _slot: &str) -> bool {
        false
    }

    fn render(
        &self,
        _ctx: &crate::ext::SessionCtx,
        _slot: &str,
        _input: &Input<'_>,
        _width: u16,
        _builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> crate::ext::Decision {
        crate::ext::tests::decide(self.name(), || -> Result<Vec<Vec<RawSpan>>, Failure> {
            Err(Failure {
                kind: crate::ext::FailureKind::HookFailed,
                extension: String::new(),
                message: String::new(),
            })
        })
    }
}

struct Base {
    arguments: serde_json::Value,
    changes: Vec<FileChange>,
}

/// The baseline input every key case varies once.
fn base() -> Base {
    Base {
        arguments: serde_json::json!({"command": "ls", "nested": {"depth": 1}}),
        changes: vec![
            FileChange {
                path: "a.rs".to_owned(),
                added: 1,
                removed: 2,
            },
            FileChange {
                path: "b.rs".to_owned(),
                added: 3,
                removed: 4,
            },
        ],
    }
}

fn base_row(base: &Base) -> LedgerRow<'_> {
    LedgerRow {
        changed_by: None,
        name: "shell",
        arguments: &base.arguments,
        state: CallState::Failed {
            result: LedgerResult {
                exit: Some(0),
                duration_ms: Some(12),
                lines: 7,
                changes: &base.changes,
                output: "first",
            },
            error: RowError {
                code: "nonzero_exit",
                message: "x: y",
            },
        },
        answer: Some("yes"),
        recipient: None,
        flat: false,
    }
}

/// One input pair in the cache-key sensitivity table.
struct CacheKeyCase<'a> {
    name: String,
    base: CacheKeyInput<'a>,
    varied: CacheKeyInput<'a>,
    changes_key: bool,
}

/// The concrete cache-key input carried by a table row.
enum CacheKeyInput<'a> {
    Slot {
        slot: &'static str,
        input: Input<'a>,
    },
    Call(super::TurnCall<'a>),
}

impl CacheKeyInput<'_> {
    fn key(&self) -> u64 {
        match self {
            Self::Slot { slot, input } => match input {
                Input::LedgerRow(value) => value.key(slot),
                Input::TurnCard(value) => value.key(slot),
                Input::Prompt(value) => value.key(slot),
                Input::Reply(value) => value.key(slot),
                Input::ThinkingLine(value) => value.key(slot),
                Input::GroupLine(value) => value.key(slot),
                Input::Steer(value) => value.key(slot),
                Input::Answers(value) => value.key(slot),
                Input::CompactionBand(value) => value.key(slot),
                Input::ErrorLine(value) => value.key(slot),
                Input::Notice(value) => value.key(slot),
                Input::Layout(_)
                | Input::Home(_)
                | Input::View(_)
                | Input::WorkingLine(_)
                | Input::SteeringQueue(_)
                | Input::StatusRows(_)
                | Input::InputStatus(_)
                | Input::Card(_)
                | Input::Approval(_)
                | Input::QuestionForm(_)
                | Input::RepositoryOffer(_) => {
                    panic!("cache-key table contains a non-cache input")
                }
            },
            Self::Call(call) => {
                use std::hash::{DefaultHasher, Hasher};
                let mut key = DefaultHasher::new();
                call.hash_key(&mut key);
                key.finish()
            }
        }
    }
}

fn slot_input<'a>(slot: &'static str, input: Input<'a>) -> CacheKeyInput<'a> {
    CacheKeyInput::Slot { slot, input }
}

fn changed_ledger<'a>(
    mut row: LedgerRow<'a>,
    change: impl FnOnce(&mut LedgerRow<'a>),
) -> LedgerRow<'a> {
    change(&mut row);
    row
}

fn varied_card(change: impl FnOnce(&mut TurnCard<'static>)) -> TurnCard<'static> {
    let mut varied = card();
    change(&mut varied);
    varied
}

fn message_card(source: &'static str, label: &'static str) -> TurnCard<'static> {
    use super::TurnEntry;
    use std::borrow::Cow;
    TurnCard {
        prompts: Vec::new(),
        entries: vec![TurnEntry::Message {
            source,
            label: Cow::Borrowed(label),
            text: "please check",
            images: vec![PromptImage {
                path: "a.png",
                width: 10,
                height: 8,
            }],
            ts: 12,
        }],
        started: 1,
        calls: 0,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: std::collections::BTreeMap::new(),
                output: 0,
            },
            cost: None,
            subscription_cost: 0.0,
        },
        state: TurnCardState::Running,
        flat: false,
    }
}

fn message_card_with(
    change: impl FnOnce(&mut &'static str, &mut Vec<PromptImage<'static>>, &mut u64, &mut &'static str),
) -> TurnCard<'static> {
    use super::TurnEntry;
    let mut card = message_card("session", "worker");
    let TurnEntry::Message {
        source,
        text,
        images,
        ts,
        ..
    } = &mut card.entries[0]
    else {
        unreachable!()
    };
    change(text, images, ts, source);
    card
}

#[test]
fn cache_key_sensitivity_cases() {
    use super::{
        Answers, CallState, CompactionBand, ErrorLine, GroupLine, Notice, Prompt, ReplyText, Steer,
        TurnAnswers, TurnAside, TurnBand, TurnBandState, TurnCallResult, TurnEntry, TurnFailed,
        TurnOrphan, TurnSizes, TurnStreaming, TurnThought,
    };

    let baseline = base();
    let mut cases = Vec::new();
    macro_rules! changed {
        ($name:expr, $slot:expr, $base:expr, $varied:expr) => {
            cases.push(CacheKeyCase {
                name: $name.into(),
                base: slot_input($slot, $base),
                varied: slot_input($slot, $varied),
                changes_key: true,
            });
        };
    }
    macro_rules! same {
        ($name:expr, $slot:expr, $base:expr, $varied:expr) => {
            cases.push(CacheKeyCase {
                name: $name.into(),
                base: slot_input($slot, $base),
                varied: slot_input($slot, $varied),
                changes_key: false,
            });
        };
    }

    macro_rules! slot_changed {
        ($name:expr, $base_slot:literal, $varied_slot:literal, $input:expr) => {{
            let input = $input;
            cases.push(CacheKeyCase {
                name: $name.into(),
                base: slot_input($base_slot, input.clone()),
                varied: slot_input($varied_slot, input),
                changes_key: true,
            });
        }};
    }

    macro_rules! input_case {
        ($name:expr, $slot:literal, $kind:ident, $base:expr, $varied:expr) => {
            changed!($name, $slot, Input::$kind($base), Input::$kind($varied));
        };
    }

    // Old ledger-row test names are the labels; suffixes name each varied field.
    let row = base_row(&baseline);
    macro_rules! ledger_case {
        ($name:expr, $varied:expr) => {
            input_case!($name, "ledger_row", LedgerRow, row, $varied);
        };
    }
    same!(
        "equal_inputs_share_a_key",
        "ledger_row",
        Input::LedgerRow(row),
        Input::LedgerRow(base_row(&baseline))
    );
    cases.push(CacheKeyCase {
        name: "the_slot_is_in_the_key".into(),
        base: slot_input("ledger_row", Input::LedgerRow(row)),
        varied: slot_input("ledger_row:shell", Input::LedgerRow(row)),
        changes_key: true,
    });
    ledger_case!(
        "the_name_is_in_the_key",
        changed_ledger(row, |row| row.name = "read")
    );
    let changed_arguments = serde_json::json!({"command": "ls", "nested": {"depth": 2}});
    ledger_case!(
        "a_nested_argument_value_is_in_the_key",
        changed_ledger(row, |row| row.arguments = &changed_arguments)
    );
    let mut first = serde_json::Map::new();
    first.insert("a".to_owned(), serde_json::json!(1));
    first.insert("b".to_owned(), serde_json::json!(2));
    let mut second = serde_json::Map::new();
    second.insert("b".to_owned(), serde_json::json!(2));
    second.insert("a".to_owned(), serde_json::json!(1));
    let first_value = serde_json::Value::Object(first);
    let second_value = serde_json::Value::Object(second);
    let first_row = changed_ledger(row, |row| row.arguments = &first_value);
    let second_row = changed_ledger(row, |row| row.arguments = &second_value);
    ledger_case!(
        "argument_key_order_is_not_in_the_key: differs from baseline",
        first_row
    );
    same!(
        "argument_key_order_is_not_in_the_key: insertion order is irrelevant",
        "ledger_row",
        Input::LedgerRow(first_row),
        Input::LedgerRow(second_row)
    );
    ledger_case!(
        "the_status_is_in_the_key",
        changed_ledger(row, |row| row.state = CallState::Running)
    );
    ledger_case!(
        "the_exit_is_in_the_key",
        changed_ledger(row, |row| {
            if let CallState::Failed { result, .. } = &mut row.state {
                result.exit = Some(1);
            }
        })
    );
    ledger_case!(
        "the_duration_is_in_the_key",
        changed_ledger(row, |row| {
            if let CallState::Failed { result, .. } = &mut row.state {
                result.duration_ms = Some(13);
            }
        })
    );
    ledger_case!(
        "the_line_count_is_in_the_key",
        changed_ledger(row, |row| {
            if let CallState::Failed { result, .. } = &mut row.state {
                result.lines = 8;
            }
        })
    );
    let changed_changes = [
        vec![
            FileChange {
                path: "c.rs".into(),
                added: 1,
                removed: 2,
            },
            FileChange {
                path: "b.rs".into(),
                added: 3,
                removed: 4,
            },
        ],
        vec![
            FileChange {
                path: "a.rs".into(),
                added: 9,
                removed: 2,
            },
            FileChange {
                path: "b.rs".into(),
                added: 3,
                removed: 4,
            },
        ],
        vec![
            FileChange {
                path: "a.rs".into(),
                added: 1,
                removed: 9,
            },
            FileChange {
                path: "b.rs".into(),
                added: 3,
                removed: 4,
            },
        ],
        vec![
            FileChange {
                path: "b.rs".into(),
                added: 3,
                removed: 4,
            },
            FileChange {
                path: "a.rs".into(),
                added: 1,
                removed: 2,
            },
        ],
    ];
    for (index, changes) in changed_changes.iter().enumerate() {
        ledger_case!(
            [
                "a_change_is_in_the_key: path",
                "a_change_is_in_the_key: added count",
                "a_change_is_in_the_key: removed count",
                "a_change_is_in_the_key: order",
            ][index],
            changed_ledger(row, |row| {
                if let CallState::Failed { result, .. } = &mut row.state {
                    result.changes = changes;
                }
            })
        );
    }
    let error_row = |code, message| {
        changed_ledger(row, |row| {
            let CallState::Failed { result, .. } = row.state else {
                unreachable!("the baseline ledger row is failed");
            };
            row.state = CallState::Failed {
                result,
                error: RowError { code, message },
            };
        })
    };
    ledger_case!(
        "the_error_is_in_the_key: code",
        error_row("tool_error", "x: y")
    );
    ledger_case!(
        "the_error_is_in_the_key: message",
        error_row("nonzero_exit", "x: z")
    );
    let completed = changed_ledger(row, |row| {
        if let CallState::Failed { result, .. } = row.state {
            row.state = CallState::Completed(result);
        }
    });
    ledger_case!("the_error_is_in_the_key: missing error", completed);
    ledger_case!(
        "the_output_is_in_the_key",
        changed_ledger(row, |row| {
            if let CallState::Failed { result, .. } = &mut row.state {
                result.output = "second";
            }
        })
    );
    let recipient_a = changed_ledger(row, |row| row.recipient = Some("Fix the parser"));
    let recipient_b = changed_ledger(row, |row| row.recipient = Some("Review the fix"));
    ledger_case!("the_recipient_is_in_the_key: present", recipient_a);
    input_case!(
        "the_recipient_is_in_the_key: changed text",
        "ledger_row",
        LedgerRow,
        recipient_a,
        recipient_b
    );
    ledger_case!(
        "the_answer_is_in_the_key: changed text",
        changed_ledger(row, |row| row.answer = Some("no"))
    );
    ledger_case!(
        "the_answer_is_in_the_key: missing",
        changed_ledger(row, |row| row.answer = None)
    );
    ledger_case!(
        "flat_is_in_the_key",
        changed_ledger(row, |row| row.flat = true)
    );
    let guard = ["guard".to_owned()];
    let audit = ["audit".to_owned()];
    let by_guard = changed_ledger(row, |row| row.changed_by = Some(&guard));
    let by_audit = changed_ledger(row, |row| row.changed_by = Some(&audit));
    ledger_case!(
        "hook_rewrite_key_changed_by_is_in_the_ledger_row_key: attributed",
        by_guard
    );
    input_case!(
        "hook_rewrite_key_changed_by_is_in_the_ledger_row_key: changed attribution",
        "ledger_row",
        LedgerRow,
        by_guard,
        by_audit
    );
    same!(
        "hook_rewrite_key_changed_by_is_in_the_ledger_row_key: stable attribution",
        "ledger_row",
        Input::LedgerRow(by_guard),
        Input::LedgerRow(by_guard)
    );
    let plain_call = group_call("shell");
    let guard_call = super::TurnCall {
        changed_by: Some(&guard),
        ..group_call("shell")
    };
    let audit_call = super::TurnCall {
        changed_by: Some(&audit),
        ..group_call("shell")
    };
    cases.push(CacheKeyCase {
        name: "hook_rewrite_key_changed_by_is_in_the_turn_call_key: attributed".into(),
        base: CacheKeyInput::Call(plain_call),
        varied: CacheKeyInput::Call(guard_call.clone()),
        changes_key: true,
    });
    cases.push(CacheKeyCase {
        name: "hook_rewrite_key_changed_by_is_in_the_turn_call_key: changed attribution".into(),
        base: CacheKeyInput::Call(guard_call.clone()),
        varied: CacheKeyInput::Call(audit_call),
        changes_key: true,
    });
    cases.push(CacheKeyCase {
        name: "hook_rewrite_key_changed_by_is_in_the_turn_call_key: stable attribution".into(),
        base: CacheKeyInput::Call(guard_call.clone()),
        varied: CacheKeyInput::Call(guard_call),
        changes_key: false,
    });

    // Prompt, reply and thought rows retain each former test's field labels.
    let prompt = Prompt {
        text: "go",
        images: Vec::new(),
        flat: false,
    };
    slot_changed!(
        "the_prompt_slot_is_in_the_key: slot",
        "prompt",
        "reply",
        Input::Prompt(prompt.clone())
    );
    input_case!(
        "the_prompt_slot_is_in_the_key: image",
        "prompt",
        Prompt,
        prompt.clone(),
        Prompt {
            images: vec![PromptImage {
                path: "a.png",
                width: 10,
                height: 8
            }],
            ..prompt.clone()
        }
    );
    input_case!(
        "the_prompt_slot_is_in_the_key: flat",
        "prompt",
        Prompt,
        prompt.clone(),
        Prompt {
            flat: true,
            ..prompt.clone()
        }
    );
    let image = PromptImage {
        path: "a.png",
        width: 10,
        height: 8,
    };
    let prompt_with_image = Prompt {
        text: "go",
        images: vec![image],
        flat: false,
    };
    for (name, varied) in [
        (
            "a_prompt_image_is_in_the_key: text",
            Prompt {
                text: "stop",
                images: vec![image],
                flat: false,
            },
        ),
        (
            "a_prompt_image_is_in_the_key: path",
            Prompt {
                text: "go",
                images: vec![PromptImage {
                    path: "b.png",
                    ..image
                }],
                flat: false,
            },
        ),
        (
            "a_prompt_image_is_in_the_key: width",
            Prompt {
                text: "go",
                images: vec![PromptImage { width: 11, ..image }],
                flat: false,
            },
        ),
        (
            "a_prompt_image_is_in_the_key: height",
            Prompt {
                text: "go",
                images: vec![PromptImage { height: 9, ..image }],
                flat: false,
            },
        ),
        (
            "a_prompt_image_is_in_the_key: count",
            Prompt {
                text: "go",
                images: vec![image, image],
                flat: false,
            },
        ),
    ] {
        input_case!(name, "prompt", Prompt, prompt_with_image.clone(), varied);
    }
    let reply = ReplyText {
        text: "ok",
        flat: false,
    };
    slot_changed!(
        "the_reply_is_in_the_key: slot",
        "reply",
        "prompt",
        Input::Reply(reply.clone())
    );
    input_case!(
        "the_reply_is_in_the_key: text",
        "reply",
        Reply,
        reply.clone(),
        ReplyText {
            text: "changed",
            ..reply.clone()
        }
    );
    input_case!(
        "the_reply_is_in_the_key: flat",
        "reply",
        Reply,
        reply.clone(),
        ReplyText {
            flat: true,
            ..reply.clone()
        }
    );
    let thought = thought("plan");
    slot_changed!(
        "the_thinking_line_is_in_the_key: slot",
        "thinking_line",
        "reply",
        Input::ThinkingLine(thought.clone())
    );
    for (name, varied) in [
        (
            "the_thinking_line_is_in_the_key: text",
            ThinkingLine {
                text: "other",
                ..thought.clone()
            },
        ),
        (
            "the_thinking_line_is_in_the_key: started",
            ThinkingLine {
                started: 2,
                ..thought.clone()
            },
        ),
        (
            "the_thinking_line_is_in_the_key: ended",
            ThinkingLine {
                ended: None,
                ..thought.clone()
            },
        ),
        (
            "the_thinking_line_is_in_the_key: open",
            ThinkingLine {
                open: true,
                ..thought.clone()
            },
        ),
        (
            "the_thinking_line_is_in_the_key: flat",
            ThinkingLine {
                flat: true,
                ..thought.clone()
            },
        ),
    ] {
        input_case!(name, "thinking_line", ThinkingLine, thought.clone(), varied);
    }

    // Turn-card rows use a fresh baseline card; each varied row holds its card.
    let card_input = |card| Input::TurnCard(card);
    macro_rules! card_case {
        ($name:expr, $varied:expr) => {
            changed!($name, "turn_card", card_input(card()), card_input($varied));
        };
    }
    macro_rules! card_pair {
        ($name:expr, $base:expr, $varied:expr) => {
            changed!($name, "turn_card", card_input($base), card_input($varied));
        };
    }
    slot_changed!(
        "the_turn_card_slot_and_prompts_are_in_the_key: slot",
        "turn_card",
        "prompt",
        card_input(card())
    );
    for (name, varied) in [
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: prompt text",
            varied_card(|card| card.prompts[0].text = "stop"),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: image path",
            varied_card(|card| card.prompts[0].images[0].path = "b.png"),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: image width",
            varied_card(|card| card.prompts[0].images[0].width = 11),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: image height",
            varied_card(|card| card.prompts[0].images[0].height = 9),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: image count",
            varied_card(|card| card.prompts[0].images.clear()),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: started",
            varied_card(|card| card.started = 2),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: calls",
            varied_card(|card| card.calls = 1),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: state",
            varied_card(|card| {
                card.state = TurnCardState::Ended(TurnEnded::Completed { ended_ts: 0 })
            }),
        ),
        (
            "the_turn_card_slot_and_prompts_are_in_the_key: flat",
            varied_card(|card| card.flat = true),
        ),
    ] {
        card_case!(name, varied);
    }
    let swaps = [
        TurnEntry::Reply { text: "other" },
        TurnEntry::Steer {
            text: "wait",
            images: Vec::new(),
            ts: 2,
        },
        TurnEntry::Group(super::TurnGroup {
            first: 9,
            last: 9,
            state: super::TurnGroupState::Finished,
            open: false,
            sections: Vec::new(),
            streaming: Vec::new(),
        }),
        TurnEntry::Aside(TurnAside::Warning { message: "up" }),
        TurnEntry::Band(TurnBand {
            trigger: "other",
            ts: 6,
            state: TurnBandState::Writing,
        }),
        TurnEntry::Answers(TurnAnswers::Declined),
    ];
    for (index, swap) in swaps.into_iter().enumerate() {
        card_case!(
            [
                "each_entry_kind_changes_the_key: reply",
                "each_entry_kind_changes_the_key: steer",
                "each_entry_kind_changes_the_key: group",
                "each_entry_kind_changes_the_key: aside",
                "each_entry_kind_changes_the_key: band",
                "each_entry_kind_changes_the_key: answers"
            ][index],
            varied_card(|card| card.entries[index] = swap)
        );
    }
    let message = message_card("session", "worker");
    card_pair!(
        "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: label",
        message.clone(),
        message_card("session", "renamed")
    );
    card_pair!(
        "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: source",
        message.clone(),
        message_card("fiber", "Fiber")
    );
    for (name, varied) in [
        (
            "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: text",
            message_card_with(|text, _, _, _| *text = "check instead"),
        ),
        (
            "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: image path",
            message_card_with(|_, images, _, _| images[0].path = "b.png"),
        ),
        (
            "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: image width",
            message_card_with(|_, images, _, _| images[0].width = 11),
        ),
        (
            "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: timestamp",
            message_card_with(|_, _, ts, _| *ts = 13),
        ),
        (
            "a_message_entry_is_in_the_key_and_a_renamed_label_changes_it: image count",
            message_card_with(|_, images, _, _| images.clear()),
        ),
    ] {
        card_pair!(name, message.clone(), varied);
    }

    // Group-entry fields and nested call fields, each as its own varied card input.
    macro_rules! group_case {
        ($field:literal, $change:expr) => {
            ($field, varied_card($change))
        };
    }
    let group_changes = [
        group_case!("group.first", |card| card_group(card).first = 10),
        group_case!("group.last", |card| card_group(card).last = 10),
        group_case!("group.finished", |card| card_group(card).state =
            super::TurnGroupState::Finished),
        group_case!("group.open", |card| card_group(card).open = true),
        group_case!("group.cut", |card| card_group(card).state =
            super::TurnGroupState::Cut),
        group_case!("section.step", |card| card_group(card).sections[0].step = 4),
        group_case!("thought.text", |card| card_group(card).sections[0]
            .thoughts[0]
            .text = "other"),
        group_case!("thought.started", |card| card_group(card).sections[0]
            .thoughts[0]
            .started = 9),
        group_case!("thought.ended", |card| card_group(card).sections[0]
            .thoughts[0]
            .ended = None),
        group_case!("thought.open", |card| card_group(card).sections[0]
            .thoughts[0]
            .open = true),
        group_case!("call.name", |card| card_group(card).sections[0].calls[0]
            .name = "shell"),
        group_case!("call.output", |card| card_result(card).output = "other"),
        group_case!("call.failed state", |card| card_group(card).sections[0]
            .calls[0]
            .state = CallState::Failed {
            result: TurnCallResult {
                exit: None,
                duration_ms: None,
                lines: 1,
                changes: &[],
                output: "done",
                content: "done",
                images: Vec::new()
            },
            error: RowError {
                code: "x",
                message: "y"
            },
        }),
        group_case!("call.content", |card| card_result(card).content = "other"),
        group_case!("call.answer", |card| card_group(card).sections[0].calls
            [0]
        .answer = Some("yes")),
        group_case!("call.open", |card| card_group(card).sections[0].calls[0]
            .open = true),
        group_case!("call.asking", |card| card_group(card).sections[0].calls
            [0]
        .asking = true),
        group_case!("result.exit", |card| card_result(card).exit = Some(1)),
        group_case!("result.duration", |card| card_result(card).duration_ms =
            Some(3)),
        group_case!("result.lines", |card| card_result(card).lines = 2),
        group_case!("failed.code", |card| card_group(card).sections[0].failed
            [0]
        .code = "busy"),
        group_case!("failed.attempt", |card| card_group(card).sections[0]
            .failed[0]
            .attempt = 2),
        group_case!("streaming.text", |card| card_group(card).streaming[0]
            .text = "other"),
        group_case!("streaming.name", |card| card_group(card).streaming[0]
            .name = Some("shell")),
    ];
    for (field, varied) in group_changes {
        card_case!(["the_group_entry_is_in_the_key: ", field].concat(), varied);
    }

    let empty_result = || TurnCallResult {
        exit: None,
        duration_ms: None,
        lines: 0,
        changes: &[],
        output: "",
        content: "",
        images: Vec::new(),
    };
    let call_states = [
        CallState::Pending,
        CallState::Running,
        CallState::Failed {
            result: empty_result(),
            error: RowError {
                code: "x",
                message: "y",
            },
        },
        CallState::Denied {
            result: empty_result(),
            detail: "no",
        },
        CallState::Cancelled(empty_result()),
        CallState::Unknown,
    ];
    for (index, state) in call_states.into_iter().enumerate() {
        card_case!(
            [
                "the_call_status_and_error_are_in_the_key: pending",
                "the_call_status_and_error_are_in_the_key: running",
                "the_call_status_and_error_are_in_the_key: failed",
                "the_call_status_and_error_are_in_the_key: denied",
                "the_call_status_and_error_are_in_the_key: cancelled",
                "the_call_status_and_error_are_in_the_key: unknown"
            ][index],
            varied_card(|card| card_group(card).sections[0].calls[0].state = state)
        );
    }
    let failed_call = |code, message| CallState::Failed {
        result: empty_result(),
        error: RowError { code, message },
    };
    card_pair!(
        "the_call_status_and_error_are_in_the_key: error code",
        varied_card(|card| card_group(card).sections[0].calls[0].state =
            failed_call("nonzero_exit", "x: y")),
        varied_card(
            |card| card_group(card).sections[0].calls[0].state = failed_call("tool_error", "x: y")
        )
    );
    card_pair!(
        "the_call_status_and_error_are_in_the_key: error message",
        varied_card(|card| card_group(card).sections[0].calls[0].state =
            failed_call("nonzero_exit", "x: y")),
        varied_card(|card| card_group(card).sections[0].calls[0].state =
            failed_call("nonzero_exit", "x: z"))
    );

    let band = CompactionBand {
        trigger: "the model compacted",
        ts: 1,
        state: TurnBandState::Done(TurnSizes {
            before: 1,
            after: Some(2),
        }),
        flat: false,
    };
    input_case!(
        "the_band_state_is_in_the_key: trigger",
        "compaction_band",
        CompactionBand,
        band.clone(),
        CompactionBand {
            trigger: "other",
            ..band.clone()
        }
    );
    input_case!(
        "the_band_state_is_in_the_key: timestamp",
        "compaction_band",
        CompactionBand,
        band.clone(),
        CompactionBand {
            ts: 9,
            ..band.clone()
        }
    );
    for (name, state) in [
        (
            "the_band_state_is_in_the_key: writing",
            TurnBandState::Writing,
        ),
        (
            "the_band_state_is_in_the_key: done after",
            TurnBandState::Done(TurnSizes {
                before: 7,
                after: Some(9),
            }),
        ),
        (
            "the_band_state_is_in_the_key: done before",
            TurnBandState::Done(TurnSizes {
                before: 8,
                after: None,
            }),
        ),
        (
            "the_band_state_is_in_the_key: unchanged",
            TurnBandState::Unchanged { cancelled: false },
        ),
        (
            "the_band_state_is_in_the_key: cancelled",
            TurnBandState::Unchanged { cancelled: true },
        ),
    ] {
        input_case!(
            name,
            "compaction_band",
            CompactionBand,
            band.clone(),
            CompactionBand {
                state,
                ..band.clone()
            }
        );
    }

    let mut card_steer = card();
    let TurnEntry::Steer { text, .. } = &mut card_steer.entries[1] else {
        unreachable!()
    };
    *text = "other";
    card_case!(
        "the_steer_aside_and_answers_are_in_the_key: steer text",
        card_steer
    );
    card_case!(
        "the_steer_aside_and_answers_are_in_the_key: steer timestamp",
        varied_card(|card| {
            let TurnEntry::Steer { ts, .. } = &mut card.entries[1] else {
                unreachable!()
            };
            *ts = 9;
        })
    );
    card_case!(
        "the_steer_aside_and_answers_are_in_the_key: aside line",
        varied_card(|card| card.entries[3] = TurnEntry::Aside(TurnAside::Line {
            text: "joined".into()
        }))
    );
    for open in [false, true] {
        card_case!(
            if open {
                "the_steer_aside_and_answers_are_in_the_key: open orphans"
            } else {
                "the_steer_aside_and_answers_are_in_the_key: closed orphans"
            },
            varied_card(
                |card| card.entries[3] = TurnEntry::Aside(TurnAside::Orphans {
                    jobs: vec![TurnOrphan {
                        name: "job",
                        message: "left"
                    }],
                    open
                })
            )
        );
    }
    card_case!(
        "the_steer_aside_and_answers_are_in_the_key: declined",
        varied_card(|card| card.entries[5] = TurnEntry::Answers(TurnAnswers::Declined))
    );
    card_case!(
        "the_steer_aside_and_answers_are_in_the_key: answer fields",
        varied_card(|card| {
            let TurnEntry::Answers(TurnAnswers::Given { parts, note, ts }) = &mut card.entries[5]
            else {
                unreachable!()
            };
            parts[0].disposition = AnswerDisposition::Answered { text: "other" };
            *note = Some("note");
            *ts = 9;
        })
    );

    let completed =
        varied_card(|card| card.state = TurnCardState::Ended(TurnEnded::Completed { ended_ts: 2 }));
    card_case!(
        "the_ending_and_usage_are_in_the_key: completed",
        completed.clone()
    );
    for (name, ending) in [
        (
            "the_ending_and_usage_are_in_the_key: interrupted",
            TurnEnded::Interrupted { ended_ts: 2 },
        ),
        (
            "the_ending_and_usage_are_in_the_key: failed",
            TurnEnded::Failed {
                ended_ts: 2,
                error: None,
            },
        ),
        (
            "the_ending_and_usage_are_in_the_key: cut short",
            TurnEnded::CutShort { ended_ts: 2 },
        ),
    ] {
        card_pair!(
            name,
            completed.clone(),
            varied_card(|card| card.state = TurnCardState::Ended(ending))
        );
    }
    let failed_end = varied_card(|card| {
        card.state = TurnCardState::Ended(TurnEnded::Failed {
            ended_ts: 3,
            error: Some(super::TurnError {
                code: contract::ErrorCode::IoFailed,
                message: "boom",
            }),
        })
    });
    let failed_other_code = varied_card(|card| {
        card.state = TurnCardState::Ended(TurnEnded::Failed {
            ended_ts: 3,
            error: Some(super::TurnError {
                code: contract::ErrorCode::ConnectionFailed,
                message: "boom",
            }),
        })
    });
    let failed_other_message = varied_card(|card| {
        card.state = TurnCardState::Ended(TurnEnded::Failed {
            ended_ts: 3,
            error: Some(super::TurnError {
                code: contract::ErrorCode::IoFailed,
                message: "other",
            }),
        })
    });
    card_pair!(
        "the_ending_and_usage_are_in_the_key: error",
        completed,
        failed_end.clone()
    );
    card_pair!(
        "the_ending_and_usage_are_in_the_key: error code",
        failed_end.clone(),
        failed_other_code
    );
    card_pair!(
        "the_ending_and_usage_are_in_the_key: error message",
        failed_end,
        failed_other_message
    );
    for (name, change) in [
        ("input tokens", 0),
        ("cache-read tokens", 1),
        ("output tokens", 2),
        ("cache-write tokens", 3),
        ("cost", 4),
        ("subscription cost", 5),
    ] {
        card_case!(
            ["the_ending_and_usage_are_in_the_key: ", name].concat(),
            varied_card(|card| match change {
                0 => card.usage.tokens.input = 1,
                1 => card.usage.tokens.cache_read = 1,
                2 => card.usage.tokens.output = 1,
                3 => {
                    card.usage.tokens.cache_write.insert("default".into(), 1);
                }
                4 => card.usage.cost = Some(1.0),
                _ => card.usage.subscription_cost = 1.0,
            })
        );
    }

    // Summary-row types use the same data table and runner.
    let recipient_line = |recipient| GroupLine {
        calls: vec![super::TurnCall {
            recipient,
            ..group_call("delegate_message")
        }],
        ..group_line(false)
    };
    let held = recipient_line(Some("Fix the parser"));
    input_case!(
        "a_group_calls_recipient_is_in_the_key: present",
        "group_line",
        GroupLine,
        recipient_line(None),
        held.clone()
    );
    input_case!(
        "a_group_calls_recipient_is_in_the_key: changed",
        "group_line",
        GroupLine,
        held,
        recipient_line(Some("Review the fix"))
    );
    same!(
        "a_group_calls_recipient_is_in_the_key: stable",
        "group_line",
        Input::GroupLine(recipient_line(Some("Fix the parser"))),
        Input::GroupLine(recipient_line(Some("Fix the parser")))
    );
    let line = group_line(false);
    slot_changed!(
        "every_group_line_field_is_in_the_key: slot",
        "group_line",
        "ledger_row",
        Input::GroupLine(line.clone())
    );
    let group_variations = [
        (
            "running",
            GroupLine {
                running: true,
                ..line.clone()
            },
        ),
        (
            "first",
            GroupLine {
                first: 2,
                ..line.clone()
            },
        ),
        (
            "last",
            GroupLine {
                last: 3,
                ..line.clone()
            },
        ),
        (
            "open",
            GroupLine {
                open: true,
                ..line.clone()
            },
        ),
        (
            "flat",
            GroupLine {
                flat: true,
                ..line.clone()
            },
        ),
        (
            "calls",
            GroupLine {
                calls: vec![group_call("read")],
                ..line.clone()
            },
        ),
        (
            "streaming",
            GroupLine {
                streaming: vec![TurnStreaming {
                    message: "m",
                    index: 0,
                    name: None,
                    text: "arg",
                }],
                ..line.clone()
            },
        ),
        (
            "thoughts",
            GroupLine {
                thoughts: vec![TurnThought {
                    text: "plan",
                    started: 1,
                    ended: Some(2),
                    open: false,
                }],
                ..line.clone()
            },
        ),
        (
            "failed",
            GroupLine {
                failed: vec![TurnFailed {
                    code: "rate_limited",
                    attempt: 1,
                }],
                ..line.clone()
            },
        ),
    ];
    for (field, varied) in group_variations {
        input_case!(
            ["every_group_line_field_is_in_the_key: ", field].concat(),
            "group_line",
            GroupLine,
            line.clone(),
            varied
        );
    }
    input_case!(
        "every_group_line_field_is_in_the_key: second call",
        "group_line",
        GroupLine,
        line.clone(),
        GroupLine {
            calls: vec![group_call("read"), group_call("shell")],
            ..line.clone()
        }
    );
    input_case!(
        "every_group_line_field_is_in_the_key: streaming index",
        "group_line",
        GroupLine,
        line.clone(),
        GroupLine {
            streaming: vec![TurnStreaming {
                message: "m",
                index: 1,
                name: None,
                text: "arg"
            }],
            ..line.clone()
        }
    );
    input_case!(
        "every_group_line_field_is_in_the_key: thought open",
        "group_line",
        GroupLine,
        line.clone(),
        GroupLine {
            thoughts: vec![TurnThought {
                text: "plan",
                started: 1,
                ended: Some(2),
                open: true
            }],
            ..line.clone()
        }
    );
    input_case!(
        "every_group_line_field_is_in_the_key: failed attempt",
        "group_line",
        GroupLine,
        line.clone(),
        GroupLine {
            failed: vec![TurnFailed {
                code: "rate_limited",
                attempt: 2
            }],
            ..line.clone()
        }
    );
    let steer = Steer {
        text: "wait",
        images: Vec::new(),
        ts: 1,
        flat: false,
    };
    slot_changed!(
        "every_steer_field_is_in_the_key: slot",
        "steer",
        "reply",
        Input::Steer(steer.clone())
    );
    for (name, varied) in [
        (
            "every_steer_field_is_in_the_key: text",
            Steer {
                text: "stop",
                ..steer.clone()
            },
        ),
        (
            "every_steer_field_is_in_the_key: images",
            Steer {
                images: vec![PromptImage {
                    path: "b.png",
                    width: 10,
                    height: 8,
                }],
                ..steer.clone()
            },
        ),
        (
            "every_steer_field_is_in_the_key: timestamp",
            Steer {
                ts: 2,
                ..steer.clone()
            },
        ),
        (
            "every_steer_field_is_in_the_key: flat",
            Steer {
                flat: true,
                ..steer.clone()
            },
        ),
    ] {
        input_case!(name, "steer", Steer, steer.clone(), varied);
    }
    let answers = Answers {
        answers: TurnAnswers::Given {
            parts: vec![super::TurnAnswerPart {
                header: "Base",
                disposition: AnswerDisposition::Answered { text: "main" },
            }],
            note: Some("go"),
            ts: 1,
        },
        flat: false,
    };
    slot_changed!(
        "every_answers_field_is_in_the_key: slot",
        "answers",
        "reply",
        Input::Answers(answers.clone())
    );
    let answers_variations = [
        (
            "declined",
            Answers {
                answers: TurnAnswers::Declined,
                flat: false,
            },
        ),
        (
            "parts count",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![
                        super::TurnAnswerPart {
                            header: "Base",
                            disposition: AnswerDisposition::Answered { text: "main" },
                        },
                        super::TurnAnswerPart {
                            header: "Name",
                            disposition: AnswerDisposition::Skipped,
                        },
                    ],
                    note: Some("go"),
                    ts: 1,
                },
                flat: false,
            },
        ),
        (
            "header",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Changed",
                        disposition: AnswerDisposition::Answered { text: "main" },
                    }],
                    note: Some("go"),
                    ts: 1,
                },
                flat: false,
            },
        ),
        (
            "answer text",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Base",
                        disposition: AnswerDisposition::Answered { text: "changed" },
                    }],
                    note: Some("go"),
                    ts: 1,
                },
                flat: false,
            },
        ),
        (
            "skipped",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Base",
                        disposition: AnswerDisposition::Skipped,
                    }],
                    note: Some("go"),
                    ts: 1,
                },
                flat: false,
            },
        ),
        (
            "note",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Base",
                        disposition: AnswerDisposition::Answered { text: "main" },
                    }],
                    note: None,
                    ts: 1,
                },
                flat: false,
            },
        ),
        (
            "timestamp",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Base",
                        disposition: AnswerDisposition::Answered { text: "main" },
                    }],
                    note: Some("go"),
                    ts: 2,
                },
                flat: false,
            },
        ),
        (
            "flat",
            Answers {
                answers: TurnAnswers::Given {
                    parts: vec![super::TurnAnswerPart {
                        header: "Base",
                        disposition: AnswerDisposition::Answered { text: "main" },
                    }],
                    note: Some("go"),
                    ts: 1,
                },
                flat: true,
            },
        ),
    ];
    for (field, varied) in answers_variations {
        input_case!(
            ["every_answers_field_is_in_the_key: ", field].concat(),
            "answers",
            Answers,
            answers.clone(),
            varied
        );
    }
    let compact = CompactionBand {
        trigger: "the model compacted",
        ts: 1,
        state: TurnBandState::Done(TurnSizes {
            before: 1,
            after: Some(2),
        }),
        flat: false,
    };
    slot_changed!(
        "every_compaction_band_field_is_in_the_key: slot",
        "compaction_band",
        "reply",
        Input::CompactionBand(compact.clone())
    );
    for (field, varied) in [
        (
            "trigger",
            CompactionBand {
                trigger: "automatic",
                ..compact.clone()
            },
        ),
        (
            "timestamp",
            CompactionBand {
                ts: 2,
                ..compact.clone()
            },
        ),
        (
            "writing",
            CompactionBand {
                state: TurnBandState::Writing,
                ..compact.clone()
            },
        ),
        (
            "unchanged",
            CompactionBand {
                state: TurnBandState::Unchanged { cancelled: false },
                ..compact.clone()
            },
        ),
        (
            "cancelled",
            CompactionBand {
                state: TurnBandState::Unchanged { cancelled: true },
                ..compact.clone()
            },
        ),
        (
            "before",
            CompactionBand {
                state: TurnBandState::Done(TurnSizes {
                    before: 2,
                    after: Some(2),
                }),
                ..compact.clone()
            },
        ),
        (
            "after",
            CompactionBand {
                state: TurnBandState::Done(TurnSizes {
                    before: 1,
                    after: None,
                }),
                ..compact.clone()
            },
        ),
        (
            "flat",
            CompactionBand {
                flat: true,
                ..compact.clone()
            },
        ),
    ] {
        input_case!(
            ["every_compaction_band_field_is_in_the_key: ", field].concat(),
            "compaction_band",
            CompactionBand,
            compact.clone(),
            varied
        );
    }
    let providers = [
        contract::shapes::ProviderFailure {
            name: "fake".into(),
            status: Some(401),
            message: "bad key".into(),
        },
        contract::shapes::ProviderFailure {
            name: "other".into(),
            status: Some(401),
            message: "bad key".into(),
        },
        contract::shapes::ProviderFailure {
            name: "fake".into(),
            status: Some(500),
            message: "bad key".into(),
        },
        contract::shapes::ProviderFailure {
            name: "fake".into(),
            status: None,
            message: "bad key".into(),
        },
        contract::shapes::ProviderFailure {
            name: "fake".into(),
            status: Some(401),
            message: "other".into(),
        },
    ];
    let error = ErrorLine {
        code: contract::ErrorCode::IoFailed,
        message: "read failed",
        provider: Some(&providers[0]),
        flat: false,
    };
    slot_changed!(
        "every_error_line_field_is_in_the_key: slot",
        "error_line",
        "reply",
        Input::ErrorLine(error.clone())
    );
    for (field, varied) in [
        (
            "code",
            ErrorLine {
                code: contract::ErrorCode::AuthenticationFailed,
                ..error.clone()
            },
        ),
        (
            "message",
            ErrorLine {
                message: "changed",
                ..error.clone()
            },
        ),
        (
            "provider missing",
            ErrorLine {
                provider: None,
                ..error.clone()
            },
        ),
        (
            "flat",
            ErrorLine {
                flat: true,
                ..error.clone()
            },
        ),
        (
            "provider name",
            ErrorLine {
                provider: Some(&providers[1]),
                ..error.clone()
            },
        ),
        (
            "provider status",
            ErrorLine {
                provider: Some(&providers[2]),
                ..error.clone()
            },
        ),
        (
            "provider status missing",
            ErrorLine {
                provider: Some(&providers[3]),
                ..error.clone()
            },
        ),
        (
            "provider message",
            ErrorLine {
                provider: Some(&providers[4]),
                ..error.clone()
            },
        ),
    ] {
        input_case!(
            ["every_error_line_field_is_in_the_key: ", field].concat(),
            "error_line",
            ErrorLine,
            error.clone(),
            varied
        );
    }
    let notice = Notice {
        code: "io_failed",
        text: "read failed",
        flat: false,
    };
    slot_changed!(
        "every_notice_field_is_in_the_key: slot",
        "notice",
        "reply",
        Input::Notice(notice.clone())
    );
    for (field, varied) in [
        (
            "code",
            Notice {
                code: "hook_failed",
                ..notice.clone()
            },
        ),
        (
            "text",
            Notice {
                text: "changed",
                ..notice.clone()
            },
        ),
        (
            "flat",
            Notice {
                flat: true,
                ..notice.clone()
            },
        ),
    ] {
        input_case!(
            ["every_notice_field_is_in_the_key: ", field].concat(),
            "notice",
            Notice,
            notice.clone(),
            varied
        );
    }

    for case in cases {
        assert_eq!(
            case.base.key() != case.varied.key(),
            case.changes_key,
            "cache-key case: {}",
            case.name,
        );
    }
}

#[test]
fn an_empty_handle_fills_nothing() {
    assert!(Handle::default().get().is_none());
}

#[test]
fn a_set_renderer_is_what_get_returns() {
    use std::rc::Rc;
    let handle = Handle::create();
    assert!(handle.get().is_none());
    handle.set(Rc::new(Fake));
    assert!(handle.get().is_some());
    assert!(
        !handle
            .get()
            .expect("a renderer was set")
            .fills("ledger_row")
    );
}

#[test]
fn a_handle_on_another_thread_draws_built_in() {
    use std::rc::Rc;
    // The install lives on the thread that created it: resolving the
    // same handle elsewhere finds nothing, so the row falls back to
    // its built-in renderer without calling anything.
    let handle = Handle::create();
    handle.set(Rc::new(Fake));
    assert!(handle.get().is_some());
    // The install stays on this thread: resolving it elsewhere finds
    // nothing and never panics, so the row falls back to built-in.
    std::thread::spawn(move || assert!(handle.get().is_none()))
        .join()
        .expect("resolving a handle never panics");
    assert!(handle.get().is_some());
}

/// What the shared slot fake answers a render with.
#[derive(Debug, Clone)]
pub(crate) enum SlotScript {
    /// These lines.
    Replace(Vec<Vec<RawSpan>>),
    /// This failure.
    Fail {
        /// The failure family.
        kind: FailureKind,
        /// The Lua error, or what the spans got wrong.
        message: String,
    },
    /// The built-in at the width less `trim`, with these lines first.
    Decorate {
        /// The badge lines drawn before the built-in's.
        badge: Vec<Vec<RawSpan>>,
        /// The badge's cells, kept from the built-in's width.
        trim: u16,
    },
    /// Appends this span to the built-in's first line, preserving its row count.
    AppendFirst(String),
}

impl Default for SlotScript {
    fn default() -> Self {
        Self::Replace(vec![vec![raw("X")]])
    }
}

/// A plain span of `text`.
pub(crate) fn raw(text: &str) -> RawSpan {
    RawSpan {
        text: text.to_owned(),
        ..RawSpan::default()
    }
}

/// A test span that claims one click id.
pub(crate) fn click_span(text: &str, id: &str) -> RawSpan {
    RawSpan {
        text: text.to_owned(),
        click: Some(id.to_owned()),
        ..RawSpan::default()
    }
}

/// A test renderer for named slots: what it fills, what it saw, and
/// what it answers. It records only owned strings, never the input.
#[derive(Debug, Default)]
pub(crate) struct SlotRenderer {
    /// The slots it fills.
    pub(crate) fills: RefCell<Vec<String>>,
    /// The session, slot and width of every render call, in order.
    pub(crate) calls: RefCell<Vec<(Option<String>, String, u16)>>,
    /// The width of every built-in call, in order.
    pub(crate) builtins: RefCell<Vec<u16>>,
    /// What it answers.
    pub(crate) script: RefCell<SlotScript>,
    /// The home inputs it saw, when that slot is invoked.
    pub(crate) home_inputs: RefCell<Vec<serde_json::Value>>,
    /// The layout inputs it saw.
    pub(crate) layout_inputs: RefCell<Vec<LayoutInput>>,
    /// The map the layout slot returns.
    pub(crate) layout: RefCell<Option<Vec<(Region, RawRect)>>>,
    /// Whether the layout slot returns the built-in map.
    pub(crate) layout_builtin: Cell<bool>,
}

impl SlotRenderer {
    /// A renderer filling `slots`, answering `script`.
    pub(crate) fn filling(slots: &[&str], script: SlotScript) -> Self {
        Self {
            fills: RefCell::new(slots.iter().map(|slot| slot.to_string()).collect()),
            calls: RefCell::new(Vec::new()),
            builtins: RefCell::new(Vec::new()),
            script: RefCell::new(script),
            home_inputs: RefCell::new(Vec::new()),
            layout_inputs: RefCell::new(Vec::new()),
            layout: RefCell::new(None),
            layout_builtin: Cell::new(false),
        }
    }
}

impl Renderer for SlotRenderer {
    fn name(&self) -> &str {
        "slot-test"
    }

    fn fills(&self, slot: &str) -> bool {
        self.fills.borrow().iter().any(|filled| filled == slot)
    }

    fn render(
        &self,
        ctx: &SessionCtx,
        slot: &str,
        input: &Input<'_>,
        width: u16,
        builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        if slot == "home"
            && let Input::Home(home) = input
        {
            self.home_inputs.borrow_mut().push(home.value.clone());
        }
        decide(self.name(), || -> Result<Vec<Vec<RawSpan>>, Failure> {
            self.calls.borrow_mut().push((
                ctx.session_id.clone().map(|id| id.0),
                slot.to_owned(),
                width,
            ));
            match self.script.borrow().clone() {
                SlotScript::Replace(lines) => Ok(lines),
                SlotScript::Fail { kind, message } => Err(Failure {
                    kind,
                    extension: self.name().to_owned(),
                    message,
                }),
                SlotScript::Decorate { badge, trim } => {
                    let at = width.saturating_sub(trim);
                    self.builtins.borrow_mut().push(at);
                    let mut lines = builtin(input, at);
                    lines.splice(0..0, badge);
                    Ok(lines)
                }
                SlotScript::AppendFirst(text) => {
                    self.builtins.borrow_mut().push(width);
                    let mut lines = builtin(input, width);
                    if let Some(first) = lines.first_mut() {
                        first.push(raw(&text));
                    }
                    Ok(lines)
                }
            }
        })
    }

    fn render_layout(
        &self,
        _ctx: &SessionCtx,
        input: &LayoutInput,
        builtin: &dyn Fn(&LayoutInput) -> Vec<(Region, RawRect)>,
    ) -> Decision<Vec<(Region, RawRect)>> {
        self.layout_inputs.borrow_mut().push(input.clone());
        Decision::Draw {
            extension: self.name().into(),
            lines: if self.layout_builtin.get() {
                builtin(input)
            } else {
                self.layout.borrow().clone().unwrap_or_default()
            },
        }
    }
}

/// An animated test renderer: fills one slot at its interval, drawing
/// its label with the frame it drew, and stopping when told. The seam
/// calls it with frame 0 first and plus one per due tick.
#[derive(Debug)]
pub(crate) struct AnimatedRenderer {
    /// The slot it fills.
    pub(crate) slot: String,
    /// Its effective animation interval.
    pub(crate) interval: std::time::Duration,
    /// Lines drawn per frame.
    pub(crate) rows: usize,
    /// Whether each frame adds one line.
    grow: bool,
    /// The frames it drew, in order.
    pub(crate) frames: RefCell<Vec<u64>>,
    /// The wall time each drawn frame carried, in order.
    pub(crate) nows: RefCell<Vec<u64>>,
    /// When set, it answers `{ lines, animate = false }`: draws once,
    /// then stops until its input changes.
    pub(crate) stop: Cell<bool>,
}

impl AnimatedRenderer {
    /// A renderer filling `slot` at `interval`, drawing `rows` lines a
    /// frame.
    pub(crate) fn filling(slot: &str, interval: std::time::Duration, rows: usize) -> Self {
        Self {
            slot: slot.to_owned(),
            interval,
            rows: rows.max(1),
            grow: false,
            frames: RefCell::new(Vec::new()),
            nows: RefCell::new(Vec::new()),
            stop: Cell::new(false),
        }
    }

    /// A renderer whose frame `n` draws `rows + n` lines.
    pub(crate) fn growing(slot: &str, interval: std::time::Duration, rows: usize) -> Self {
        let mut renderer = Self::filling(slot, interval, rows);
        renderer.grow = true;
        renderer
    }
}

impl Renderer for AnimatedRenderer {
    fn name(&self) -> &str {
        "animated-test"
    }

    fn fills(&self, slot: &str) -> bool {
        self.slot == slot
    }

    fn render(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &Input<'_>,
        _width: u16,
        _builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision {
        // The still form, without a frame: the schedule always calls
        // through `render_animated`, so this records nothing.
        Decision::Draw {
            extension: self.name().into(),
            lines: vec![vec![raw("anim-still")]],
        }
    }

    fn animate_interval(&self, _ctx: &SessionCtx, _slot: &str) -> Option<std::time::Duration> {
        Some(self.interval)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the frame and its wall time travel with the draw context"
    )]
    fn render_animated(
        &self,
        _ctx: &SessionCtx,
        _slot: &str,
        _input: &Input<'_>,
        _width: u16,
        frame: u64,
        now: u64,
        _builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> (Decision, bool) {
        self.frames.borrow_mut().push(frame);
        self.nows.borrow_mut().push(now);
        let rows = self.rows.saturating_add(if self.grow {
            usize::try_from(frame).unwrap_or(usize::MAX)
        } else {
            0
        });
        let lines = (0..rows)
            .map(|row| vec![raw(&format!("anim{frame}-{row}"))])
            .collect();
        (
            Decision::Draw {
                extension: self.name().into(),
                lines,
            },
            !self.stop.get(),
        )
    }
}

/// A bound seam holding `fake` on page 0 with the frame wall time
/// `now`, sharing `cache`.
fn animated_bound(
    fake: &std::rc::Rc<AnimatedRenderer>,
    cache: &std::sync::Arc<super::cache::Cache>,
    now: Option<u64>,
) -> super::Bound {
    let handle = Handle::create();
    handle.set(std::rc::Rc::clone(fake) as std::rc::Rc<dyn Renderer>);
    super::Bound {
        handle,
        cache: std::sync::Arc::clone(cache),
        page: super::cache::PageKey {
            session: contract::SessionId("s".into()),
            index: 0,
        },
        ctx: SessionCtx {
            session_id: Some(contract::SessionId("s".into())),
            halves: None,
        },
        flat: false,
        now,
    }
}

/// A seam holding `fake` on page `index` with session `session`: flat
/// draws drop every style.
pub(crate) fn seam(
    fake: &std::rc::Rc<SlotRenderer>,
    session: &str,
    index: usize,
    flat: bool,
) -> super::Bound {
    use std::rc::Rc;
    let handle = Handle::create();
    handle.set(Rc::clone(fake) as Rc<dyn Renderer>);
    let ext = Ext {
        handle,
        cache: std::sync::Arc::new(super::cache::Cache::default()),
        flat,
        wall_ms: None,
    };
    ext.bind(
        super::cache::PageKey {
            session: contract::SessionId(session.into()),
            index,
        },
        SessionCtx {
            session_id: Some(contract::SessionId(session.into())),
            halves: None,
        },
    )
}

/// A thinking-line input for an ended thought.
pub(crate) fn thought(text: &str) -> ThinkingLine<'_> {
    ThinkingLine {
        text,
        started: 1,
        ended: Some(2),
        open: false,
        flat: false,
    }
}

/// A card input holding one reply entry: the key tests vary it field
/// by field.
fn card() -> TurnCard<'static> {
    use super::{
        CardPrompt, TurnAnswers, TurnAside, TurnBand, TurnBandState, TurnCall, TurnEntry,
        TurnFailed, TurnGroup, TurnSection, TurnSizes, TurnStreaming, TurnThought,
    };
    TurnCard {
        prompts: vec![CardPrompt {
            text: "go",
            images: vec![PromptImage {
                path: "a.png",
                width: 10,
                height: 8,
            }],
        }],
        entries: vec![
            TurnEntry::Reply { text: "ok" },
            TurnEntry::Steer {
                text: "wait",
                images: Vec::new(),
                ts: 1,
            },
            TurnEntry::Group(TurnGroup {
                first: 1,
                last: 2,
                state: TurnGroupState::Running,
                open: false,
                sections: vec![TurnSection {
                    step: 3,
                    thoughts: vec![TurnThought {
                        text: "plan",
                        started: 4,
                        ended: Some(5),
                        open: false,
                    }],
                    calls: vec![TurnCall {
                        changed_by: None,
                        name: "read",
                        arguments: &serde_json::Value::Null,
                        state: CallState::Completed(TurnCallResult {
                            exit: None,
                            duration_ms: None,
                            lines: 1,
                            changes: &[],
                            output: "done",
                            content: "done",
                            images: Vec::new(),
                        }),
                        answer: None,
                        recipient: None,
                        open: false,
                        asking: false,
                    }],
                    failed: vec![TurnFailed {
                        code: "rate_limited",
                        attempt: 1,
                    }],
                }],
                streaming: vec![TurnStreaming {
                    message: "m",
                    index: 0,
                    name: None,
                    text: "arg",
                }],
            }),
            TurnEntry::Aside(TurnAside::Warning { message: "down" }),
            TurnEntry::Band(TurnBand {
                trigger: "automatic",
                ts: 6,
                state: TurnBandState::Done(TurnSizes {
                    before: 7,
                    after: None,
                }),
            }),
            TurnEntry::Answers(TurnAnswers::Given {
                parts: vec![super::TurnAnswerPart {
                    header: "Base",
                    disposition: AnswerDisposition::Answered { text: "main" },
                }],
                note: None,
                ts: 8,
            }),
        ],
        started: 1,
        calls: 0,
        usage: contract::shapes::Usage {
            tokens: contract::shapes::Tokens {
                input: 0,
                cache_read: 0,
                cache_write: std::collections::BTreeMap::new(),
                output: 0,
            },
            cost: None,
            subscription_cost: 0.0,
        },
        state: TurnCardState::Running,
        flat: false,
    }
}

fn card_group<'a, 'x>(card: &'a mut TurnCard<'x>) -> &'a mut super::TurnGroup<'x>
where
    'x: 'a,
{
    use super::TurnEntry;
    let TurnEntry::Group(group) = &mut card.entries[2] else {
        panic!("the third entry stays a group");
    };
    group
}

/// The base card's first group call: still Completed, so its result is
/// the part of the key the result-field cases vary.
fn card_result<'a, 'x>(card: &'a mut TurnCard<'x>) -> &'a mut TurnCallResult<'x>
where
    'x: 'a,
{
    use super::{CallState, TurnEntry};
    let TurnEntry::Group(group) = &mut card.entries[2] else {
        panic!("the third entry stays a group");
    };
    let CallState::Completed(result) = &mut group.sections[0].calls[0].state else {
        panic!("the base call stays completed");
    };
    result
}

/// A group line with no nested rows: the key tests flip each scalar
/// and add one nested row each.
fn group_line(running: bool) -> super::GroupLine<'static> {
    super::GroupLine {
        running,
        calls: Vec::new(),
        streaming: Vec::new(),
        thoughts: Vec::new(),
        failed: Vec::new(),
        first: 1,
        last: 2,
        open: false,
        flat: false,
    }
}

fn group_call(name: &'static str) -> super::TurnCall<'static> {
    super::TurnCall {
        changed_by: None,
        name,
        arguments: &serde_json::Value::Null,
        state: CallState::Completed(TurnCallResult {
            exit: None,
            duration_ms: None,
            lines: 0,
            changes: &[],
            output: "",
            content: "",
            images: Vec::new(),
        }),
        answer: None,
        recipient: None,
        open: false,
        asking: false,
    }
}

#[test]
fn a_still_renderer_animates_nothing() {
    let fake = Fake;
    let ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    assert_eq!(fake.animate_interval(&ctx, "ledger_row"), None);
    let base = base();
    let row = base_row(&base);
    let input = Input::LedgerRow(row);
    let (decision, continues) = fake.render_animated(
        &SessionCtx {
            session_id: None,
            halves: None,
        },
        "ledger_row",
        &input,
        80,
        3,
        1_000,
        &|_, _| Vec::new(),
    );
    // The default draws the still render and continues.
    assert!(matches!(decision, Decision::Fail(_)));
    assert!(continues);
}

#[test]
fn an_animated_renderer_draws_its_frame_and_reports_its_interval() {
    use std::time::Duration;
    let fake = AnimatedRenderer::filling("ledger_row", Duration::from_millis(500), 2);
    let interval_ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    assert_eq!(
        fake.animate_interval(&interval_ctx, "ledger_row"),
        Some(Duration::from_millis(500))
    );
    assert!(fake.fills("ledger_row"));
    assert!(!fake.fills("notice"));
    let base = base();
    let row = base_row(&base);
    let input = Input::LedgerRow(row);
    let ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    let (decision, continues) =
        fake.render_animated(&ctx, "ledger_row", &input, 80, 7, 1_000, &|_, _| Vec::new());
    assert!(continues);
    let Decision::Draw { extension, lines } = decision else {
        panic!("expected drawn lines, got {decision:?}");
    };
    assert_eq!(extension, "animated-test");
    assert_eq!(fake.frames.borrow().clone(), vec![7]); // `docs/tui.md`, "Animation": the frame reaches the renderer in its input.
    assert_eq!(fake.nows.borrow().clone(), vec![1_000]);
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0][0].text, "anim7-0");
    assert_eq!(lines[1][0].text, "anim7-1");
}

#[test]
fn a_stopped_animated_renderer_draws_once() {
    use std::time::Duration;
    let fake = AnimatedRenderer::filling("notice", Duration::from_millis(500), 1);
    fake.stop.set(true);
    let notice = Input::Notice(crate::ext::Notice {
        code: "io_failed",
        text: "x",
        flat: false,
    });
    let ctx = SessionCtx {
        session_id: None,
        halves: None,
    };
    let (_, continues) =
        fake.render_animated(&ctx, "notice", &notice, 80, 2, 1_000, &|_, _| Vec::new());
    assert!(!continues);
    assert_eq!(fake.frames.borrow().clone(), vec![2]); // `docs/tui.md`, "Animation": the frame reaches the renderer in its input.
}

#[test]
fn an_animated_row_without_wall_time_draws_builtin() {
    crate::work::take();
    let fake = std::rc::Rc::new(AnimatedRenderer::filling(
        "ledger_row",
        std::time::Duration::from_millis(500),
        1,
    ));
    let cache = std::sync::Arc::new(super::cache::Cache::default());
    let bound = animated_bound(&fake, &cache, None);
    let rows = crate::rows::Rows::default().with_seam(bound);
    let base = base();
    let row = base_row(&base);
    let input = Input::LedgerRow(row);
    // Without the frame wall time there is no animated call: the slot
    // draws its built-in, invoking and memoizing nothing.
    assert!(
        rows.ext_lines("ledger_row", "animated-test", &input, 40, &|_, _| Vec::new(
        ))
        .is_none()
    );
    assert!(fake.frames.borrow().is_empty());
    assert!(cache.take_failures().is_empty());
    // The same input draws once the wall time exists.
    let bound = animated_bound(&fake, &cache, Some(1_000));
    let rows = crate::rows::Rows::default().with_seam(bound);
    let drawn = rows
        .ext_lines("ledger_row", "animated-test", &input, 40, &|_, _| {
            Vec::new()
        })
        .expect("frame 0 with wall time");
    assert_eq!(fake.frames.borrow().clone(), vec![0]);
    assert_eq!(fake.nows.borrow().clone(), vec![1_000]);
    assert_eq!(drawn.len(), 1);
}

#[test]
fn a_still_chrome_slot_draws_through_lines() {
    use std::rc::Rc;
    let fake = Rc::new(SlotRenderer::filling(
        &["working_line"],
        SlotScript::Replace(vec![vec![raw("working")]]),
    ));
    let bound = seam(&fake, "s", 0, false);
    let input = Input::WorkingLine(super::WorkingLine {
        started: Some(1),
        retry: None,
        flat: false,
    });
    let first = bound
        .slot_lines(
            super::SlotDraw::Paint,
            "working_line",
            &input,
            20,
            &|_, _| Vec::new(),
        )
        .expect("a still chrome line");
    assert_eq!(first.len(), 1);
    assert_eq!(fake.calls.borrow().len(), 1);
    // The width rides the still entry: a repeat hits.
    let second = bound
        .slot_lines(
            super::SlotDraw::Paint,
            "working_line",
            &input,
            20,
            &|_, _| Vec::new(),
        )
        .expect("a cached chrome line");
    assert_eq!(fake.calls.borrow().len(), 1);
    assert_eq!(second.len(), first.len());
}

#[test]
fn an_animated_chrome_count_promotes_its_paint() {
    use std::rc::Rc;
    let fake = Rc::new(AnimatedRenderer::filling(
        "working_line",
        std::time::Duration::from_millis(500),
        1,
    ));
    let cache = std::sync::Arc::new(super::cache::Cache::default());
    let bound = animated_bound(&fake, &cache, Some(1_000));
    let t0 = fakes::clock::FakeClock::new().origin();
    cache.begin_anim_frame(Some(t0), false);
    let input = Input::WorkingLine(super::WorkingLine {
        started: Some(1),
        retry: None,
        flat: false,
    });
    // A cold count stores frame 0 with no animation state or mark.
    let counted = bound
        .slot_lines(
            super::SlotDraw::Count,
            "working_line",
            &input,
            20,
            &|_, _| Vec::new(),
        )
        .expect("counted frame 0");
    assert_eq!(fake.frames.borrow().clone(), vec![0]);
    assert_eq!(fake.nows.borrow().clone(), vec![1_000]);
    assert!(cache.anim_dues().is_empty());
    // The paint promotes the stored frame 0 instead of calling again.
    let painted = bound
        .slot_lines(
            super::SlotDraw::Paint,
            "working_line",
            &input,
            20,
            &|_, _| Vec::new(),
        )
        .expect("painted frame 0");
    assert_eq!(fake.frames.borrow().clone(), vec![0]);
    assert_eq!(painted.len(), counted.len());
}

#[test]
fn an_animated_chrome_slot_without_wall_time_draws_builtin() {
    use std::rc::Rc;
    let fake = Rc::new(AnimatedRenderer::filling(
        "working_line",
        std::time::Duration::from_millis(500),
        1,
    ));
    let cache = std::sync::Arc::new(super::cache::Cache::default());
    let bound = animated_bound(&fake, &cache, None);
    let t0 = fakes::clock::FakeClock::new().origin();
    cache.begin_anim_frame(Some(t0), false);
    let input = Input::WorkingLine(super::WorkingLine {
        started: Some(1),
        retry: None,
        flat: false,
    });
    // Neither mode invokes without the wall time: no call and no memo.
    for mode in [super::SlotDraw::Count, super::SlotDraw::Paint] {
        assert!(
            bound
                .slot_lines(mode, "working_line", &input, 20, &|_, _| Vec::new())
                .is_none()
        );
    }
    assert!(fake.frames.borrow().is_empty());
    assert!(cache.take_failures().is_empty());
}

#[test]
fn a_scratch_seam_for_a_dropped_page_keeps_the_frame_wall_time() {
    use std::rc::Rc;
    // `window.rs` binds a dropped page's search and count draws through
    // a scratch cache sharing the resident install, flag and wall time.
    let installed = Rc::new(AnimatedRenderer::filling(
        "ledger_row",
        std::time::Duration::from_millis(500),
        1,
    ));
    let handle = Handle::create();
    handle.set(Rc::clone(&installed) as Rc<dyn Renderer>);
    let resident = Ext {
        handle,
        cache: std::sync::Arc::new(super::cache::Cache::default()),
        flat: false,
        wall_ms: Some(1_000),
    };
    let scratch = Ext {
        handle: resident.handle,
        cache: std::sync::Arc::new(resident.cache.scratch_sharing_pending()),
        flat: resident.flat,
        wall_ms: resident.wall_ms,
    };
    let bound = scratch.bind(
        super::cache::PageKey {
            session: contract::SessionId("s".into()),
            index: 0,
        },
        SessionCtx {
            session_id: Some(contract::SessionId("s".into())),
            halves: None,
        },
    );
    let rows = crate::rows::Rows::default().with_seam(bound);
    let base = base();
    let row = base_row(&base);
    let input = Input::LedgerRow(row);
    let drawn = rows
        .ext_lines("ledger_row", "animated-test", &input, 40, &|_, _| {
            Vec::new()
        })
        .expect("a scratch frame 0");
    assert_eq!(drawn.len(), 1);
    assert_eq!(installed.frames.borrow().clone(), vec![0]);
    assert_eq!(installed.nows.borrow().clone(), vec![1_000]);
}
