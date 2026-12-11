//! Page-qualified renderer entries, shared failure memo and pending notices.

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::anim::{AnimKey, effective_interval};
use super::spans::{self, FittedLine};
use super::{Decision, Failure, FailureKind, Input, LayoutInput, RawRect, RawSpan};
use crate::layout::{Region, RegionMap};
use crate::mouse::Target;
use crate::rows::Join;
use crate::turn::Row;
use ratatui::layout::Rect;

/// An extension click target's opaque identity: the interned
/// (session, extension, slot, click id) tuple's key. Copy so targets
/// stay Copy; only the cache mints keys, so an input event or a
/// handler cannot forge one (`docs/tui.md`, "Input and focus").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct ClickKey(u64);

/// What the cache interned a click key as: the tuple to dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ClickTarget {
    extension: String,
    slot: String,
    id: String,
}

/// The interning scope: the session the spans drew for, so a session
/// switch never reuses another session's key.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct ClickScope {
    session: contract::SessionId,
    extension: String,
    slot: String,
    id: String,
}

/// The click identity registry: the interner with its reverse lookup.
/// Keys are never reassigned, including after reload; clearing drops
/// the lookup authority, not the allocation counter.
#[derive(Debug, Default)]
struct ClickRegistry {
    next: u64,
    by_scope: HashMap<ClickScope, ClickKey>,
    by_key: HashMap<ClickKey, ClickTarget>,
}

impl ClickRegistry {
    /// The key for the tuple, minting a fresh one the first time: the
    /// same tuple keeps its key across redraws and cache hits.
    fn intern(
        &mut self,
        session: &contract::SessionId,
        extension: &str,
        slot: &str,
        id: &str,
    ) -> ClickKey {
        let scope = ClickScope {
            session: session.clone(),
            extension: extension.to_owned(),
            slot: slot.to_owned(),
            id: id.to_owned(),
        };
        if let Some(key) = self.by_scope.get(&scope) {
            return *key;
        }
        let key = ClickKey(self.next);
        self.next = self.next.saturating_add(1);
        self.by_scope.insert(scope, key);
        self.by_key.insert(
            key,
            ClickTarget {
                extension: extension.to_owned(),
                slot: slot.to_owned(),
                id: id.to_owned(),
            },
        );
        key
    }

    /// Drops the lookup authority, keeping the allocation counter: a
    /// minted key is never reassigned to another tuple.
    fn clear_authority(&mut self) {
        self.by_scope.clear();
        self.by_key.clear();
    }

    /// Keeps only the keys `live` still names: entries and painted
    /// stops that went away release their identities.
    fn retain(&mut self, live: &std::collections::HashSet<ClickKey>) {
        self.by_key.retain(|key, _| live.contains(key));
        self.by_scope.retain(|_, key| live.contains(key));
    }
}

/// One painted click stop's drawn text on one screen row.
#[derive(Debug, Clone)]
struct ClickFragment {
    /// The screen row the text drew on, for reading-order join.
    y: u16,
    /// How the row joins the one before.
    join: Join,
    /// The drawn text in the click's cells, decoration and pad
    /// excluded, trailing spaces dropped.
    text: String,
}

/// The last painted frame's click stops: each key's drawn fragments.
/// Rebuilt every frame; only stops the frame's targets still name
/// survive it.
#[derive(Debug, Default)]
struct ClickPainted {
    fragments: HashMap<ClickKey, Vec<ClickFragment>>,
}

impl ClickPainted {
    fn clear(&mut self) {
        self.fragments.clear();
    }
}

/// The drawn page, never a caller's current session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct PageKey {
    pub(crate) session: contract::SessionId,
    pub(crate) index: usize,
}

impl PageKey {
    /// The home notice key: the empty session with an index no page
    /// takes, so it never equals a real page key.
    pub(crate) fn home() -> Self {
        Self {
            session: contract::SessionId(String::new()),
            index: usize::MAX,
        }
    }
}

type FailKey = (PageKey, String, u64, String, Option<String>);
/// Ordinary entries by input and width: items file under no notice, a
/// notice's successful closed-draw lines under its instance, so pruning
/// that instance never touches item lines.
type EntryKey = (FailKey, Option<usize>, u16, Option<u64>);
type AnimEntries = HashMap<AnimKey, HashMap<u16, Arc<Vec<FittedLine>>>>;

/// One closed draw's stored result: the fitted lines at the frame they
/// drew, with whether the item continues. A later paint at the same
/// frame promotes the result instead of calling again.
#[derive(Debug, Clone)]
struct ClosedLines {
    /// The fitted lines the closed draw stored.
    lines: Arc<Vec<FittedLine>>,
    /// The frame the lines drew at: the stored frame, or 0.
    frame: u64,
    /// Whether the draw keeps animating.
    continues: bool,
}

/// Which draw the shared animated path takes: the frame decides, a
/// count forces the closed path, or a paint promotes a stored closed
/// result on the open path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DrawMode {
    /// The frame decides: open paint advances, a closed frame draws
    /// still.
    Auto,
    /// A count forces the closed path, even in an open frame.
    Count,
    /// A paint promotes a stored closed result at the drawn frame.
    Paint,
}

#[derive(Debug, Default)]
struct Pending {
    failures: Vec<(PageKey, String, Failure)>,
    notices: Vec<(String, String)>,
}

/// Successful entries are local; speculative draws share only failure state.
#[derive(Debug)]
pub(crate) struct Cache {
    entries: Mutex<HashMap<EntryKey, Arc<Vec<FittedLine>>>>,
    /// Validated layout maps, keyed by the complete slot input.
    layout_entries: Mutex<HashMap<EntryKey, RegionMap>>,
    /// Closed draws by input and width, with the frame they drew at and
    /// whether they continue: a count's frame-0 result, promoted by the
    /// paint that follows it at the same width.
    closed: Mutex<HashMap<EntryKey, ClosedLines>>,
    failed: Arc<Mutex<HashSet<FailKey>>>,
    pending: Arc<Mutex<Pending>>,
    owner: AtomicBool,
    anim: Mutex<AnimData>,
    /// The click identity registry, shared with scratch draws: one
    /// tuple keeps one key however many caches intern it. Only an
    /// owner drops lookup authority.
    clicks: Arc<Mutex<ClickRegistry>>,
    /// The last painted frame's click stops: each key's drawn text
    /// fragments. Per frame, never shared with scratch draws.
    painted: Mutex<ClickPainted>,
}

/// One animated item's schedule state: its drawn frame, when that frame
/// was drawn, its effective interval, and why it holds still, if it does.
/// A still item always has a stored entry to hit: stilling stores.
#[derive(Debug, Clone)]
struct AnimState {
    frame: u64,
    last: Instant,
    interval: Duration,
    kind: AnimKind,
}

/// Why an animated item holds still: the renderer stopped it until its
/// input changes, or reduced motion stilled it at frame 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AnimKind {
    /// Ticking: advances when due with paint in the previous frame.
    Active,
    /// `{ lines, animate = false }` drew: hits stored lines, never
    /// recalls, until the input changes.
    Stopped,
    /// Reduced motion stilled it at frame 0: reactivates at
    /// frame 1 when reduced motion turns off.
    Reduced,
}

/// The animation frame's bookkeeping: its time and reduced flag, the
/// items painted in this frame and the last, and their schedule states.
#[derive(Debug, Default)]
struct AnimData {
    at: Option<(Instant, bool)>,
    painted_this: HashSet<AnimKey>,
    painted_last: HashSet<AnimKey>,
    states: HashMap<AnimKey, AnimState>,
    /// Animated entries are grouped by item, so replacing a frame only
    /// touches that item's width variants.
    entries: AnimEntries,
    /// Last rendered-line count per item, for page recounts on change.
    line_counts: HashMap<AnimKey, usize>,
    /// Pages whose animated line count changed during paint.
    changed_pages: HashSet<PageKey>,
}

impl Default for Cache {
    fn default() -> Self {
        Self {
            entries: Mutex::default(),
            layout_entries: Mutex::default(),
            closed: Mutex::default(),
            failed: Arc::default(),
            pending: Arc::default(),
            owner: AtomicBool::new(true),
            anim: Mutex::default(),
            clicks: Arc::default(),
            painted: Mutex::default(),
        }
    }
}

impl Cache {
    /// A non-owning draw cache whose failures survive its disposal. The
    /// scratch draw shares identity allocation and lookup with its
    /// parent, but never the parent's painted-frame state.
    pub(crate) fn scratch_sharing_pending(&self) -> Self {
        Self {
            entries: Mutex::default(),
            layout_entries: Mutex::default(),
            closed: Mutex::default(),
            failed: Arc::clone(&self.failed),
            pending: Arc::clone(&self.pending),
            owner: AtomicBool::new(false),
            // A scratch draw never opens the animation frame, so its
            // schedule stays shut: closed draws render still.
            anim: Mutex::default(),
            clicks: Arc::clone(&self.clicks),
            painted: Mutex::default(),
        }
    }

    /// A landed copy gains authority to clear shared state on reload.
    pub(crate) fn promote(&self) {
        self.owner.store(true, Ordering::Relaxed);
    }

    /// Looks up only the selected winner and its output-relevant half identity.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key and callback describe one bound row"
    )]
    pub(crate) fn lines(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        call: impl FnOnce() -> Decision,
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, flat) = key_of(input, slot);
        let key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        if support::lock(&self.failed).contains(&key) {
            return None;
        }
        let entry = (key.clone(), None, width, None);
        if let Some(hit) = support::lock(&self.entries).get(&entry).cloned() {
            return Some(hit);
        }
        crate::work::add(|work| work.renderer_calls += 1);
        match call() {
            Decision::Draw {
                extension: actual,
                lines,
            } => {
                if actual != extension {
                    return None;
                }
                match spans::fit(&lines, width, flat) {
                    Ok(mut lines) => {
                        self.associate_clicks(&mut lines, &key.0.session, extension, slot);
                        let lines = Arc::new(lines);
                        support::lock(&self.entries).insert(entry, Arc::clone(&lines));
                        Some(lines)
                    }
                    Err(error) => {
                        self.fail(
                            key,
                            Failure {
                                kind: FailureKind::HookFailed,
                                extension: actual,
                                message: error.to_string(),
                            },
                        );
                        None
                    }
                }
            }
            Decision::Fail(failure) => {
                if failure.extension == extension {
                    self.fail(key, failure);
                }
                None
            }
            Decision::NotForSession { .. } => None,
        }
    }

    /// The view slot's cached lines. Entries from a renderer that calls
    /// `builtin` also include the built-in rows in their cache identity;
    /// replacement-only entries depend on the projected input alone.
    #[allow(
        clippy::too_many_arguments,
        reason = "the slot, projected input, built-in rows and renderer form one view draw"
    )]
    pub(crate) fn view_lines(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        builtin_rows: &[Vec<RawSpan>],
        call: impl FnOnce(&dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>) -> Decision,
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, flat) = key_of(input, slot);
        let key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        if support::lock(&self.failed).contains(&key) {
            return None;
        }
        let replacement_entry = (key.clone(), None, width, None);
        if let Some(hit) = support::lock(&self.entries)
            .get(&replacement_entry)
            .cloned()
        {
            return Some(hit);
        }
        let builtin_key = builtin_rows_key(builtin_rows);
        let decorated_entry = (key.clone(), None, width, Some(builtin_key));
        if let Some(hit) = support::lock(&self.entries).get(&decorated_entry).cloned() {
            return Some(hit);
        }

        crate::work::add(|work| work.renderer_calls += 1);
        let builtin_called = std::cell::Cell::new(false);
        let builtin = |_: &Input<'_>, _: u16| {
            builtin_called.set(true);
            builtin_rows.to_vec()
        };
        match call(&builtin) {
            Decision::Draw {
                extension: actual,
                lines,
            } => {
                if actual != extension {
                    return None;
                }
                if lines.len() != builtin_rows.len() {
                    self.fail(
                        key,
                        Failure {
                            kind: FailureKind::HookFailed,
                            extension: actual,
                            message: "view returned the wrong number of lines".to_owned(),
                        },
                    );
                    return None;
                }
                match spans::fit(&lines, width, flat) {
                    Ok(mut lines) => {
                        self.associate_clicks(&mut lines, &key.0.session, extension, slot);
                        let lines = Arc::new(lines);
                        let entry = if builtin_called.get() {
                            decorated_entry
                        } else {
                            replacement_entry
                        };
                        support::lock(&self.entries).insert(entry, Arc::clone(&lines));
                        Some(lines)
                    }
                    Err(error) => {
                        self.fail(
                            key,
                            Failure {
                                kind: FailureKind::HookFailed,
                                extension: actual,
                                message: error.to_string(),
                            },
                        );
                        None
                    }
                }
            }
            Decision::Fail(failure) => {
                if failure.extension == extension {
                    self.fail(key, failure);
                }
                None
            }
            Decision::NotForSession { .. } => None,
        }
    }

    /// The validated result of a draw-only panel slot. The slot may
    /// reorder its fixed choices, but every target id and label must occur
    /// exactly once and no other span may claim a click id.
    #[allow(
        clippy::too_many_arguments,
        reason = "the projected choices, builtin panel and renderer form one draw-only result"
    )]
    pub(crate) fn draw_only_lines(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        builtin_rows: &[Vec<RawSpan>],
        call: impl FnOnce(&dyn Fn(&Input<'_>, u16) -> Vec<Vec<RawSpan>>) -> Decision,
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, flat) = key_of(input, slot);
        let key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        if support::lock(&self.failed).contains(&key) {
            return None;
        }
        let builtin_key = builtin_rows_key(builtin_rows);
        let entry = (key.clone(), None, width, Some(builtin_key));
        if let Some(hit) = support::lock(&self.entries).get(&entry).cloned() {
            return Some(hit);
        }

        crate::work::add(|work| work.renderer_calls += 1);
        let builtin = |_: &Input<'_>, _: u16| builtin_rows.to_vec();
        match call(&builtin) {
            Decision::Draw {
                extension: actual,
                lines,
            } => {
                if actual != extension {
                    return None;
                }
                let shape_error = if lines.len() != builtin_rows.len() {
                    Some("draw-only slot returned the wrong number of lines".to_owned())
                } else {
                    draw_only_choice_error(&lines, input)
                };
                if let Some(message) = shape_error {
                    self.fail(
                        key,
                        Failure {
                            kind: FailureKind::HookFailed,
                            extension: actual,
                            message,
                        },
                    );
                    return None;
                }
                match spans::fit(&lines, width, flat) {
                    Ok(mut lines) => {
                        self.associate_clicks(&mut lines, &key.0.session, extension, slot);
                        let lines = Arc::new(lines);
                        support::lock(&self.entries).insert(entry, Arc::clone(&lines));
                        Some(lines)
                    }
                    Err(error) => {
                        self.fail(
                            key,
                            Failure {
                                kind: FailureKind::HookFailed,
                                extension: actual,
                                message: error.to_string(),
                            },
                        );
                        None
                    }
                }
            }
            Decision::Fail(failure) => {
                if failure.extension == extension {
                    self.fail(key, failure);
                }
                None
            }
            Decision::NotForSession { .. } => None,
        }
    }

    /// The validated result of the selected layout renderer, memoizing
    /// both a good map and a failure for its complete input.
    pub(crate) fn layout_regions(
        &self,
        page: PageKey,
        extension: &str,
        half: Option<String>,
        input: &LayoutInput,
        call: impl FnOnce() -> Decision<Vec<(Region, RawRect)>>,
    ) -> Option<RegionMap> {
        let key = (
            page,
            "layout".to_owned(),
            input.key("layout"),
            extension.to_owned(),
            half,
        );
        if support::lock(&self.failed).contains(&key) {
            return None;
        }
        let entry = (key.clone(), None, input.width, None);
        if let Some(hit) = support::lock(&self.layout_entries).get(&entry).copied() {
            return Some(hit);
        }
        crate::work::add(|work| work.renderer_calls += 1);
        match call() {
            Decision::Draw {
                extension: actual,
                lines: regions,
            } => {
                if actual != extension {
                    return None;
                }
                match validate_layout(input, &regions) {
                    Ok(regions) => {
                        support::lock(&self.layout_entries).insert(entry, regions);
                        Some(regions)
                    }
                    Err(message) => {
                        self.fail(
                            key,
                            Failure {
                                kind: FailureKind::HookFailed,
                                extension: actual,
                                message,
                            },
                        );
                        None
                    }
                }
            }
            Decision::Fail(failure) => {
                if failure.extension == extension {
                    self.fail(key, failure);
                }
                None
            }
            Decision::NotForSession { .. } => None,
        }
    }

    /// Opens the animation frame at `now`: paint draws advance, closed
    /// draws take the still path. `reduced` stills every painted item at
    /// frame 0. Called once per frame on the resident cache, before its
    /// conversation and notice paints.
    pub(crate) fn begin_anim_frame(&self, now: Option<Instant>, reduced: bool) {
        support::lock(&self.anim).at = now.map(|at| (at, reduced));
    }

    /// Marks `keys` painted this frame: only the paint pass calls this,
    /// once per frame, so dues and advancement follow painted rows.
    pub(crate) fn mark_painted(&self, keys: &[AnimKey]) {
        support::lock(&self.anim)
            .painted_this
            .extend(keys.iter().cloned());
    }

    /// The animated item's lines for one draw. An open frame advances an
    /// active item only with paint in the previous frame and its interval
    /// due; effective reduced motion stores a reduced still at 0, and a
    /// reactivation paints frame 1, unless the stilling draw declines to
    /// continue, which stays stopped instead. A stopped item hits its
    /// stored lines.
    /// A closed draw hits stored lines or caches a miss in the ordinary
    /// entries without changing animation state or marking. Failures use
    /// the memoized failure path and stop the item's animation until its
    /// input changes.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key, draw flags and callback describe one animated row"
    )]
    pub(crate) fn lines_animated(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        interval: Duration,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, input_flat) = key_of(input, slot);
        let key = AnimKey::new(page.clone(), slot, input_key, extension, half.clone());
        let fail_key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        self.lines_animated_with_key(
            key,
            fail_key,
            None,
            extension,
            input_flat,
            width,
            interval,
            DrawMode::Auto,
            call,
        )
    }

    /// The animated notice's lines for one draw: the item schedule with
    /// the notice instance qualifying the animation key, on the stable
    /// home page that never drops or recounts. The failure memo stays
    /// instance-free and page-stable, so a re-raised failure recalls
    /// nothing until its public input changes; successful closed-draw
    /// lines carry the instance and go with it.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key, draw flags and callback describe one animated row"
    )]
    pub(crate) fn lines_animated_notice(
        &self,
        id: usize,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        interval: Duration,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, input_flat) = key_of(input, "notice");
        let key = AnimKey::for_notice(
            PageKey::home(),
            "notice",
            input_key,
            extension,
            half.clone(),
            id,
        );
        let fail_key = (
            PageKey::home(),
            "notice".to_owned(),
            input_key,
            extension.to_owned(),
            half,
        );
        self.lines_animated_with_key(
            key,
            fail_key,
            Some(id),
            extension,
            input_flat,
            width,
            interval,
            DrawMode::Auto,
            call,
        )
    }

    /// A chrome count's lines for one draw: the shared closed path even
    /// in an open frame, caching the drawn frame with whether it
    /// continues, without animation state or mark. The paint that
    /// follows promotes the stored result at the same width.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key, draw flags and callback describe one animated row"
    )]
    pub(crate) fn lines_animated_closed(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, input_flat) = key_of(input, slot);
        let key = AnimKey::new(page.clone(), slot, input_key, extension, half.clone());
        let fail_key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        self.lines_animated_with_key(
            key,
            fail_key,
            None,
            extension,
            input_flat,
            width,
            // A count never schedules: the closed path ignores it.
            Duration::ZERO,
            DrawMode::Count,
            call,
        )
    }

    /// A chrome paint's lines for one draw: the open animated path, with
    /// a stored closed result at the drawn frame promoted instead of
    /// calling again. Later paints advance only painted items.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key, draw flags and callback describe one animated row"
    )]
    pub(crate) fn lines_animated_paint(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
        interval: Duration,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, input_flat) = key_of(input, slot);
        let key = AnimKey::new(page.clone(), slot, input_key, extension, half.clone());
        let fail_key = (page, slot.to_owned(), input_key, extension.to_owned(), half);
        self.lines_animated_with_key(
            key,
            fail_key,
            None,
            extension,
            input_flat,
            width,
            interval,
            DrawMode::Paint,
            call,
        )
    }

    /// The shared animated draw: the separately built animation, failure
    /// and closed-entry keys let notices qualify animation by instance
    /// while failures stay on public input. Item keys carry no notice,
    /// so item behavior is unchanged.
    #[allow(
        clippy::too_many_arguments,
        reason = "the keys, draw flags and callback describe one animated row"
    )]
    fn lines_animated_with_key(
        &self,
        key: AnimKey,
        fail_key: FailKey,
        notice_id: Option<usize>,
        extension: &str,
        flat: bool,
        width: u16,
        interval: Duration,
        mode: DrawMode,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        if support::lock(&self.failed).contains(&fail_key) {
            return None;
        }
        if mode == DrawMode::Count {
            // A count takes the closed path even in an open frame: no
            // animation state and no mark.
            return self.closed_draw(&fail_key, notice_id, &key, extension, flat, width, call);
        }
        let frame = support::lock(&self.anim).at;
        let Some((now, frame_reduced)) = frame else {
            return self.closed_draw(&fail_key, notice_id, &key, extension, flat, width, call);
        };
        let reduced = frame_reduced;
        let promote = mode == DrawMode::Paint;
        let (state, painted) = {
            let anim = support::lock(&self.anim);
            (
                anim.states.get(&key).cloned(),
                anim.painted_last.contains(&key),
            )
        };
        match state {
            None => {
                // A fresh item starts at frame 0, still under reduced. A
                // paint promotes the count's stored frame-0 result at
                // the same width instead of calling again.
                let frame = 0;
                let promoted = promote
                    .then(|| self.promoted(&(fail_key.clone(), notice_id, width, None), frame))
                    .flatten();
                let drawn = match promoted {
                    Some((lines, continues)) => (lines, continues),
                    None => {
                        self.draw_frame(&fail_key, &key, extension, flat, width, frame, call)?
                    }
                };
                // A fresh draw that declines to continue stays stopped,
                // even under reduced motion, so leaving reduced motion
                // recalls nothing.
                let kind = if drawn.1 {
                    if reduced {
                        AnimKind::Reduced
                    } else {
                        AnimKind::Active
                    }
                } else {
                    AnimKind::Stopped
                };
                self.set_anim(
                    &key,
                    AnimState {
                        frame,
                        last: now,
                        interval,
                        kind,
                    },
                );
                self.store_frame(&key, width, drawn.0, true)
            }
            Some(state) if state.kind == AnimKind::Active && reduced => {
                // Reduced motion stills at frame 0 at the next paint,
                // unless the draw declines to continue: then it stays
                // stopped, so leaving reduced motion recalls nothing.
                let drawn = self.draw_frame(&fail_key, &key, extension, flat, width, 0, call)?;
                self.set_anim(
                    &key,
                    AnimState {
                        frame: 0,
                        last: now,
                        interval,
                        kind: if drawn.1 {
                            AnimKind::Reduced
                        } else {
                            AnimKind::Stopped
                        },
                    },
                );
                self.store_frame(&key, width, drawn.0, true)
            }
            Some(state) if state.kind == AnimKind::Reduced && !reduced => {
                // Reactivation paints frame 1: the still form at 0
                // established the counter, which resumes.
                let drawn = self.draw_frame(&fail_key, &key, extension, flat, width, 1, call)?;
                self.set_anim(
                    &key,
                    AnimState {
                        frame: 1,
                        last: now,
                        interval,
                        kind: if drawn.1 {
                            AnimKind::Active
                        } else {
                            AnimKind::Stopped
                        },
                    },
                );
                self.store_frame(&key, width, drawn.0, true)
            }
            Some(state) => {
                let due = now
                    .checked_duration_since(state.last)
                    .is_some_and(|elapsed| elapsed >= effective_interval(state.interval));
                // A width miss with a stored closed result at the drawn
                // frame promotes it instead of advancing: the count and
                // paint of one frame must agree, even when the item is due.
                if promote
                    && self.stored_entry(&key, width).is_none()
                    && let Some((lines, _)) =
                        self.promoted(&(fail_key.clone(), notice_id, width, None), state.frame)
                {
                    self.store_frame(&key, width, lines, false)
                } else if state.kind == AnimKind::Active && painted && due {
                    let frame = state.frame.saturating_add(1);
                    let drawn =
                        self.draw_frame(&fail_key, &key, extension, flat, width, frame, call)?;
                    self.set_anim(
                        &key,
                        AnimState {
                            frame,
                            last: now,
                            interval,
                            kind: if drawn.1 {
                                AnimKind::Active
                            } else {
                                AnimKind::Stopped
                            },
                        },
                    );
                    self.store_frame(&key, width, drawn.0, true)
                } else if let Some(hit) = self.stored_entry(&key, width) {
                    Some(hit)
                } else {
                    // A width change or an early re-render reuses the
                    // stored frame with the counter, last, markers and
                    // due unchanged. A paint promotes the count's stored
                    // result at the same width and frame instead of
                    // calling again.
                    let promoted = promote
                        .then(|| {
                            self.promoted(&(fail_key.clone(), notice_id, width, None), state.frame)
                        })
                        .flatten();
                    let drawn = match promoted {
                        Some((lines, continues)) => (lines, continues),
                        None => self.draw_frame(
                            &fail_key,
                            &key,
                            extension,
                            flat,
                            width,
                            state.frame,
                            call,
                        )?,
                    };
                    self.store_frame(&key, width, drawn.0, false)
                }
            }
        }
    }

    /// A closed draw: hits stored animated lines, else calls at the
    /// stored frame or 0 and caches the result in the ordinary
    /// input-and-width entries, with no animation-state write or mark. A
    /// notice's closed lines file under its instance, so pruning the
    /// instance drops them; items file under no notice.
    #[allow(
        clippy::too_many_arguments,
        reason = "the keys, draw flags and callback describe one animated row"
    )]
    fn closed_draw(
        &self,
        fail_key: &FailKey,
        notice_id: Option<usize>,
        key: &AnimKey,
        extension: &str,
        flat: bool,
        width: u16,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<Arc<Vec<FittedLine>>> {
        if let Some(hit) = self.stored_entry(key, width) {
            return Some(hit);
        }
        let frame = support::lock(&self.anim)
            .states
            .get(key)
            .map(|state| state.frame);
        let entry = (fail_key.clone(), notice_id, width, None);
        if frame.is_none()
            && let Some(hit) = support::lock(&self.entries).get(&entry).cloned()
        {
            return Some(hit);
        }
        if let Some((lines, _)) = self.promoted(&entry, frame.unwrap_or(0)) {
            return Some(Arc::new(lines));
        }
        let drawn_at = frame.unwrap_or(0);
        let (lines, continues) =
            self.draw_frame(fail_key, key, extension, flat, width, drawn_at, call)?;
        let lines = Arc::new(lines);
        support::lock(&self.entries).insert(entry.clone(), Arc::clone(&lines));
        support::lock(&self.closed).insert(
            entry,
            ClosedLines {
                lines: Arc::clone(&lines),
                frame: drawn_at,
                continues,
            },
        );
        Some(lines)
    }

    /// A stored closed draw for `entry` at `frame`: its lines with
    /// whether the item continues. A paint promotes the result instead
    /// of calling again; any other frame draws fresh.
    fn promoted(&self, entry: &EntryKey, frame: u64) -> Option<(Vec<FittedLine>, bool)> {
        let closed = support::lock(&self.closed).get(entry).cloned()?;
        (closed.frame == frame).then(|| ((*closed.lines).clone(), closed.continues))
    }

    /// The animation dues of items painted this frame: each active one's
    /// last tick with its interval, for the wake fold. The fold asks each
    /// one's next frame at its last tick plus its interval. Rotates the
    /// painted sets and closes the frame. Production folds through
    /// [`Cache::anim_dues_live`]; this unfiltered seam is test-only.
    #[cfg(test)]
    pub(crate) fn anim_dues(&self) -> Vec<(Instant, Duration)> {
        self.dues_filtered(None)
    }

    /// The animation dues for the live notice set: like [`Cache::anim_dues`],
    /// but a painted notice no longer stacked contributes no due, so a
    /// notice expiring in the post-draw sweep arms no animation timer.
    /// Keys without a notice always count, so item dues never change.
    pub(crate) fn anim_dues_live(&self, live_ids: &[usize]) -> Vec<(Instant, Duration)> {
        self.dues_filtered(Some(live_ids))
    }

    /// Rotates the painted sets, closes the frame, and returns each
    /// active painted key's due, dropping notice keys outside `live`.
    fn dues_filtered(&self, live: Option<&[usize]>) -> Vec<(Instant, Duration)> {
        let mut anim = support::lock(&self.anim);
        let painted = std::mem::take(&mut anim.painted_this);
        anim.painted_last = painted.clone();
        if anim.at.take().is_none() {
            return Vec::new();
        }
        painted
            .into_iter()
            .filter_map(|key| {
                if let Some(live_ids) = live
                    && key.notice_id().is_some_and(|id| !live_ids.contains(&id))
                {
                    return None;
                }
                let state = anim.states.get(&key)?;
                (state.kind == AnimKind::Active).then_some((state.last, state.interval))
            })
            .collect()
    }

    /// Whether a painted animation changed a resident page's rendered
    /// line count since its last recount.
    pub(crate) fn has_changed_pages(&self) -> bool {
        !support::lock(&self.anim).changed_pages.is_empty()
    }

    /// Takes pages whose animated line count changed during paint.
    pub(crate) fn take_changed_pages(&self) -> Vec<PageKey> {
        support::lock(&self.anim).changed_pages.drain().collect()
    }

    /// The fitted lines stored for `key` at `width`, if any.
    fn stored_entry(&self, key: &AnimKey, width: u16) -> Option<Arc<Vec<FittedLine>>> {
        support::lock(&self.anim)
            .entries
            .get(key)?
            .get(&width)
            .cloned()
    }

    /// The stored animated lines for cache assertions. A miss reads as
    /// none; this test-only view never invokes or writes.
    #[cfg(test)]
    pub(crate) fn animated_lines(
        &self,
        page: PageKey,
        slot: &str,
        extension: &str,
        half: Option<String>,
        input: &Input<'_>,
        width: u16,
    ) -> Option<Arc<Vec<FittedLine>>> {
        let (input_key, _) = key_of(input, slot);
        let key = AnimKey::new(page, slot, input_key, extension, half);
        self.stored_entry(&key, width)
    }

    /// Calls the renderer at `frame` and fits its lines: the drawn lines
    /// with whether the item continues. A failure memoizes against the
    /// input and stops the item's animation, a miss draws nothing.
    /// Never stores and never marks: storing is the caller's.
    #[allow(
        clippy::too_many_arguments,
        reason = "the key, draw flags and callback describe one animated row"
    )]
    fn draw_frame(
        &self,
        fail_key: &FailKey,
        key: &AnimKey,
        extension: &str,
        flat: bool,
        width: u16,
        frame: u64,
        call: impl FnOnce(u64) -> (Decision, bool),
    ) -> Option<(Vec<FittedLine>, bool)> {
        crate::work::add(|work| work.renderer_calls += 1);
        match call(frame) {
            (
                Decision::Draw {
                    extension: actual,
                    lines,
                },
                continues,
            ) => {
                if actual != extension {
                    return None;
                }
                match spans::fit(&lines, width, flat) {
                    Ok(mut lines) => {
                        self.associate_clicks(
                            &mut lines,
                            &fail_key.0.session,
                            extension,
                            &fail_key.1,
                        );
                        Some((lines, continues))
                    }
                    Err(error) => {
                        self.fail(
                            fail_key.clone(),
                            Failure {
                                kind: FailureKind::HookFailed,
                                extension: actual,
                                message: error.to_string(),
                            },
                        );
                        self.drop_anim(key);
                        None
                    }
                }
            }
            (Decision::Fail(failure), _) => {
                if failure.extension == extension {
                    self.fail(fail_key.clone(), failure);
                }
                self.drop_anim(key);
                None
            }
            (Decision::NotForSession { .. }, _) => None,
        }
    }

    /// Tags `lines` with the animated item and stores them: a new frame
    /// evicts every older same-item entry at every width, so only the
    /// latest frame is kept. Returns the stored lines.
    fn store_frame(
        &self,
        key: &AnimKey,
        width: u16,
        lines: Vec<FittedLine>,
        new_frame: bool,
    ) -> Option<Arc<Vec<FittedLine>>> {
        let tagged = lines
            .into_iter()
            .map(|line| FittedLine {
                anim: Some(key.clone()),
                ..line
            })
            .collect::<Vec<_>>();
        let stored = Arc::new(tagged);
        let mut anim = support::lock(&self.anim);
        if new_frame {
            let count = stored.len();
            let changed = anim
                .line_counts
                .insert(key.clone(), count)
                .is_some_and(|previous| previous != count);
            if changed && key.page().index != usize::MAX {
                anim.changed_pages.insert(key.page().clone());
            }
            anim.entries.remove(key);
        }
        anim.entries
            .entry(key.clone())
            .or_default()
            .insert(width, Arc::clone(&stored));
        Some(stored)
    }

    /// Records the item's schedule state.
    fn set_anim(&self, key: &AnimKey, state: AnimState) {
        support::lock(&self.anim).states.insert(key.clone(), state);
    }

    /// Drops the item's schedule state: a failure stops its animation
    /// until its input changes.
    fn drop_anim(&self, key: &AnimKey) {
        support::lock(&self.anim).states.remove(key);
    }

    fn fail(&self, key: FailKey, failure: Failure) {
        if support::lock(&self.failed).insert(key.clone()) {
            support::lock(&self.pending)
                .failures
                .push((key.0, key.1, failure));
        }
    }

    /// Selection notices have no page lifetime and are already deduplicated.
    pub(crate) fn queue_notice(&self, notice: (String, String)) {
        support::lock(&self.pending).notices.push(notice);
    }

    /// Only displayed owners may prune shared failures for this exact page.
    pub(crate) fn drop_page(&self, page: PageKey) {
        support::lock(&self.entries).retain(|key, _| key.0.0 != page);
        support::lock(&self.layout_entries).retain(|key, _| key.0.0 != page);
        support::lock(&self.closed).retain(|key, _| key.0.0 != page);
        // Animation counters, entries and pending recounts drop with the
        // page: a returning item restarts at frame 0.
        let mut anim = support::lock(&self.anim);
        anim.entries.retain(|key, _| key.page() != &page);
        anim.states.retain(|key, _| key.page() != &page);
        anim.line_counts.retain(|key, _| key.page() != &page);
        anim.painted_this.retain(|key| key.page() != &page);
        anim.painted_last.retain(|key| key.page() != &page);
        anim.changed_pages.remove(&page);
        drop(anim);
        if self.owner.load(Ordering::Relaxed) {
            support::lock(&self.failed).retain(|key| key.0 != page);
            support::lock(&self.pending)
                .failures
                .retain(|(at, _, _)| *at != page);
        }
        // The prune scans every store, so the animation guard above is
        // already released: the mutex is not reentrant.
        self.prune_clicks();
    }

    /// Drops every per-notice store for instances outside `live_ids`:
    /// animation state, both painted sets, stored animated lines, line
    /// counts and instance-filed closed-draw lines. Item keys carry no
    /// notice and stay, as do instance-free failure memos. A stale state
    /// waits in an unrendered cache until that cache's next render, which
    /// prunes before painting, so pruned state is never painted or reused.
    pub(crate) fn retain_notices(&self, live_ids: &[usize]) {
        let live = |key: &AnimKey| match key.notice_id() {
            None => true,
            Some(id) => live_ids.contains(&id),
        };
        let before = self.stored_line_count();
        let mut anim = support::lock(&self.anim);
        anim.states.retain(|key, _| live(key));
        anim.painted_this.retain(|key| live(key));
        anim.painted_last.retain(|key| live(key));
        anim.entries.retain(|key, _| live(key));
        anim.line_counts.retain(|key, _| live(key));
        drop(anim);
        support::lock(&self.entries)
            .retain(|(_, notice_id, _, _), _| notice_id.is_none_or(|id| live_ids.contains(&id)));
        support::lock(&self.closed)
            .retain(|(_, notice_id, _, _), _| notice_id.is_none_or(|id| live_ids.contains(&id)));
        // The retain runs every frame: only a dropped instance pays the
        // registry scan.
        if self.stored_line_count() != before {
            self.prune_clicks();
        }
    }

    /// How many fitted lines the stores hold: the prune guard above
    /// reads it, not the lines.
    // `*` for the first `+` is behaviorally identical: every closed
    // entry pairs an entries entry under the same key (written together
    // in `closed_draw`, dropped together), so a retain drops as many of
    // each. With x dropped pairs and z dropped animated widths the `*`
    // sum moves by -x(entries + closed - x) - z, which vanishes exactly
    // when the `+` sum's -(2x + z) move vanishes, so no test can tell
    // them apart. The dropped-notice prune tests pin the other moves.
    #[cfg_attr(false, mutants::skip)]
    fn stored_line_count(&self) -> usize {
        support::lock(&self.entries).len()
            + support::lock(&self.closed).len()
            + support::lock(&self.anim)
                .entries
                .values()
                .map(|widths| widths.len())
                .sum::<usize>()
    }

    /// Whether any per-notice store retains `id`: animation state, either
    /// painted set, stored animated lines, line counts or closed-draw
    /// lines. A miss reads as none; this test-only view never invokes.
    #[cfg(test)]
    pub(crate) fn has_notice_state(&self, id: usize) -> bool {
        let anim = support::lock(&self.anim);
        let keyed = |key: &AnimKey| key.notice_id() == Some(id);
        anim.states.keys().any(keyed)
            || anim.painted_this.iter().any(keyed)
            || anim.painted_last.iter().any(keyed)
            || anim.entries.keys().any(keyed)
            || anim.line_counts.keys().any(keyed)
            || support::lock(&self.entries)
                .keys()
                .any(|(_, notice_id, _, _)| *notice_id == Some(id))
    }

    pub(crate) fn drop_entries(&self) {
        // A width change keeps the frame counter, the last time, the line
        // count and every still and stopped marker: only rendered entries go.
        support::lock(&self.entries).clear();
        support::lock(&self.layout_entries).clear();
        support::lock(&self.closed).clear();
        support::lock(&self.anim).entries.clear();
    }

    pub(crate) fn clear(&self) {
        self.drop_entries();
        {
            let mut anim = support::lock(&self.anim);
            anim.at = None;
            anim.painted_this.clear();
            anim.painted_last.clear();
            anim.states.clear();
            anim.line_counts.clear();
            anim.changed_pages.clear();
        }
        support::lock(&self.painted).clear();
        if self.owner.load(Ordering::Relaxed) {
            support::lock(&self.failed).clear();
            *support::lock(&self.pending) = Pending::default();
            support::lock(&self.clicks).clear_authority();
        }
    }

    pub(crate) fn take_failures(&self) -> Vec<(String, Failure)> {
        std::mem::take(&mut support::lock(&self.pending).failures)
            .into_iter()
            .map(|(_, slot, failure)| (slot, failure))
            .collect()
    }

    pub(crate) fn take_notices(&self) -> Vec<(String, String)> {
        std::mem::take(&mut support::lock(&self.pending).notices)
    }

    /// The key for the (session, extension, slot, click id) tuple,
    /// minting a fresh one the first time: the same tuple keeps its
    /// key across redraws and cache hits, and a later tuple never
    /// reuses one.
    pub(crate) fn intern_click(
        &self,
        session: &contract::SessionId,
        extension: &str,
        slot: &str,
        id: &str,
    ) -> ClickKey {
        support::lock(&self.clicks).intern(session, extension, slot, id)
    }

    /// Replaces each line's raw click id ranges with keys interned for
    /// the selected extension and slot. Runs after the renderer
    /// returns, so no registry borrow survives a callback.
    fn associate_clicks(
        &self,
        lines: &mut [FittedLine],
        session: &contract::SessionId,
        extension: &str,
        slot: &str,
    ) {
        for line in lines {
            let raw = std::mem::take(&mut line.click_raw);
            line.clicks = raw
                .into_iter()
                .map(|(range, id)| {
                    let key = self.intern_click(session, extension, slot, &id);
                    (range, key)
                })
                .collect();
        }
    }

    /// The tuple `key` names, for dispatch: none when eviction or
    /// reload dropped the lookup authority.
    pub(crate) fn click_target(&self, key: ClickKey) -> Option<(String, String, String)> {
        support::lock(&self.clicks).by_key.get(&key).map(|target| {
            (
                target.extension.clone(),
                target.slot.clone(),
                target.id.clone(),
            )
        })
    }

    /// Starts a painted click frame: the last frame's fragments go,
    /// before the paint registers this frame's.
    pub(crate) fn begin_click_frame(&self) {
        support::lock(&self.painted).clear();
    }

    /// Records one row of a painted click stop's drawn text, with how
    /// the row joins the one before.
    pub(crate) fn paint_click(&self, key: ClickKey, y: u16, join: Join, text: String) {
        support::lock(&self.painted)
            .fragments
            .entry(key)
            .or_default()
            .push(ClickFragment { y, join, text });
    }

    /// Publishes the frame's click stops: only keys the frame's
    /// surviving targets still name keep their fragments, so covered
    /// targets leave no invisible focus stop or stale text.
    pub(crate) fn finish_click_frame(&self, targets: &[Target]) {
        let mut painted = support::lock(&self.painted);
        painted.fragments.retain(|key, _| {
            targets
                .iter()
                .any(|target| target.id == crate::mouse::TargetId::Extension(*key))
        });
    }

    /// The stop's drawn text, joined by the selection rules: rows wrap
    /// with no newline, a dropped wrap space returns, decoration never
    /// entered, trailing spaces dropped. None for a stop with no text,
    /// or one the frame no longer paints.
    pub(crate) fn click_text(&self, key: ClickKey) -> Option<String> {
        let painted = support::lock(&self.painted);
        let mut fragments: Vec<&ClickFragment> = painted.fragments.get(&key)?.iter().collect();
        fragments.sort_by_key(|fragment| fragment.y);
        // Fragments sharing one screen row are one logical row: the
        // paint registers one fragment per click range, so two spans
        // with one id on one row would otherwise join with a newline.
        let mut grouped: Vec<(u16, Join, String)> = Vec::new();
        for fragment in fragments {
            if let Some(last) = grouped.last_mut()
                && last.0 == fragment.y
            {
                last.2.push_str(&fragment.text);
            } else {
                grouped.push((fragment.y, fragment.join, fragment.text.clone()));
            }
        }
        let mut rows: Vec<Row> = Vec::with_capacity(grouped.len());
        let mut texts: Vec<crate::rows::RowText> = Vec::with_capacity(grouped.len());
        for (_, join, text) in grouped {
            rows.push((ratatui::text::Line::raw(text), None));
            texts.push(crate::rows::RowText {
                join,
                ..crate::rows::RowText::plain()
            });
        }
        let text = crate::logical::logical(&rows, &texts)
            .into_iter()
            .map(|logical| logical.text)
            .collect::<Vec<_>>()
            .join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// Every click key a stored line or a painted fragment still names.
    /// The walk accumulates a set, so the maps' iteration order never
    /// reaches the result.
    #[allow(
        clippy::iter_over_hash_type,
        reason = "accumulates a set; order never reaches output"
    )]
    fn live_click_keys(&self) -> std::collections::HashSet<ClickKey> {
        fn extend(lines: &[FittedLine], live: &mut std::collections::HashSet<ClickKey>) {
            for line in lines {
                live.extend(line.clicks.iter().map(|(_, key)| *key));
            }
        }
        let mut live = std::collections::HashSet::new();
        for lines in support::lock(&self.entries).values() {
            extend(lines, &mut live);
        }
        for closed in support::lock(&self.closed).values() {
            extend(&closed.lines, &mut live);
        }
        for widths in support::lock(&self.anim).entries.values() {
            for lines in widths.values() {
                extend(lines, &mut live);
            }
        }
        live.extend(support::lock(&self.painted).fragments.keys().copied());
        live
    }

    /// Releases registry entries no stored line or painted fragment
    /// names, keeping the allocation counter: only an owner prunes, so
    /// a scratch draw never drops its parent's authority.
    fn prune_clicks(&self) {
        if !self.owner.load(Ordering::Relaxed) {
            return;
        }
        let live = self.live_click_keys();
        support::lock(&self.clicks).retain(&live);
    }
}

/// Validates a layout extension's whole map before any rectangle is used.
fn validate_layout(
    input: &LayoutInput,
    regions: &[(Region, RawRect)],
) -> Result<RegionMap, String> {
    let expected: HashSet<Region> = input.regions.iter().copied().collect();
    if expected.len() != input.regions.len() {
        return Err("the built-in layout input contains duplicate region names".to_owned());
    }
    if regions.len() != input.regions.len() {
        return Err("layout output must name every shown region exactly once".to_owned());
    }
    let mut seen = HashSet::new();
    let mut placed: Vec<(Rect, u64, u64)> = Vec::with_capacity(regions.len());
    let mut map = RegionMap::default();
    for (region, raw) in regions {
        let name = region.name();
        if !expected.contains(region) || !seen.insert(*region) {
            return Err(format!(
                "layout output does not match the shown region set at `{name}`"
            ));
        }
        if raw.x < 0 || raw.y < 0 || raw.width < 1 || raw.height < 1 {
            return Err(format!(
                "layout region `{name}` must be at least 1x1 and in bounds"
            ));
        }
        let x =
            u64::try_from(raw.x).map_err(|_| format!("layout region `{name}` has an invalid x"))?;
        let y =
            u64::try_from(raw.y).map_err(|_| format!("layout region `{name}` has an invalid y"))?;
        let width = u64::try_from(raw.width)
            .map_err(|_| format!("layout region `{name}` has an invalid width"))?;
        let height = u64::try_from(raw.height)
            .map_err(|_| format!("layout region `{name}` has an invalid height"))?;
        let right = x
            .checked_add(width)
            .ok_or_else(|| format!("layout region `{name}` overflows its horizontal end"))?;
        let bottom = y
            .checked_add(height)
            .ok_or_else(|| format!("layout region `{name}` overflows its vertical end"))?;
        if right > u64::from(input.width) || bottom > u64::from(input.height) {
            return Err(format!(
                "layout region `{name}` is outside the terminal bounds"
            ));
        }
        for (prior, prior_right, prior_bottom) in &placed {
            let prior_x = u64::from(prior.x);
            let prior_y = u64::from(prior.y);
            if x < *prior_right && prior_x < right && y < *prior_bottom && prior_y < bottom {
                return Err(format!(
                    "layout regions `{name}` and another region overlap"
                ));
            }
        }
        let rect = Rect::new(
            u16::try_from(x).map_err(|_| format!("layout region `{name}` has an invalid x"))?,
            u16::try_from(y).map_err(|_| format!("layout region `{name}` has an invalid y"))?,
            u16::try_from(width)
                .map_err(|_| format!("layout region `{name}` has an invalid width"))?,
            u16::try_from(height)
                .map_err(|_| format!("layout region `{name}` has an invalid height"))?,
        );
        placed.push((rect, right, bottom));
        map.set(*region, Some(rect));
    }
    if seen.len() != expected.len() {
        return Err("layout output omits a shown region".to_owned());
    }
    Ok(map)
}

/// Hashes every returned built-in span field, preserving row and span boundaries.
fn builtin_rows_key(rows: &[Vec<RawSpan>]) -> u64 {
    let mut key = std::collections::hash_map::DefaultHasher::new();
    rows.len().hash(&mut key);
    for row in rows {
        row.len().hash(&mut key);
        for span in row {
            span.text.hash(&mut key);
            span.fg.hash(&mut key);
            span.bg.hash(&mut key);
            span.bold.hash(&mut key);
            span.dim.hash(&mut key);
            span.italic.hash(&mut key);
            span.underline.hash(&mut key);
            span.link.hash(&mut key);
            span.click.hash(&mut key);
        }
    }
    key.finish()
}

/// Checks the input's immutable choices against every click-bearing span.
fn draw_only_choice_error(lines: &[Vec<RawSpan>], input: &Input<'_>) -> Option<String> {
    let (Input::Approval(value_input)
    | Input::QuestionForm(value_input)
    | Input::RepositoryOffer(value_input)) = input
    else {
        return Some("draw-only slot input must carry choices".to_owned());
    };
    let value = &value_input.value;
    let Some(choices) = value.get("choices").and_then(serde_json::Value::as_array) else {
        return Some("draw-only slot input must carry a choices array".to_owned());
    };
    let mut choices_by_id: HashMap<&str, (&str, usize)> = HashMap::with_capacity(choices.len());
    for choice in choices {
        let (Some(id), Some(label)) = (
            choice.get("id").and_then(serde_json::Value::as_str),
            choice.get("label").and_then(serde_json::Value::as_str),
        ) else {
            return Some("draw-only slot input must carry choice ids and labels".to_owned());
        };
        if choices_by_id.insert(id, (label, 0)).is_some() {
            return Some(format!("draw-only slot input repeats choice id `{id}`"));
        }
    }

    for span in lines.iter().flatten() {
        let Some(id) = span.click.as_deref() else {
            continue;
        };
        let Some((label, count)) = choices_by_id.get_mut(id) else {
            return Some(format!("draw-only slot returned unknown choice id `{id}`"));
        };
        if span.text != *label {
            return Some(format!("draw-only slot returned a wrong label for `{id}`"));
        }
        *count = (*count).saturating_add(1);
    }
    choices.iter().find_map(|choice| {
        let id = choice.get("id").and_then(serde_json::Value::as_str)?;
        let count = choices_by_id.get(id).map_or(0, |(_, count)| *count);
        (count != 1).then(|| format!("draw-only slot must return choice id `{id}` exactly once"))
    })
}

/// The entry key and flat flag for `input` in `slot`: the same key
/// [`Cache::lines`] files entries under, without the width.
fn key_of(input: &Input<'_>, slot: &str) -> (u64, bool) {
    match input {
        Input::LedgerRow(row) => (row.key(slot), row.flat),
        Input::TurnCard(card) => (card.key(slot), card.flat),
        Input::Prompt(prompt) => (prompt.key(slot), prompt.flat),
        Input::Reply(reply) => (reply.key(slot), reply.flat),
        Input::ThinkingLine(line) => (line.key(slot), line.flat),
        Input::GroupLine(line) => (line.key(slot), line.flat),
        Input::Steer(steer) => (steer.key(slot), steer.flat),
        Input::Answers(answers) => (answers.key(slot), answers.flat),
        Input::CompactionBand(band) => (band.key(slot), band.flat),
        Input::ErrorLine(line) => (line.key(slot), line.flat),
        Input::Notice(notice) => (notice.key(slot), notice.flat),
        Input::Layout(layout) => (layout.key(slot), layout.flat),
        Input::Home(home) | Input::View(home) => (home.key(slot), home.flat),
        Input::WorkingLine(line) => (line.key(slot), line.flat),
        Input::SteeringQueue(queue) => (queue.key(slot), queue.flat),
        Input::StatusRows(rows) => (rows.key(slot), rows.flat),
        Input::InputStatus(status) => (status.key(slot), status.flat),
        Input::Card(card) => (card.key(slot), card.flat()),
        Input::Approval(input) | Input::QuestionForm(input) | Input::RepositoryOffer(input) => {
            (input.key(slot), input.flat)
        }
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
