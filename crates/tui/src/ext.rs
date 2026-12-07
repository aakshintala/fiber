//! The renderer seam one slot draws through (`docs/tui.md`, "Extension seams").
//!
//! A slot's renderer draws what follows the slot's own chrome with the
//! width less that chrome, and returns lines of spans. `tui` owns the
//! trait and the span rules; `main` adapts the extensions VM to it, so
//! `tui` depends on no crate that holds the VM (`docs/architecture.md`,
//! "The call rules"). `tui` tests use a fake renderer.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::Rc;
use std::sync::Arc;

use crate::layout::Region;

pub(crate) mod cache;

pub mod anim;

use cache::Cache;
pub(crate) mod input;

pub use input::{
    AnswerDisposition, Answers, BranchName, CallState, Card, CardPrompt, ChangedFile, ChangedFiles,
    CompactionBand, Delegate, DelegatesCard, ErrorLine, GroupLine, Input, Job, JobsCard,
    LayoutInput, LedgerResult, LedgerRow, Notice, Prompt, PromptImage, QueuedImage, Quota,
    ReplyText, RowError, SessionCard, SessionContext, Spend, StatusRows, Steer, SteeringMessage,
    SteeringQueue, ThinkingLine, TurnAnswerPart, TurnAnswers, TurnAside, TurnBand, TurnBandState,
    TurnCall, TurnCallResult, TurnCard, TurnCardState, TurnEnded, TurnEntry, TurnError, TurnFailed,
    TurnGroup, TurnGroupState, TurnOrphan, TurnSection, TurnSizes, TurnStreaming, TurnThought,
    ValueInput, WidgetCard, WorkingLine, WorkingRetry,
};
pub use input::{Context, InputStatus};
pub(crate) mod spans;

/// The seam bound to one page's rows: the installed renderer, the
/// page's cache, the page, whether the screen reader drops every style
/// from the returned spans, and the frame wall time an animated call
/// carries beside its frame.
#[derive(Debug, Clone)]
pub(crate) struct Bound {
    /// The installed renderer's slot on this thread, if any.
    pub(crate) handle: Handle,
    /// The page's cache, shared with the paging window so entries drop
    /// with their page.
    pub(crate) cache: Arc<Cache>,
    /// The page these rows draw on.
    pub(crate) page: cache::PageKey,
    /// The drawn page's session-half snapshot.
    pub(crate) ctx: SessionCtx,
    /// The screen reader drops every style from the returned spans.
    pub(crate) flat: bool,
    /// The frame's wall time in Unix milliseconds; none where the loop
    /// never set one, so no animated call runs there.
    pub(crate) now: Option<u64>,
}

/// One immutable target in a draw-only panel: the id and exact label
/// returned by the built-in renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DrawOnlyChoice {
    /// The built-in target id.
    pub(crate) id: String,
    /// The exact text the target draws.
    pub(crate) label: String,
}

/// The documented JSON shape shared by draw-only choice tables.
pub(crate) fn draw_only_choices_value(choices: &[DrawOnlyChoice]) -> serde_json::Value {
    serde_json::Value::Array(
        choices
            .iter()
            .map(|choice| {
                serde_json::json!({
                    "id": &choice.id,
                    "label": &choice.label,
                })
            })
            .collect(),
    )
}

/// How a chrome slot draws: counting reserves rows without painting
/// them, and painting draws them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SlotDraw {
    /// Count the replacement lines through the closed path, even in an
    /// open frame: no animation state and no mark.
    Count,
    /// Paint the replacement lines through the open path, promoting a
    /// stored count result at the same width.
    Paint,
}

/// The renderer seam's shared state: what every page's rows draw
/// through. `Pages` owns one; `bind` hands each page's rows the seam
/// bound to that page. The handle is shared, so one install reaches
/// every page; each page keeps its own cache entries.
#[derive(Debug, Clone, Default)]
pub(crate) struct Ext {
    /// The installed renderer's slot on this thread, if any.
    pub(crate) handle: Handle,
    /// The pages' caches, one entry set per page.
    pub(crate) cache: Arc<Cache>,
    /// The screen reader drops every style from the returned spans.
    pub(crate) flat: bool,
    /// The frame's wall time in Unix milliseconds, set once per input
    /// and before the first frame; binds copy it onto the bound seam.
    pub(crate) wall_ms: Option<u64>,
}

impl Ext {
    /// The seam one page's rows draw through.
    pub(crate) fn bind(&self, page: cache::PageKey, ctx: SessionCtx) -> Bound {
        Bound {
            handle: self.handle,
            cache: Arc::clone(&self.cache),
            page,
            ctx,
            flat: self.flat,
            now: self.wall_ms,
        }
    }
}

/// The drawn session and its latest complete session-half map.
#[derive(Debug, Clone)]
pub struct SessionCtx {
    /// The session receiving the callback; none on home, which has no
    /// session, so no previous session's identity is reused and no
    /// empty or synthetic id is sent.
    pub session_id: Option<contract::SessionId>,
    /// None until `extensions_loaded` has been observed.
    pub halves: Option<BTreeMap<String, String>>,
}

/// A session half's observed identity.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SessionVersion {
    /// No event observed yet.
    Unseen,
    /// The received event omitted this extension.
    NotLoaded,
    /// The received version tag.
    Version(String),
}

/// The compatible contenders' selection for a slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SlotSelection {
    /// No compatible contender; try the catch-all.
    Absent,
    /// One selected extension.
    Draw {
        /// The winner's identity.
        extension: String,
    },
    /// A conflict; use the built-in without trying the catch-all.
    Suppressed,
}

/// A callback's failure family.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureKind {
    /// An item-local error or malformed spans.
    HookFailed,
    /// A timeout switched the VM off until reload.
    ExtensionFailed,
    /// A timeout already queued its user-facing extension failure notice.
    ExtensionFailedAlreadyReported,
}

/// One span of a returned line: `text` is required, everything else is
/// optional. `fg` and `bg` name one of the theme's colour roles; `link`
/// makes the span a link, opened on click; `click` names a click target
/// whose handlers a later ticket builds, so it draws as nothing here.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RawSpan {
    /// The span's text: no control character.
    pub text: String,
    /// The foreground role's name.
    pub fg: Option<String>,
    /// The background role's name.
    pub bg: Option<String>,
    /// Bold.
    pub bold: bool,
    /// Dim.
    pub dim: bool,
    /// Italic.
    pub italic: bool,
    /// Underlined.
    pub underline: bool,
    /// The link destination.
    pub link: Option<String>,
    /// The click target's id.
    pub click: Option<String>,
}

/// Why a renderer did not draw: the extension's error, or the wrong
/// shape its spans returned. The item falls back to its built-in row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    /// The notice family, preserved through caching.
    pub kind: FailureKind,
    /// The extension that failed.
    pub extension: String,
    /// The Lua error, or what the spans got wrong.
    pub message: String,
}

/// A renderer result carrying the actual extension's identity and output.
#[derive(Debug)]
pub enum Decision<T = Vec<Vec<RawSpan>>> {
    /// Validatable output from the selected extension.
    Draw {
        /// The extension that drew.
        extension: String,
        /// The extension's payload: rendered lines or placed regions.
        lines: T,
    },
    /// A defensive fallback when the session does not match.
    NotForSession {
        /// The extension.
        extension: String,
        /// Its client version.
        tui_version: String,
        /// The observed session-half identity.
        half: SessionVersion,
    },
    /// A typed callback failure.
    Fail(Failure),
}

/// One Lua-provided rectangle before the terminal validates and casts it.
pub type RawRect = contract::LayoutRect;

/// Builds terminal-thread renderers from current local files.
pub trait Load: Send + Sync {
    /// The replacement renderer (possibly empty) and load notices.
    fn load(&self) -> (Rc<dyn Renderer>, Vec<(String, String)>);
}

/// One input offered to the slot that currently has keyboard focus.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FocusedInput<'a> {
    /// A named key in the canonical grammar, such as `ctrl+o` or `esc`.
    Key(&'a str),
    /// Text typed into the focused slot.
    Text(&'a str),
    /// One whole bracketed paste, before the built-in input box edits it.
    Paste(&'a str),
}

/// Whether a whole-screen key binding handled its stroke: the single
/// outcome type across the renderer boundary (`docs/tui.md`, "Input and
/// focus"). A handled stroke runs nothing built in; any other value
/// falls through unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyOutcome {
    /// The binding handled the stroke: nothing built in runs for it.
    Handled,
    /// The binding did not handle the stroke: dispatch falls through.
    NotHandled,
}

/// One handler's result across the terminal renderer seam. Existing
/// renderers keep their boolean handling behavior; TUI extensions may
/// additionally open one registered view or overlay, or close the active
/// extension-owned surface.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HandlerResult {
    /// The handler's established handled/not-handled answer.
    Handled(bool),
    /// Open a same-extension view or overlay with its unchanged value.
    Open {
        /// The extension that registered the destination slot.
        extension: String,
        /// The full registered slot name, such as `view:inspector`.
        slot: String,
        /// The handler's value table, unchanged.
        value: serde_json::Value,
    },
    /// Close the active extension-owned surface from its own handler.
    Close {
        /// The extension whose own handler requested close.
        extension: String,
    },
}

impl From<KeyOutcome> for HandlerResult {
    fn from(outcome: KeyOutcome) -> Self {
        Self::Handled(outcome == KeyOutcome::Handled)
    }
}

/// One TUI extension slash command for the `/` list: the command, its
/// description, and the extension that registered it, which the merge
/// shows as the row's tag (`docs/extensions.md`, "Commands and
/// screens").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuiCommand {
    /// The command name as registered, spelling kept.
    pub name: String,
    /// The one-line description, empty when undeclared.
    pub description: String,
    /// The extension that registered it.
    pub extension: String,
}

/// One extension's drawing of a slot: whether it fills a slot name, and
/// the lines for one input. The terminal calls it on its own thread, and
/// the renderer makes no host call.
pub trait Renderer: std::fmt::Debug {
    /// The extension that draws: the fallback notice names it.
    fn name(&self) -> &str;
    /// Whether the extension fills exactly this slot name, such as
    /// `ledger_row:shell`.
    fn fills(&self, slot: &str) -> bool;
    /// Selects compatible contenders before cache lookup.
    fn fills_for(&self, _ctx: &SessionCtx, slot: &str) -> SlotSelection {
        if self.fills(slot) {
            SlotSelection::Draw {
                extension: self.name().to_owned(),
            }
        } else {
            SlotSelection::Absent
        }
    }
    /// Drains producer-deduplicated selection and callback notices.
    // Replacing the empty default with `vec![]` is behaviorally identical:
    // both construct a new empty vector, so no test can tell them apart.
    #[cfg_attr(false, mutants::skip)]
    fn take_pending(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// The selected half identity, absent for client-only renderers.
    fn half(&self, _ctx: &SessionCtx, _extension: &str) -> Option<String> {
        None
    }
    /// Lines for `slot`; `builtin` returns the built-in renderer's lines
    /// for any input, so an extension that only adds a badge decorates
    /// the built-in rather than drawing the row again.
    fn render(
        &self,
        ctx: &SessionCtx,
        slot: &str,
        input: &Input<'_>,
        width: u16,
        builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Decision;
    /// The `layout` slot's region map. Its builtin returns the terminal's
    /// complete built-in map, never lines.
    fn render_layout(
        &self,
        _ctx: &SessionCtx,
        _input: &LayoutInput,
        _builtin: &dyn Fn(&LayoutInput) -> Vec<(Region, RawRect)>,
    ) -> Decision<Vec<(Region, RawRect)>> {
        Decision::NotForSession {
            extension: String::new(),
            tui_version: String::new(),
            half: SessionVersion::Unseen,
        }
    }
    /// The slot's effective animation interval for the winning
    /// extension, if it animates (`docs/tui.md`, "Animation"). Still
    /// slots answer none, and keep the cached `render` path. The winner
    /// depends on the session, so the context selects it, exactly as
    /// `render` draws it.
    fn animate_interval(&self, _ctx: &SessionCtx, _slot: &str) -> Option<std::time::Duration> {
        None
    }
    /// Lines for `slot` at frame `frame` with the frame's wall time
    /// `now`, and whether the item keeps animating. The default draws
    /// the still `render` and continues, so a renderer without animation
    /// needs no new code.
    #[allow(
        clippy::too_many_arguments,
        reason = "the frame and its wall time travel with the draw context"
    )]
    fn render_animated(
        &self,
        ctx: &SessionCtx,
        slot: &str,
        input: &Input<'_>,
        width: u16,
        _frame: u64,
        _now: u64,
        builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> (Decision, bool) {
        (self.render(ctx, slot, input, width, builtin), true)
    }
    /// The winning action binding for `key`, a canonical key name, as its
    /// id and variant, for dispatch through the action's checked canonical
    /// event: `None` with no eligible action binding. `person_bound`
    /// names whether the live keyset holds the key for the person,
    /// deactivating the binding for this stroke. The default binds no key.
    fn key_action(
        &self,
        _ctx: &SessionCtx,
        _key: &str,
        _person_bound: bool,
    ) -> Option<(String, Option<String>)> {
        None
    }
    /// Whether the winning `run` binding for `key`, a canonical key name,
    /// handled the stroke. `person_bound` deactivates the binding for
    /// this stroke, as above. The default binds no key.
    fn run_key(&self, _ctx: &SessionCtx, _key: &str, _person_bound: bool) -> KeyOutcome {
        KeyOutcome::NotHandled
    }
    /// The result-bearing variant for handlers that can open a surface.
    /// The default preserves `run_key` implementors unchanged.
    fn run_key_result(&self, ctx: &SessionCtx, key: &str, person_bound: bool) -> HandlerResult {
        self.run_key(ctx, key, person_bound).into()
    }
    /// Whether the winning `on_key` handler for the focused `slot` handled
    /// `input` (`docs/tui.md`, "Input and focus"). The default handles no
    /// input, so renderers without focused handlers need no edit.
    fn on_key(&self, _ctx: &SessionCtx, _slot: &str, _input: FocusedInput<'_>) -> KeyOutcome {
        KeyOutcome::NotHandled
    }
    /// The result-bearing variant for an active extension surface. The
    /// default preserves `on_key` implementors unchanged.
    fn on_key_result(
        &self,
        ctx: &SessionCtx,
        slot: &str,
        input: FocusedInput<'_>,
    ) -> HandlerResult {
        self.on_key(ctx, slot, input).into()
    }
    /// Whether the winning `on_click` handler for `slot` handled the
    /// click with id `id` (`docs/tui.md`, "Input and focus"). The
    /// default draws no click target.
    fn on_click(&self, _ctx: &SessionCtx, _slot: &str, _id: &str) -> KeyOutcome {
        KeyOutcome::NotHandled
    }
    /// The result-bearing variant for an active extension surface. The
    /// default preserves `on_click` implementors unchanged.
    fn on_click_result(&self, ctx: &SessionCtx, slot: &str, id: &str) -> HandlerResult {
        self.on_click(ctx, slot, id).into()
    }
    /// Runs every loaded focus handler for the session on screen:
    /// `session_id` when a session is on screen, none on home. The
    /// return is ignored and notices travel via `take_pending`
    /// (`docs/tui.md`, "Input and focus"). The default draws nothing
    /// and notices nothing, so renderers without focus handlers need
    /// no edit.
    fn on_focus(&self, _ctx: &SessionCtx) {}
    /// The eligible slash commands for the `/` list, in final-name
    /// order (`docs/extensions.md`, "Commands and screens"). The
    /// default registers no command.
    // The default is an empty list either way: `vec![]` changes no behaviour a consumer sees.
    #[cfg_attr(false, mutants::skip)]
    fn tui_commands(&self, _ctx: &SessionCtx) -> Vec<TuiCommand> {
        Vec::new()
    }
    /// Whether the winning command for `name` handled its `args`: a
    /// handled command runs nothing built in and no driver command for
    /// the stroke. The default registers no command.
    fn run_tui_command(&self, _ctx: &SessionCtx, _name: &str, _args: &str) -> KeyOutcome {
        KeyOutcome::NotHandled
    }
    /// The result-bearing variant for TUI commands that can open a view
    /// or overlay. The default preserves `run_tui_command` implementors.
    fn run_tui_command_result(&self, ctx: &SessionCtx, name: &str, args: &str) -> HandlerResult {
        self.run_tui_command(ctx, name, args).into()
    }
}

impl Bound {
    /// The bound renderer's `notice` lines for one notice: `None`
    /// without an installed renderer, without a winner, or when the
    /// renderer misses or fails, so the row falls back to built-in.
    /// `extension_failed` always draws built-in. A renderer returning
    /// no lines hides the notice instead; rows, counts and the overlay
    /// share the one cached lookup, so each distinct notice calls the
    /// renderer once (`docs/tui.md`, "How a TUI extension runs"). An
    /// animated renderer draws through the animation schedule under the
    /// notice instance, while the public input stays its code and text.
    pub(crate) fn notice_lines(
        &self,
        id: usize,
        code: &str,
        text: &str,
        width: u16,
    ) -> Option<Arc<Vec<spans::FittedLine>>> {
        if code == "extension_failed" {
            return None;
        }
        let renderer = self.handle.get()?;
        let selected = renderer.fills_for(&self.ctx, "notice");
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        let SlotSelection::Draw { extension } = selected else {
            return None;
        };
        let input = Input::Notice(Notice {
            code,
            text,
            flat: self.flat,
        });
        let half = renderer.half(&self.ctx, &extension);
        let builtin = |input: &Input<'_>, at: u16| {
            let Input::Notice(notice) = input else {
                return Vec::new();
            };
            crate::view::notice_rows::builtin_spans(notice.code, notice.text, at as usize)
        };
        let fitted = match renderer.animate_interval(&self.ctx, "notice") {
            Some(interval) => {
                // Without the frame wall time there is no animated call:
                // the slot draws its built-in, invoking and memoizing
                // nothing.
                let now = self.now?;
                self.cache.lines_animated_notice(
                    id,
                    &extension,
                    half,
                    &input,
                    width,
                    interval,
                    |frame| {
                        renderer.render_animated(
                            &self.ctx, "notice", &input, width, frame, now, &builtin,
                        )
                    },
                )
            }
            None => self.cache.lines(
                self.page.clone(),
                "notice",
                &extension,
                half,
                &input,
                width,
                || renderer.render(&self.ctx, "notice", &input, width, &builtin),
            ),
        };
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        fitted
    }

    /// The bound renderer's complete layout region map, or `None` to use
    /// the built-in map. Invalid results fail atomically and are memoized.
    pub(crate) fn layout_regions(
        &self,
        input: &LayoutInput,
        builtin: &[(Region, RawRect)],
    ) -> Option<crate::layout::RegionMap> {
        let renderer = self.handle.get()?;
        let selected = renderer.fills_for(&self.ctx, "layout");
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        let SlotSelection::Draw { extension } = selected else {
            return None;
        };
        let half = renderer.half(&self.ctx, &extension);
        let regions = self
            .cache
            .layout_regions(self.page.clone(), &extension, half, input, || {
                renderer.render_layout(&self.ctx, input, &|_| builtin.to_vec())
            });
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        regions
    }

    /// The bound renderer's swapped-view `slot` lines, or `None` to
    /// draw the built-in body. `builtin` returns the frame's body rows.
    pub(crate) fn view_lines(
        &self,
        slot: &str,
        input: &ValueInput,
        width: u16,
        builtin_rows: &[Vec<RawSpan>],
    ) -> Option<Arc<Vec<spans::FittedLine>>> {
        let renderer = self.handle.get()?;
        let selected = renderer.fills_for(&self.ctx, slot);
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        let SlotSelection::Draw { extension } = selected else {
            return None;
        };
        let half = renderer.half(&self.ctx, &extension);
        let input = Input::View(input.clone());
        let fitted = self.cache.view_lines(
            self.page.clone(),
            slot,
            &extension,
            half,
            &input,
            width,
            builtin_rows,
            |builtin| renderer.render(&self.ctx, slot, &input, width, builtin),
        );
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        fitted
    }

    /// The bound renderer's chrome `slot` lines for `mode`: `None`
    /// without an installed renderer, without a winner, or when the item
    /// falls back to built-in, so the caller draws its built-in rows.
    /// `Count` enters the closed path even in an open frame, caching
    /// frame 0 with no animation state or mark; `Paint` draws through
    /// the open path, promoting a stored count result at the same width.
    /// An animated slot without the frame wall time draws built-in,
    /// invoking and memoizing nothing.
    pub(crate) fn slot_lines(
        &self,
        mode: SlotDraw,
        slot: &str,
        input: &Input<'_>,
        width: u16,
        builtin: &dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>,
    ) -> Option<Arc<Vec<spans::FittedLine>>> {
        let renderer = self.handle.get()?;
        let selected = renderer.fills_for(&self.ctx, slot);
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        let SlotSelection::Draw { extension } = selected else {
            return None;
        };
        let half = renderer.half(&self.ctx, &extension);
        let fitted = match renderer.animate_interval(&self.ctx, slot) {
            Some(interval) => {
                let now = self.now?;
                match mode {
                    SlotDraw::Count => self.cache.lines_animated_closed(
                        self.page.clone(),
                        slot,
                        &extension,
                        half,
                        input,
                        width,
                        |frame| {
                            renderer
                                .render_animated(&self.ctx, slot, input, width, frame, now, builtin)
                        },
                    ),
                    SlotDraw::Paint => self.cache.lines_animated_paint(
                        self.page.clone(),
                        slot,
                        &extension,
                        half,
                        input,
                        width,
                        interval,
                        |frame| {
                            renderer
                                .render_animated(&self.ctx, slot, input, width, frame, now, builtin)
                        },
                    ),
                }
            }
            None => self.cache.lines(
                self.page.clone(),
                slot,
                &extension,
                half,
                input,
                width,
                || renderer.render(&self.ctx, slot, input, width, builtin),
            ),
        };
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        fitted
    }

    /// The selected draw-only panel slot's validated replacement lines,
    /// or `None` when the terminal should draw the built-in panel.
    pub(crate) fn draw_only_lines(
        &self,
        slot: &str,
        input: &ValueInput,
        width: u16,
        builtin_rows: &[Vec<RawSpan>],
    ) -> Option<Arc<Vec<spans::FittedLine>>> {
        let input = match slot {
            "approval" => Input::Approval(input.clone()),
            "question_form" => Input::QuestionForm(input.clone()),
            "repository_offer" => Input::RepositoryOffer(input.clone()),
            _ => return None,
        };
        let renderer = self.handle.get()?;
        let selected = renderer.fills_for(&self.ctx, slot);
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        let SlotSelection::Draw { extension } = selected else {
            return None;
        };
        let half = renderer.half(&self.ctx, &extension);
        let fitted = self.cache.draw_only_lines(
            self.page.clone(),
            slot,
            &extension,
            half,
            &input,
            width,
            builtin_rows,
            |builtin| renderer.render(&self.ctx, slot, &input, width, builtin),
        );
        for queued in renderer.take_pending() {
            self.cache.queue_notice(queued);
        }
        fitted
    }
}

thread_local! {
    /// The installed renderers, one entry per install slot created on
    /// this thread. The Lua VM is not `Send` and runs on the terminal's
    /// thread, so `App` and `Pages` hold only the `Copy` slot below, and
    /// every entry stays on the thread that created it
    /// (`docs/architecture.md`, "The call rules").
    static SLOTS: RefCell<HashMap<u64, Option<Rc<dyn Renderer>>>> =
        RefCell::new(HashMap::new());
    /// The next install slot's id on this thread.
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
}

/// An installed renderer's slot: a plain integer, so `App` and `Pages`
/// stay `Send` while the renderer itself never leaves the terminal's
/// thread. A handle resolved on a thread without its install draws the
/// built-in row and does not panic.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Handle(Option<u64>);

impl Handle {
    /// A fresh install slot on this thread, empty until `set`.
    pub(crate) fn create() -> Self {
        let id = NEXT_ID.with(|next| {
            let id = next.get();
            next.set(id.saturating_add(1));
            id
        });
        SLOTS.with(|slots| {
            slots.borrow_mut().insert(id, None);
        });
        Self(Some(id))
    }

    /// Installs the renderer seen through this handle on this thread.
    /// No entry on this thread means no install: a handle created on
    /// another thread never installs there.
    pub(crate) fn set(self, renderer: Rc<dyn Renderer>) {
        let Some(id) = self.0 else {
            return;
        };
        SLOTS.with(|slots| {
            if let Ok(mut slots) = slots.try_borrow_mut()
                && let Some(entry) = slots.get_mut(&id)
            {
                *entry = Some(renderer);
            }
        });
    }

    /// The renderer installed through this handle on this thread, if
    /// any. None for no handle, for a thread without the entry, or
    /// while the install is empty. A failed borrow reads as none, so a
    /// renderer that calls back into the cache never panics here.
    pub(crate) fn get(self) -> Option<Rc<dyn Renderer>> {
        let id = self.0?;
        SLOTS.with(|slots| slots.try_borrow().ok()?.get(&id)?.clone())
    }
}

#[cfg(test)]
#[path = "ext_tests.rs"]
pub(crate) mod tests;
