//! Home's data: the session rows, the subscriptions and what home draws (`docs/tui.md`, "Home").

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use contract::commands::SubscribeLevel;
use contract::events::{SessionState, SessionStatus, WaitingKind};
use contract::{Envelope, SessionId};
use ratatui::style::{Modifier, Style};
use ratatui::text::Line;
use serde_json::Value;

/// A workspace-picker completion's name-derived identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CompletionId(u64);

/// A project label and whether an identical path needs dim styling.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ProjectLabel {
    pub(crate) text: String,
    pub(crate) dim: bool,
}

/// The path that names a project, from its rows (`docs/state.md`,
/// "Projects"): the first identity path any row carries, a final `.git`
/// dropped. With none, the workspace least likely to be a worktree Fiber
/// made, the first among equals.
pub(crate) fn project_path<'a>(rows: impl Iterator<Item = &'a Row> + Clone) -> &'a str {
    let identity = rows
        .clone()
        .find_map(|row| row.status.as_ref()?.project_path.as_deref())
        .map(|path| {
            path.strip_suffix("/.git")
                .filter(|parent| !parent.is_empty())
                .unwrap_or(path)
        });
    identity
        .or_else(|| {
            rows.filter(|row| !row.workspace.is_empty())
                .min_by_key(|row| fiber_worktree_likeness(row))
                .map(|row| row.workspace.as_str())
        })
        .unwrap_or_default()
}

/// How surely the row's workspace is in a worktree Fiber made,
/// `projects/<key>/worktrees/<session id>` (`docs/state.md`): 0, it is not;
/// 1, the directory is another session's id, as in a session continuing in
/// that worktree, or a person's own directory named like one; 2, it is the
/// row's own id. The terminal does not know a remote hub's Fiber home, so it
/// reads the path's shape.
fn fiber_worktree_likeness(row: &Row) -> u8 {
    let made = format!("/projects/{}/worktrees/", row.project);
    row.workspace
        .split_once(&made)
        .and_then(|(_, rest)| SessionId::parse(rest.split('/').next().unwrap_or(rest)).ok())
        .map_or(0, |directory| if directory == row.id { 2 } else { 1 })
}

/// The basename followed by parent components from nearest to farthest.
fn project_label_at_depth(components: &[&str], depth: usize) -> String {
    components
        .iter()
        .rev()
        .take(depth.min(components.len()))
        .copied()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// Labels for ordered workspace paths. Unique basenames stay unchanged;
/// collisions gain nearest parent components first.
pub(crate) fn project_labels(paths: &[&str]) -> Vec<ProjectLabel> {
    let parts: Vec<Vec<&str>> = paths
        .iter()
        .map(|path| path.split('/').filter(|part| !part.is_empty()).collect())
        .collect();
    paths
        .iter()
        .zip(&parts)
        .map(|(path, components)| {
            let basename = components.last().copied().unwrap_or(*path);
            let same_name: Vec<(&str, &[&str])> = paths
                .iter()
                .zip(&parts)
                .filter_map(|(other_path, other_components)| {
                    let other_basename = other_components.last().copied().unwrap_or(*other_path);
                    (other_basename == basename)
                        .then_some((*other_path, other_components.as_slice()))
                })
                .collect();
            if same_name.len() == 1 {
                return ProjectLabel {
                    text: basename.to_owned(),
                    dim: false,
                };
            }
            let identical_paths = same_name
                .iter()
                .filter(|(other_path, _)| *other_path == *path)
                .count();
            if identical_paths > 1 {
                return ProjectLabel {
                    text: (*path).to_owned(),
                    dim: true,
                };
            }
            for depth in 1..=components.len() {
                let label = project_label_at_depth(components, depth);
                let matching_labels = same_name
                    .iter()
                    .filter(|(_, other_components)| {
                        project_label_at_depth(other_components, depth) == label
                    })
                    .count();
                if matching_labels == 1 {
                    return ProjectLabel {
                        text: label,
                        dim: false,
                    };
                }
            }
            ProjectLabel {
                text: (*path).to_owned(),
                dim: false,
            }
        })
        .collect()
}

impl CompletionId {
    /// The same name always gives the same completion identity.
    pub(crate) fn for_name(name: &str) -> Self {
        Self(u64::try_from(crate::turn::target_id(name)).unwrap_or(u64::MAX))
    }
}

/// A click target on home: one row's line, by the key [`Sessions`]
/// gave it when it first appeared, its ✕ in the last column, the scope
/// toggle heading the list, the workspace chip opening the workspace
/// picker, the new worktree switch, the model chip opening the model
/// picker, the thinking chip opening it at the model's thinking chips,
/// the reviewer chip toggling the next session's mode, one recent row by
/// its index or one typed completion by identity,
/// one quit choice while the quit question is open, the delete question's
/// ✕, and the delete frame itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Spot {
    /// A session row: clicking it, or Enter on it while focused, opens
    /// the session.
    Entry(u64),
    /// A row's ✕ in its last column: stopping a live session, or the
    /// delete question for an exited one. Unreadable rows have none.
    Stop(u64),
    /// Start a session in the section's workspace.
    Start(u64),
    /// Reveal the remaining exited sessions in this project.
    More(u64),
    /// The archived fold head: clicking it, or Enter on it while
    /// focused, lists the project's archived rows in place, and again
    /// folds them.
    Archived(u64),
    /// The workspace chip: clicking it opens the workspace picker.
    Workspace,
    /// The new worktree switch: clicking it, or Enter on it while
    /// focused, toggles it.
    Worktree,
    /// The model chip: clicking it, or Enter on it while focused,
    /// opens the model picker in `Mode::Choose`.
    Model,
    /// The thinking chip: clicking it, or Enter on it while focused,
    /// opens the model picker at the model's thinking chips.
    Thinking,
    /// The reviewer chip: clicking it, or Enter on it while focused,
    /// toggles the next session between auto and yolo.
    Reviewer,
    /// A first-run blocker line with a credential fix.
    Blocker(usize),
    /// A picker row, by its index in the current recent list.
    Pick(usize),
    /// A typed completion, by a stable name-derived identity.
    PickCompletion(CompletionId),
    /// A quit choice while the quit question is open: clicking it does
    /// what its key does.
    Quit(QuitChoice),
    /// A clear choice while the clear question is open: clicking it
    /// does what its key does.
    Clear(ClearChoice),
    /// A hooks install choice while the install offer is open: clicking
    /// it does what its key does.
    HooksOffer(HooksChoice),
    /// The delete question's ✕: clicking it does what Esc does, keeping
    /// the session.
    Keep,
    /// The delete frame itself: a click on it does nothing, so no click
    /// passes through to the rows under it.
    Question,
}

impl Spot {
    /// Whether the spot is a list stop: an entry and its cross normalize
    /// to the entry, and `More` and the archived head stay their own
    /// stops.
    pub(crate) fn list_stop(self) -> Option<Spot> {
        match self {
            Spot::Entry(key) | Spot::Stop(key) => Some(Spot::Entry(key)),
            Spot::More(key) => Some(Spot::More(key)),
            Spot::Archived(key) => Some(Spot::Archived(key)),
            Spot::Start(_)
            | Spot::Workspace
            | Spot::Worktree
            | Spot::Model
            | Spot::Thinking
            | Spot::Reviewer
            | Spot::Pick(_)
            | Spot::PickCompletion(_)
            | Spot::Blocker(_)
            | Spot::Quit(_)
            | Spot::Clear(_)
            | Spot::HooksOffer(_)
            | Spot::Keep
            | Spot::Question => None,
        }
    }

    /// Whether the spot is a chip of the chip row: the workspace chip,
    /// the new worktree switch, the model and thinking chips, or the
    /// reviewer mode chip.
    pub(crate) fn is_chip(self) -> bool {
        match self {
            Spot::Workspace | Spot::Worktree | Spot::Model | Spot::Thinking | Spot::Reviewer => {
                true
            }
            Spot::Entry(_)
            | Spot::Stop(_)
            | Spot::Start(_)
            | Spot::More(_)
            | Spot::Archived(_)
            | Spot::Pick(_)
            | Spot::PickCompletion(_)
            | Spot::Blocker(_)
            | Spot::Keep
            | Spot::Question
            | Spot::Quit(_)
            | Spot::Clear(_)
            | Spot::HooksOffer(_) => false,
        }
    }
}

/// A clear choice: clearing anyway, or staying. Enter clears with the
/// staged `now`, Esc stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ClearChoice {
    /// Enter: clear anyway.
    Clear,
    /// Esc, or the title's ✕: stay.
    Stay,
}

/// A hooks install choice: installing and starting, or cancelling.
/// Enter installs with the staged retry, Esc cancels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HooksChoice {
    /// Enter: install `hooks` and start.
    Install,
    /// Esc, the title's ✕, or a click outside: cancel.
    Cancel,
}

/// A quit choice: leaving working sessions running, closing them all
/// now, or staying. `CloseAll` and `Stay` double as the close-all
/// question's confirm and cancel rows; `Leave` draws no row there and
/// does nothing in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum QuitChoice {
    /// Enter: leave them running.
    Leave,
    /// `c`: close all now.
    CloseAll,
    /// Esc, or the title's ✕: stay.
    Stay,
}

/// The terminal's local launch directory or its listed hub.
#[derive(Debug, PartialEq, Eq)]
pub enum LaunchLocation {
    /// A local terminal has a launch workspace and project.
    Local {
        /// The launch directory; `start`'s default workspace.
        workspace: PathBuf,
        /// Its project key (`docs/state.md`, "Projects").
        project: String,
        /// The launch directory is inside a git repository.
        git: bool,
    },
    /// A listed hub has no client launch workspace or project.
    Remote {
        /// The listed hub's name.
        hub: String,
    },
}

impl Default for LaunchLocation {
    fn default() -> Self {
        Self::Local {
            workspace: PathBuf::new(),
            project: String::new(),
            git: false,
        }
    }
}

impl LaunchLocation {
    /// The launch directory: a listed hub has none.
    pub(crate) fn workspace(&self) -> Option<&std::path::Path> {
        match self {
            Self::Local { workspace, .. } => Some(workspace),
            Self::Remote { .. } => None,
        }
    }

    /// The launch directory's project key: a listed hub has none.
    pub(crate) fn project(&self) -> Option<&str> {
        match self {
            Self::Local { project, .. } => Some(project),
            Self::Remote { .. } => None,
        }
    }

    pub(crate) fn hub(&self) -> Option<&str> {
        match self {
            Self::Local { .. } => None,
            Self::Remote { hub } => Some(hub),
        }
    }
}

/// What the terminal knows about where it was launched, with settings
/// shared by local and remote terminals.
#[derive(Default)]
pub struct Launch {
    /// The launch workspace or listed hub.
    pub location: LaunchLocation,
    /// Where the terminal opens (`docs/invocation.md`, "Commands and flags").
    pub open_at: crate::OpenAt,
    /// `tui.hover`: with it off, mouse mode 1003 is never sent and nothing
    /// is tinted under the pointer.
    pub hover: bool,
    /// `tui.reduced_motion`: spinners, the glimmer and the pulse stay
    /// still, while the time and the countdown keep a one-second wake
    /// (`docs/tui.md`, "The working line").
    pub reduced_motion: bool,
    /// Fiber's version, for the logo.
    pub version: String,
    /// The commit Fiber was built from, when the build recorded one:
    /// compared with the hub's (`docs/invocation.md`, "What the hub speaks").
    pub commit: Option<String>,
    /// The changelog embedded in the binary at build time, so
    /// `/release-notes` shows the running binary's own notes without a
    /// network call (`docs/releasing.md`, "The changelog"). Empty in the
    /// jigs, which embed nothing.
    pub release_notes: &'static str,
    /// `model`: the chip's model, unset on a fresh install with no key.
    pub model: Option<String>,
    /// Bare `fiber`'s `--model` and `-c`, normalized into the per-run
    /// layer: each `start` carries them in `overrides`
    /// (`docs/invocation.md`, "Commands and flags"). Empty in the jigs, which
    /// launch with no flags.
    pub overrides: Vec<String>,
    /// `reviewer.enabled`, resolved by `main` for this terminal.
    pub reviewer_enabled: bool,
    /// `thinking`: the chip's level, unset for the default.
    pub thinking: Option<String>,
    /// `tui.logo_glyph`: the one-row logo's mark, "⌇" or "≈". The
    /// four-row logo's wave is drawn pixels, and never changes.
    pub logo_glyph: String,
    /// Where the viewer writes the copies it opens: `cache/images` in
    /// Fiber home (`docs/tui.md`, "Images").
    pub images: PathBuf,
    /// `tui.inline_images`: images draw inline where the terminal
    /// speaks kitty's graphics protocol (`docs/tui.md`, "Images").
    /// False in the default, so tests opt in per case.
    pub inline_images: bool,
    /// The running executable's path, for the image converter child:
    /// `None` leaves JPEG and WebP their one clickable line
    /// (`docs/tui.md`, "Images").
    pub fiber: Option<PathBuf>,
    /// `tui.rail.width`: the rail's share of the screen's width, in
    /// percent (`docs/tui.md`, "Layout").
    pub rail_share: f64,
    /// `tui.rail.shown`: false hides the rail until the person shows it
    /// (`docs/tui.md`, "The rail").
    pub rail_hidden: bool,
    /// `tui.panel.width`: the panel's share of the screen's width, in
    /// percent.
    pub panel_share: f64,
    /// `tui.panel.cards`: the panel's cards, in order (`docs/tui.md`,
    /// "The panel").
    pub panel_cards: Vec<String>,
    /// The person's `keys` (`docs/configuration.md`, "Keys"): the
    /// effective bindings overlay it onto the defaults at startup.
    pub keys: crate::KeysSetup,
    /// `tui.theme`: the theme, or following the terminal's appearance.
    pub theme: crate::ThemeSetting,
    /// `tui.attention.*`: the notification, the bell and the title
    /// (`docs/tui.md`, "Getting the person's attention").
    pub attention: crate::Attention,
    /// How the terminal reads the installed models: the cached lists at
    /// once, refreshed in the background (`docs/model-routing.md`,
    /// "Model discovery"). `None` in the jigs, which read nothing.
    pub models: Option<crate::ReadModels>,
    /// Writes a feedback report for a description: the injected writer
    /// `main` supplies (`docs/user/reporting.md`). `None` in the jigs,
    /// which write nothing.
    pub feedback: Option<crate::WriteFeedback>,
    /// Reads the `doctor` report the `/doctor` view shows: the injected
    /// reader `main` supplies (`docs/invocation.md`, "Commands and
    /// flags"). `None` in the jigs, which read nothing.
    pub doctor: Option<contract::feedback::ReadDoctor>,
    /// Reads only the first startup blocker and its key classification.
    pub doctor_blocker: Option<contract::feedback::ReadDoctorBlocker>,
    /// `scoped_models`: the references the model picker shows; empty
    /// means every installed model (`docs/configuration.md`, "Keys").
    pub scoped_models: Vec<String>,
    /// The seam the configuration views read and write through
    /// (`docs/tui.md`, "Swapped views"); with none, each says it is not
    /// available.
    pub configure: Option<std::sync::Arc<dyn crate::Configure>>,
    /// Loads terminal-home renderers on the terminal thread.
    pub extensions: Option<std::sync::Arc<dyn crate::ext::Load>>,
}

/// One chip on home's chip row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Chip {
    /// What a click on it opens, if anything.
    pub(crate) spot: Option<Spot>,
    /// It draws dim: the workspace chip while no workspace is chosen.
    pub(crate) dim: bool,
    /// Its text.
    pub(crate) text: String,
    /// Only its session-only mark draws dim: the model chip while a
    /// session-only choice is pending, leaving the model name bright.
    pub(crate) session_mark: bool,
}

/// One ordered Home hint part; separators are supplied by the shared joiner.
#[derive(Clone)]
pub(crate) struct HomeFootPart {
    pub(crate) line: Line<'static>,
    pub(crate) mandatory: bool,
}

/// Joins ordered parts with the shared dim separator, retaining key styles.
pub(crate) fn home_foot(parts: &[HomeFootPart]) -> Line<'static> {
    let mut spans = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        if index > 0 {
            spans.push(ratatui::text::Span::styled(
                " · ",
                Style::new().add_modifier(Modifier::DIM),
            ));
        }
        spans.extend(part.line.spans.iter().cloned());
    }
    Line::from(spans)
}

/// The home foot is either the trim-able key hint or a standalone prompt.
pub(crate) enum Foot {
    Parts { parts: Vec<HomeFootPart> },
    Text(Line<'static>),
}

impl Foot {
    pub(crate) fn line(&self) -> Line<'static> {
        match self {
            Self::Parts { parts } => home_foot(parts),
            Self::Text(line) => line.clone(),
        }
    }
}

/// What home draws, built by [`crate::app::App::home_screen`].
pub(crate) struct HomeScreen {
    /// Fiber's version, for the logo.
    pub(crate) version: String,
    /// The glyph before the name in the one-row logo.
    pub(crate) glyph: String,
    /// The chip row, left to right.
    pub(crate) chips: Vec<Chip>,
    /// Counts across all live sessions and the summed spend.
    pub(crate) header: Header,
    /// Project sections in display order.
    pub(crate) list: Vec<ListLine>,
    /// No live, crashed or exited session exists.
    pub(crate) empty: bool,
    /// The rejected `start`'s message, above the box until the next
    /// `start` goes out.
    pub(crate) blockers: Vec<String>,
    /// Whether each blocker line has a credential fix that opens `/login`.
    pub(crate) blocker_keys: Vec<bool>,
    /// The workspace picker above the box: its current recents,
    /// the focused row, and the typed path once a key opens its row.
    pub(crate) picker: Option<PickerScreen>,
    /// The foot hint: key parts are trim-able; prompt text stands alone.
    pub(crate) foot: Foot,
    /// The delete question, unwrapped: the frame wraps its head naming
    /// the session and everything `--cascade` adds, and its body
    /// scrolls past the frame.
    pub(crate) question: Option<String>,
    /// The question is the first-run import offer: the import frame
    /// draws it, never the delete frame.
    pub(crate) question_import: bool,
    /// The delete question's scroll offset: Up shows earlier rows,
    /// Down later ones.
    pub(crate) question_scroll: usize,
    /// The input box shows its placeholder.
    pub(crate) placeholder: bool,
    /// What draws in the logo's cells: the image form where the
    /// terminal speaks an image protocol, else the pixel logo
    /// (`docs/tui.md`, "The logo").
    pub(crate) logo: crate::graphics::logo::Shown,
}

impl HomeScreen {
    /// The source table the home renderer receives. The logo's protocol
    /// choice and the live row's elapsed `since` string stay out; exited
    /// rows carry their source timestamp. Changes to rendered elapsed text
    /// invalidate cached built-in lines.
    pub(crate) fn renderer_input(&self, flat: bool, wall: u64) -> crate::ext::ValueInput {
        use serde_json::{Map, Value, json};
        use std::collections::hash_map::DefaultHasher;
        use std::hash::{Hash, Hasher};

        let mut cache_fingerprint = DefaultHasher::new();
        for line in &self.list {
            match line {
                ListLine::Live { since, .. } => since.hash(&mut cache_fingerprint),
                ListLine::Exited { since, .. } => since
                    .map(|since| crate::view::rail::elapsed(since, wall))
                    .hash(&mut cache_fingerprint),
                ListLine::Head { .. }
                | ListLine::ExitedHead { .. }
                | ListLine::More { .. }
                | ListLine::ArchivedHead { .. } => {}
            }
        }
        let cache_fingerprint = cache_fingerprint.finish();
        let counts: Vec<Value> = self
            .header
            .counts
            .iter()
            .map(|(role, text)| json!({"role": role.name(), "text": text}))
            .collect();
        let mut header = Map::new();
        header.insert("counts".into(), json!(counts));
        if let Some(spend) = &self.header.spend {
            header.insert("spend".into(), json!(spend));
        }
        let chips: Vec<Value> = self
            .chips
            .iter()
            .map(|chip| {
                let mut value = Map::new();
                value.insert("text".into(), json!(chip.text));
                value.insert("dim".into(), json!(chip.dim));
                value.insert("session_mark".into(), json!(chip.session_mark));
                if let Some(spot) = chip.spot.and_then(spot_name) {
                    value.insert("spot".into(), json!(spot));
                }
                Value::Object(value)
            })
            .collect();
        let list: Vec<Value> = self.list.iter().map(list_line_value).collect();
        let picker = self.picker.as_ref().map(|picker| {
            let mut value = Map::new();
            value.insert("escapes".into(), json!(picker.escapes));
            value.insert("recents".into(), json!(picker.recents));
            if let Some(focus) = picker.focus {
                value.insert("focus".into(), json!(focus));
            }
            if let Some(typed) = &picker.typed {
                value.insert(
                    "typed".into(),
                    json!({
                        "text": typed.text,
                        "completions": typed.completions,
                        "missing": typed.missing,
                    }),
                );
            }
            Value::Object(value)
        });
        let foot = self.foot.line();
        let foot_spans = crate::ext::spans::from_ratatui(&foot.spans);
        let foot_spans: Vec<Value> = foot_spans.iter().map(home_span_value).collect();
        let mut value = Map::new();
        value.insert("version".into(), json!(self.version));
        value.insert("glyph".into(), json!(self.glyph));
        value.insert("header".into(), Value::Object(header));
        value.insert("chips".into(), json!(chips));
        value.insert("list".into(), json!(list));
        value.insert("empty".into(), json!(self.empty));
        value.insert("blockers".into(), json!(self.blockers));
        value.insert("blocker_keys".into(), json!(self.blocker_keys));
        value.insert(
            "foot".into(),
            json!({"text": foot.to_string(), "spans": foot_spans}),
        );
        value.insert("placeholder".into(), json!(self.placeholder));
        value.insert("flat".into(), json!(flat));
        if let Some(picker) = picker {
            value.insert("picker".into(), picker);
        }
        if let Some(question) = &self.question {
            value.insert("question".into(), json!(question));
            value.insert("question_import".into(), json!(self.question_import));
            value.insert("question_scroll".into(), json!(self.question_scroll));
        }
        crate::ext::ValueInput {
            value: Value::Object(value),
            flat,
            cache_fingerprint,
        }
    }
}

/// One home list line, with the source fields its built-in draws.
fn list_line_value(line: &ListLine) -> serde_json::Value {
    use serde_json::{Map, Value, json};

    let mut value = Map::new();
    match line {
        ListLine::Head {
            start,
            name,
            dim_name,
            live,
            spend,
            waiting,
        } => {
            value.insert("kind".into(), json!("head"));
            value.insert("name".into(), json!(name));
            value.insert("name_dim".into(), json!(dim_name));
            value.insert("live".into(), json!(live));
            value.insert("spend".into(), json!(spend));
            value.insert("waiting".into(), json!(waiting));
            if let Some(start) = start {
                value.insert("start".into(), json!(start));
            }
        }
        ListLine::Live {
            key,
            number,
            glyph,
            name,
            word,
            tone,
            since: _,
            stop,
            id,
            turns,
            branch,
            spend,
            context,
            wait,
        } => {
            value.insert("kind".into(), json!("live"));
            value.insert("key".into(), json!(key));
            value.insert("glyph".into(), json!(glyph));
            value.insert("name".into(), json!(name));
            value.insert("word".into(), json!(word));
            value.insert("tone".into(), json!(tone.name()));
            value.insert("stop".into(), json!(stop));
            value.insert("id".into(), json!(id));
            value.insert("spend".into(), json!(spend));
            if let Some(number) = number {
                value.insert("number".into(), json!(number));
            }
            if let Some(turns) = turns {
                value.insert("turns".into(), json!(turns));
            }
            if let Some(branch) = branch {
                value.insert("branch".into(), json!(branch));
            }
            if let Some(context) = context {
                value.insert("context".into(), json!(context));
            }
            if let Some(wait) = wait {
                value.insert("wait".into(), json!(wait));
            }
        }
        ListLine::ExitedHead { count } => {
            value.insert("kind".into(), json!("exited_head"));
            value.insert("count".into(), json!(count));
        }
        ListLine::Exited {
            key,
            stop,
            glyph,
            name,
            id,
            turns,
            spend,
            since,
            wait,
        } => {
            value.insert("kind".into(), json!("exited"));
            if let Some(wait) = wait {
                value.insert("wait".into(), json!(wait));
            }
            value.insert("key".into(), json!(key));
            value.insert("stop".into(), json!(stop));
            value.insert("glyph".into(), json!(glyph));
            value.insert("name".into(), json!(name));
            value.insert("id".into(), json!(id));
            value.insert("spend".into(), json!(spend));
            if let Some(turns) = turns {
                value.insert("turns".into(), json!(turns));
            }
            if let Some(since) = since {
                value.insert("since".into(), json!(since));
            }
        }
        ListLine::More { key, count } => {
            value.insert("kind".into(), json!("more"));
            value.insert("key".into(), json!(key));
            value.insert("count".into(), json!(count));
        }
        ListLine::ArchivedHead { key, count } => {
            value.insert("kind".into(), json!("archived_head"));
            value.insert("key".into(), json!(key));
            value.insert("count".into(), json!(count));
        }
    }
    Value::Object(value)
}

/// The source line's named style spans, without nulls for absent roles.
fn home_span_value(span: &crate::ext::RawSpan) -> serde_json::Value {
    use serde_json::{Map, Value, json};

    let mut value = Map::new();
    value.insert("text".into(), json!(span.text));
    if let Some(fg) = &span.fg {
        value.insert("fg".into(), json!(fg));
    }
    if let Some(bg) = &span.bg {
        value.insert("bg".into(), json!(bg));
    }
    for (name, present) in [
        ("bold", span.bold),
        ("dim", span.dim),
        ("italic", span.italic),
        ("underline", span.underline),
    ] {
        if present {
            value.insert(name.into(), Value::Bool(true));
        }
    }
    Value::Object(value)
}

/// The stable name the home input gives a chip's existing focus/click spot.
fn spot_name(spot: Spot) -> Option<&'static str> {
    match spot {
        Spot::Workspace => Some("workspace"),
        Spot::Worktree => Some("worktree"),
        Spot::Model => Some("model"),
        Spot::Thinking => Some("thinking"),
        Spot::Reviewer => Some("reviewer"),
        Spot::Entry(_)
        | Spot::Stop(_)
        | Spot::Start(_)
        | Spot::More(_)
        | Spot::Archived(_)
        | Spot::Blocker(_)
        | Spot::Pick(_)
        | Spot::PickCompletion(_)
        | Spot::Quit(_)
        | Spot::Clear(_)
        | Spot::HooksOffer(_)
        | Spot::Keep
        | Spot::Question => None,
    }
}

/// The header's nonzero state counts in display order.
pub(crate) struct Header {
    pub(crate) counts: Vec<(crate::theme::Role, String)>,
    pub(crate) spend: Option<String>,
}

/// A logical row in a project section.
pub(crate) enum ListLine {
    Head {
        start: Option<u64>,
        name: String,
        dim_name: bool,
        live: usize,
        spend: String,
        waiting: usize,
    },
    Live {
        key: u64,
        number: Option<usize>,
        glyph: String,
        name: String,
        word: &'static str,
        tone: crate::theme::Role,
        since: String,
        stop: bool,
        id: String,
        turns: Option<u64>,
        branch: Option<String>,
        spend: String,
        context: Option<u64>,
        wait: Option<String>,
    },
    ExitedHead {
        count: usize,
    },
    Exited {
        key: u64,
        /// Whether the row draws its ✕: an exited row does, an
        /// archived row drawn as an exited row does not.
        stop: bool,
        glyph: &'static str,
        name: String,
        id: String,
        turns: Option<u64>,
        spend: String,
        since: Option<u64>,
        /// A refused command's message, drawn in place of the detail.
        wait: Option<String>,
    },
    More {
        key: u64,
        count: usize,
    },
    ArchivedHead {
        /// The fold head's target: a representative row key of its
        /// project.
        key: u64,
        /// The hub's archived count, else the loaded archived rows.
        count: usize,
    },
}

/// What the open workspace picker draws (`docs/tui.md`, "Home").
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PickerScreen {
    /// Whether the picker chooses a workspace for a fork.
    pub(crate) forking: bool,
    /// Esc may close the picker because a workspace is already in use.
    pub(crate) escapes: bool,
    /// The recent workspaces, refreshed until a key touches the picker.
    pub(crate) recents: Vec<String>,
    /// The focused row's index over the completions then the recents
    /// while typing, over the recents alone otherwise; `None` with
    /// nothing focused.
    pub(crate) focus: Option<usize>,
    /// The typed path's row, once a key opens it.
    pub(crate) typed: Option<TypedScreen>,
}

/// The picker's typed row: its text, the current directory's matching
/// names, and whether Enter found no directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TypedScreen {
    /// The typed text.
    pub(crate) text: String,
    /// The current directory's names matching the text.
    pub(crate) completions: Vec<String>,
    /// Enter found no directory: the list shows "no such directory".
    pub(crate) missing: bool,
}

/// The levels this connection holds per session. A subscribe waiting for
/// its answer is only its outbox `Subscribe` tag: the accepted level
/// changes when an acceptance is folded, and a rejection leaves it.
#[derive(Default)]
pub(crate) struct Subs {
    accepted: HashMap<SessionId, SubscribeLevel>,
}

impl Subs {
    /// Records `level` as the accepted one for `session`.
    pub(crate) fn accept(&mut self, session: SessionId, level: SubscribeLevel) {
        self.accepted.insert(session, level);
    }

    /// The accepted level for `session`, if any.
    pub(crate) fn accepted_level(&self, session: &SessionId) -> Option<SubscribeLevel> {
        self.accepted.get(session).copied()
    }

    /// Whether the accepted level for `session` is `full`.
    pub(crate) fn full(&self, session: &SessionId) -> bool {
        self.accepted.get(session) == Some(&SubscribeLevel::Full)
    }
}

/// The subscribes opening a session sends from `expected`: the first
/// stage is one `summary`, unless the connection already holds
/// `summary`, when no subscribe goes out and the raise follows the
/// first frame at once. The `full` raise follows the first frame in
/// every case, sent by `take_raise` after `draw`.
const SUMMARY_ONLY: [SubscribeLevel; 1] = [SubscribeLevel::Summary];

pub(crate) fn opening(expected: Option<SubscribeLevel>) -> &'static [SubscribeLevel] {
    match expected {
        Some(SubscribeLevel::Summary) => &[],
        _ => &SUMMARY_ONLY,
    }
}

/// What a session is doing, as its row's glyph names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum State {
    /// A turn is running.
    Working,
    /// A model call waits to retry.
    Retrying,
    /// Waiting on the person.
    Waiting,
    /// No turn is running, and jobs are.
    Jobs,
    /// Nothing is in flight.
    Idle,
    /// The status cannot be read: its schema is newer, or it does not
    /// parse. The row says CANNOT ATTACH and why ("The session list").
    Unreadable,
}

/// How a session ended, as its row's glyph names it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Left {
    /// Its log ends in `fiber_exited` or `rewound`.
    Exited,
    /// The process died.
    Crashed,
}

/// One session on home: a feed row while live, a recent row once exited.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Row {
    /// The click target's key, set by [`Sessions`]: unique, never reused,
    /// kept through status updates, `left`, and a move from `recent` to
    /// the feed.
    pub(crate) key: u64,
    /// The session.
    pub(crate) id: SessionId,
    /// Its name, or its first prompt when it has none; the id when empty.
    pub(crate) name: String,
    /// The workspace path.
    pub(crate) workspace: String,
    /// The session runs in a git repository: its last status carried
    /// `git`. An unreadable row never does.
    pub(crate) git: bool,
    /// The project's key.
    pub(crate) project: String,
    /// What the session is doing.
    pub(crate) state: State,
    /// How it ended; `None` while live.
    pub(crate) left: Option<Left>,
    /// What it waits on: "approval: \<summary\>" or "question:
    /// \<summary\>". A left row whose last status waited keeps it.
    pub(crate) waiting: Option<String>,
    /// Its spend so far, in US dollars; left out of the line at zero.
    pub(crate) spend: f64,
    /// Jobs running, delegates excluded: an idle row with jobs counts as
    /// working for the quit question.
    pub(crate) jobs: u32,
    /// Delegates running: an idle row with delegates counts as working.
    pub(crate) delegates: u32,
    /// The `full` connections attached, as the latest `clients` line
    /// counts them: less this connection's own, how many open elsewhere.
    pub(crate) clients: u32,
    /// What a refusal says about the row, in place of its detail.
    pub(crate) note: Option<String>,
    /// Its latest status; none for an unreadable row.
    pub(crate) status: Option<SessionStatus>,
    /// Timestamp of the status envelope, or zero for recent rows.
    pub(crate) sent: u64,
}

/// When the row's session started; unknown for a row without a status.
fn started(row: &Row) -> Option<u64> {
    row.status.as_ref().map(|s| s.started)
}

/// Lowers `project`'s earliest start to `at`.
fn note_start(starts: &mut HashMap<String, u64>, project: &str, at: u64) {
    let first = starts.entry(project.to_owned()).or_insert(at);
    *first = (*first).min(at);
}

/// The session list: live rows in feed order, then exited rows newest
/// first. A session id is in at most one of the two.
#[derive(Default)]
pub(crate) struct Sessions {
    feed: Vec<Row>,
    recent: Vec<Row>,
    next_key: u64,
    /// The earliest start known for each project beyond its loaded rows:
    /// the hub's scoped `recent` figure, which covers unloaded pages, and
    /// the rows removed here by a delete or an archive.
    first_starts: HashMap<String, u64>,
    /// Projects whose loaded exited rows are expanded.
    expanded: std::collections::BTreeSet<String>,
    /// The last unscoped `recent` answer carried rows: an older unscoped
    /// page may exist. Scoped pages never touch it.
    more: bool,
    /// The hub's scoped `recent` total per project: the only source of a
    /// project's exited count. The unscoped answer's total is never
    /// stored here.
    totals: HashMap<String, usize>,
    /// Projects with a trigger while their scoped ask is in flight: the
    /// answer sends exactly one follow-up and clears the flag.
    dirty: std::collections::BTreeSet<String>,
    /// Archived rows per project, newest first, from the archived scoped
    /// `recent`: an archived session is on neither the exited rows nor
    /// the rail (`docs/tui.md`, "The session list").
    archived: BTreeMap<String, Vec<Row>>,
    /// The hub's archived scoped `recent` total per project: the only
    /// source of a project's archived count.
    archived_totals: HashMap<String, usize>,
    /// Projects with a trigger while their archived ask is in flight:
    /// the answer sends exactly one follow-up and clears the flag.
    archived_dirty: std::collections::BTreeSet<String>,
    /// Projects whose archived fold is open: their archived rows draw
    /// as exited rows under the fold head.
    archived_open: std::collections::BTreeSet<String>,
    /// The last row of the unscoped `recent` pages: `page_recent` sends
    /// its id as `before`. Scoped folds and pages never move it.
    unscoped_last: Option<SessionId>,
    /// The keepers the hub's feed counted, in id order: `None` until the
    /// first `keepers` line arrives, so no feed reads as no keepers the
    /// way an old hub's silence does. The close-all question counts and
    /// stops exactly this set.
    pub(crate) keepers: Option<Vec<SessionId>>,
}

/// One project's live sessions and loaded exited sessions, in display order.
pub(crate) struct Section<'a> {
    pub(crate) project: &'a str,
    pub(crate) name: String,
    /// The path the header's label comes from: the project's identity
    /// path, else a row's workspace; empty when no row has either.
    pub(crate) path: &'a str,
    pub(crate) start: Option<u64>,
    pub(crate) live: Vec<&'a Row>,
    pub(crate) exited: Vec<&'a Row>,
    pub(crate) shown_exited: usize,
    /// The hub's scoped total for the project: `None` means count the
    /// loaded rows.
    pub(crate) total: Option<usize>,
    /// Loaded archived rows, newest first.
    pub(crate) archived: Vec<&'a Row>,
    /// Shown archived rows while the fold is open.
    pub(crate) shown_archived: usize,
    /// The hub's archived scoped total for the project: `None` means
    /// count the loaded archived rows.
    pub(crate) archived_total: Option<usize>,
}

impl Section<'_> {
    /// Loaded exited rows that the collapsed section hides.
    pub(crate) fn hidden(&self) -> usize {
        self.exited.len() - self.shown_exited
    }
}

impl Sessions {
    /// All rows, feed first and then recent, without a project filter.
    pub(crate) fn all(&self) -> Vec<&Row> {
        self.feed.iter().chain(self.recent.iter()).collect()
    }

    /// Reveal every loaded exited row of this project for this terminal run.
    pub(crate) fn expand(&mut self, project: &str) {
        self.expanded.insert(project.to_owned());
    }

    /// Project sections: launch first, then the others by when their first
    /// session started, live or not, with loaded order breaking ties and a
    /// project with no known start last.
    /// A project holding only archived sessions still seeds a section,
    /// so its fold has somewhere to draw (`docs/tui.md`, "The session
    /// list").
    pub(crate) fn sections(&self, launch_project: Option<&str>) -> Vec<Section<'_>> {
        let mut sections: Vec<Section<'_>> = Vec::new();
        let live_recent = self.all();
        for row in live_recent
            .into_iter()
            .chain(self.archived.values().flatten())
        {
            if sections
                .iter()
                .any(|section| section.project == row.project)
            {
                continue;
            }
            let live: Vec<&Row> = self
                .feed
                .iter()
                .filter(|r| r.project == row.project && r.left.is_none())
                .collect();
            let mut exited: Vec<&Row> = self
                .feed
                .iter()
                .rev()
                .filter(|r| r.project == row.project && r.left.is_some())
                .chain(self.recent.iter().filter(|r| r.project == row.project))
                .collect();
            exited.sort_by_key(|row| std::cmp::Reverse(row.status.as_ref().map(|s| s.since)));
            let shown_exited = if self.expanded.contains(&row.project) {
                exited.len()
            } else {
                exited.len().min(3)
            };
            let start = self
                .all()
                .into_iter()
                .chain(self.archived.values().flatten())
                .find(|r| r.project == row.project && !r.workspace.is_empty())
                .map(|r| r.key);
            let total = self.totals.get(&row.project).copied();
            let mut archived: Vec<&Row> = self
                .archived
                .get(row.project.as_str())
                .map(|rows| rows.iter().collect())
                .unwrap_or_default();
            archived.sort_by_key(|row| std::cmp::Reverse(row.status.as_ref().map(|s| s.since)));
            let shown_archived = if self.archived_open.contains(&row.project) {
                archived.len()
            } else {
                0
            };
            let archived_total = self.archived_totals.get(&row.project).copied();
            let path = project_path(live.iter().chain(&exited).chain(&archived).copied());
            let name = std::path::Path::new(path)
                .file_name()
                .and_then(|n| n.to_str())
                .filter(|n| !n.is_empty())
                .unwrap_or(&row.project)
                .to_owned();
            sections.push(Section {
                project: &row.project,
                name,
                path,
                start,
                live,
                exited,
                shown_exited,
                total,
                archived,
                shown_archived,
                archived_total,
            });
        }
        sections.sort_by_key(|section| {
            let started = section
                .live
                .iter()
                .chain(&section.exited)
                .chain(&section.archived)
                .filter_map(|r| started(r))
                .chain(self.first_starts.get(section.project).copied())
                .min();
            (
                Some(section.project) != launch_project,
                started.is_none(),
                started,
            )
        });
        sections
    }

    /// Folds a `session_status` into the rows: an id already listed keeps
    /// its position and its key, a recent row moves into the feed, and a
    /// new id goes after the rows already there. A status means the
    /// session is live, so it clears `left`: a resumed session. A status
    /// is a late copy, and changes nothing, when it began before the one the
    /// row holds in the same process; if the row is exited, an equal timestamp
    /// keeps it exited too. A crashed row only accepts a status from a later
    /// process (`process_started`): resume rebuilds `since` from the log, which can
    /// predate a transient retry, while either subscription can deliver a
    /// late status from the dead process. A newer process supersedes the
    /// old process's state watermark. A status in the same millisecond also
    /// loses while the row waits and the new one does not (a tool call and
    /// its approval can share a millisecond).
    pub(crate) fn status(&mut self, row: Row) {
        // A status for an archived id unarchives it locally: the row
        // leaves the archived map and folds live, keeping its key, so
        // no id ever shows in both lists (`docs/tui.md`, "The session
        // list": opening an archived row resumes it the same way, which
        // unarchives it).
        let mut unarchived = None;
        for rows in self.archived.values_mut() {
            if let Some(at) = rows.iter().position(|kept| kept.id == row.id) {
                unarchived = Some(rows.remove(at).key);
            }
        }
        if unarchived.is_some() {
            self.archived.retain(|_, rows| !rows.is_empty());
        }
        if let Some(existing) = self.feed.iter_mut().find(|feed| feed.id == row.id) {
            if let (Some(left), Some(held)) = (existing.left, existing.status.as_ref())
                && !row.status.as_ref().is_some_and(|new| match left {
                    Left::Crashed
                        if new.process_started.is_none() && held.process_started.is_none() =>
                    {
                        (new.since, row.sent) > (held.since, existing.sent)
                    }
                    Left::Crashed => new.process_started > held.process_started,
                    Left::Exited => new.since > held.since,
                })
            {
                return;
            }
            if let (Some(held), Some(new)) = (existing.status.as_ref(), row.status.as_ref())
                && (new.process_started < held.process_started
                    || (new.process_started == held.process_started
                        && (new.since < held.since
                            || (new.since == held.since
                                && matches!(held.state, SessionState::Waiting { .. })
                                && !matches!(new.state, SessionState::Waiting { .. })))))
            {
                return;
            }
            let key = existing.key;
            *existing = row;
            existing.key = key;
            existing.left = None;
            return;
        }
        if let Some(at) = self.recent.iter().position(|recent| recent.id == row.id) {
            let key = self.recent.get(at).map_or(0, |recent| recent.key);
            self.recent.remove(at);
            let mut row = row;
            row.key = key;
            row.left = None;
            self.feed.push(row);
            return;
        }
        let mut row = row;
        row.key = unarchived.unwrap_or_else(|| self.fresh());
        row.left = None;
        self.feed.push(row);
    }

    /// Whether `id` is an exited row: one from `recent`, or a feed row
    /// marked left. A status that folds such a row live revives it, which
    /// changes its project's exited count.
    pub(crate) fn is_exited(&self, id: &SessionId) -> bool {
        self.recent.iter().any(|row| row.id == *id)
            || self
                .feed
                .iter()
                .any(|row| row.id == *id && row.left.is_some())
    }

    /// Whether `project` may hold exited sessions the terminal has not
    /// loaded: its stored exited total is past the exited rows held, or no
    /// total has arrived yet. A live status for an id the terminal has
    /// never seen may be one of them coming back.
    pub(crate) fn may_have_unloaded_exits(&self, project: &str) -> bool {
        let loaded = self
            .feed
            .iter()
            .filter(|row| row.project == project && row.left.is_some())
            .count()
            + self
                .recent
                .iter()
                .filter(|row| row.project == project)
                .count();
        self.total_for(project).is_none_or(|total| total > loaded)
    }

    /// Marks `id` left, keeping its position; an unknown id changes
    /// nothing, except that an archived id leaves the archived map, so
    /// no id ever shows in both lists.
    pub(crate) fn left(&mut self, id: &SessionId, how: Left) {
        for row in self.feed.iter_mut().chain(self.recent.iter_mut()) {
            if row.id == *id {
                row.left = Some(how);
                return;
            }
        }
        for rows in self.archived.values_mut() {
            rows.retain(|row| row.id != *id);
        }
        self.archived.retain(|_, rows| !rows.is_empty());
    }

    /// Folds an unscoped `recent` page into the rows: the first page
    /// replaces them, an older page appends. Neither adds an id already
    /// in the feed or, for an older page, already listed; a first page
    /// listing an id again keeps its key. An empty answer ends paging.
    /// The only writer of the unscoped cursor and `more()`: scoped folds
    /// never touch either. The answer's `total` is never stored here.
    pub(crate) fn recent(&mut self, rows: Vec<Row>, first: bool) {
        self.more = !rows.is_empty();
        if first {
            let old = std::mem::take(&mut self.recent);
            let mut kept = Vec::with_capacity(rows.len());
            for mut row in rows {
                if self.feed.iter().any(|feed| feed.id == row.id)
                    || kept.iter().any(|keep: &Row| keep.id == row.id)
                {
                    continue;
                }
                row.key = old
                    .iter()
                    .find(|recent| recent.id == row.id)
                    .map_or_else(|| self.fresh(), |recent| recent.key);
                kept.push(row);
            }
            self.recent = kept;
            // A first page replaces every row, scoped ones included, so
            // the cursor is the kept page's last row.
            self.unscoped_last = self.recent.last().map(|row| row.id.clone());
        } else {
            // An older page appends past the scoped rows, so the cursor
            // is the appended page's last row; an empty page keeps it.
            let mut last = None;
            for mut row in rows {
                if self.feed.iter().any(|feed| feed.id == row.id)
                    || self.recent.iter().any(|recent| recent.id == row.id)
                {
                    continue;
                }
                row.key = self.fresh();
                last = Some(row.id.clone());
                self.recent.push(row);
            }
            if last.is_some() {
                self.unscoped_last = last;
            }
        }
    }

    /// Appends a project-scoped `recent` page: rows of other projects
    /// stay untouched. A feed duplicate is skipped, as is an id an
    /// earlier page already listed, so scoped pages accumulate newest
    /// first. Never touches the unscoped cursor or `more()`.
    pub(crate) fn scoped(&mut self, rows: Vec<Row>) {
        // The hub already scoped the page to the project, so the fold
        // only deduplicates.
        for mut row in rows {
            if self.feed.iter().any(|feed| feed.id == row.id)
                || self.recent.iter().any(|recent| recent.id == row.id)
            {
                continue;
            }
            row.key = self.fresh();
            self.recent.push(row);
        }
    }

    /// Keeps the earliest start heard of for `project`.
    pub(crate) fn note_first_start(&mut self, project: &str, at: u64) {
        note_start(&mut self.first_starts, project, at);
    }

    /// Stores a scoped answer's total keyed by project: the only source
    /// of that project's exited count.
    pub(crate) fn note_total(&mut self, project: &str, total: usize) {
        self.totals.insert(project.to_owned(), total);
    }

    /// The stored scoped total for `project`: `None` means count the
    /// loaded rows.
    pub(crate) fn total_for(&self, project: &str) -> Option<usize> {
        self.totals.get(project).copied()
    }

    /// Drops every held total and dirty flag, on a reconnect: pending
    /// scoped ids match nothing afterwards. Rows stay.
    pub(crate) fn drop_all_totals(&mut self) {
        self.totals.clear();
        self.dirty.clear();
        self.archived_totals.clear();
        self.archived_dirty.clear();
    }

    /// Marks `project` dirty: a trigger arrived while its scoped ask is
    /// in flight, so the answer sends exactly one follow-up. The caller
    /// marks only while an ask for the project is in flight.
    pub(crate) fn mark_dirty(&mut self, project: &str) {
        self.dirty.insert(project.to_owned());
    }

    /// Clears `project`'s dirty flag: its follow-up went out, or its
    /// answer is dropped without one.
    pub(crate) fn clear_dirty(&mut self, project: &str) {
        self.dirty.remove(project);
    }

    /// Whether `project` owes exactly one follow-up scoped ask.
    pub(crate) fn is_dirty(&self, project: &str) -> bool {
        self.dirty.contains(project)
    }

    /// Replaces a project's archived rows with a fresh first page,
    /// retaining keys for sessions still present. Later pages append
    /// through `archived_scoped`; rows deleted while disconnected must
    /// not survive a fresh answer.
    pub(crate) fn archived_first_scoped(&mut self, project: &str, rows: Vec<Row>) {
        let old = self.archived.remove(project).unwrap_or_default();
        self.archived_scoped(project, rows);
        if let Some(rows) = self.archived.get_mut(project) {
            for row in rows {
                if let Some(kept) = old.iter().find(|kept| kept.id == row.id) {
                    row.key = kept.key;
                }
            }
        }
    }

    /// Appends an archived project-scoped `recent` page: rows of other
    /// projects stay untouched. An id an earlier archived page already
    /// listed is skipped, so archived pages accumulate newest first. An
    /// exited row already loaded moves into the archived map with its
    /// key, so an archived session is on neither the exited rows nor the
    /// rail (`docs/tui.md`, "The session list"). A live feed duplicate
    /// is skipped, so a stale archived answer never archives a live
    /// session. Never touches the unscoped cursor or `more()`.
    pub(crate) fn archived_scoped(&mut self, project: &str, rows: Vec<Row>) {
        // The hub already scoped the page to the project, so the fold
        // only deduplicates.
        for mut row in rows {
            if self
                .archived
                .get(project)
                .is_some_and(|kept| kept.iter().any(|kept| kept.id == row.id))
            {
                continue;
            }
            if self
                .feed
                .iter()
                .find(|feed| feed.id == row.id)
                .is_some_and(|feed| feed.left.is_none())
            {
                continue;
            }
            let key = if let Some(at) = self.feed.iter().position(|feed| feed.id == row.id) {
                self.feed.remove(at).key
            } else if let Some(at) = self.recent.iter().position(|recent| recent.id == row.id) {
                self.recent.remove(at).key
            } else {
                self.fresh()
            };
            row.key = key;
            self.archived
                .entry(project.to_owned())
                .or_default()
                .push(row);
        }
    }

    /// Stores an archived scoped answer's total keyed by project: the
    /// only source of that project's archived count.
    pub(crate) fn note_archived_total(&mut self, project: &str, total: usize) {
        self.archived_totals.insert(project.to_owned(), total);
    }

    /// The stored archived scoped total for `project`: `None` means
    /// count the loaded archived rows.
    pub(crate) fn archived_total_for(&self, project: &str) -> Option<usize> {
        self.archived_totals.get(project).copied()
    }

    /// Marks `project` archived-dirty: a trigger arrived while its
    /// archived ask is in flight, so the answer sends exactly one
    /// follow-up. The caller marks only while an ask for the project is
    /// in flight.
    pub(crate) fn mark_archived_dirty(&mut self, project: &str) {
        self.archived_dirty.insert(project.to_owned());
    }

    /// Clears `project`'s archived-dirty flag: its follow-up went out,
    /// or its answer is dropped without one.
    pub(crate) fn clear_archived_dirty(&mut self, project: &str) {
        self.archived_dirty.remove(project);
    }

    /// Whether `project` owes exactly one follow-up archived ask.
    pub(crate) fn is_archived_dirty(&self, project: &str) -> bool {
        self.archived_dirty.contains(project)
    }

    /// Opens `project`'s archived fold: its archived rows draw.
    pub(crate) fn open_archived(&mut self, project: &str) {
        self.archived_open.insert(project.to_owned());
    }

    /// Closes `project`'s archived fold: only its head draws.
    pub(crate) fn close_archived(&mut self, project: &str) {
        self.archived_open.remove(project);
    }

    /// Whether `project`'s archived fold is open.
    pub(crate) fn is_archived_open(&self, project: &str) -> bool {
        self.archived_open.contains(project)
    }

    /// Whether any archived row is loaded: an archived-only project
    /// still draws its section.
    pub(crate) fn has_archived(&self) -> bool {
        self.archived.values().any(|rows| !rows.is_empty())
    }

    /// Whether `id` names a loaded archived row.
    pub(crate) fn is_archived(&self, id: &SessionId) -> bool {
        self.archived.values().flatten().any(|row| row.id == *id)
    }

    /// How many archived rows are loaded for `project`.
    pub(crate) fn archived_loaded(&self, project: &str) -> usize {
        self.archived.get(project).map(Vec::len).unwrap_or(0)
    }

    /// The last loaded archived row's id for `project`: the next
    /// archived page's cursor.
    pub(crate) fn archived_before(&self, project: &str) -> Option<SessionId> {
        self.archived
            .get(project)
            .and_then(|rows| rows.last())
            .map(|row| row.id.clone())
    }

    /// The live feed rows, in feed order.
    pub(crate) fn live(&self) -> Vec<&Row> {
        self.feed.iter().filter(|row| row.left.is_none()).collect()
    }

    /// The live and crashed rows the rail draws as cards, in stable
    /// row-key order; exited rows and closing rows have no card.
    pub(crate) fn cards(&self) -> Vec<&Row> {
        let mut cards = BTreeMap::new();
        for row in &self.feed {
            if row.left != Some(Left::Exited)
                && !row.status.as_ref().is_some_and(|status| status.closing)
            {
                cards.insert(row.key, row);
            }
        }
        for row in &self.recent {
            if row.left == Some(Left::Crashed)
                && !row.status.as_ref().is_some_and(|status| status.closing)
            {
                cards.entry(row.key).or_insert(row);
            }
        }
        cards.into_values().collect()
    }

    /// Whether an older unscoped `recent` page may exist: the last
    /// unscoped answer carried rows.
    pub(crate) fn more(&self) -> bool {
        self.more
    }

    /// The last row of the unscoped `recent` pages, whose id pages the
    /// older unscoped rows. Scoped pages never move it.
    pub(crate) fn last_recent(&self) -> Option<&Row> {
        self.unscoped_last
            .as_ref()
            .and_then(|id| self.recent.iter().find(|row| &row.id == id))
    }

    /// The project of the newest row in this workspace, first row on ties.
    pub(crate) fn project_of(&self, workspace: &str) -> Option<&str> {
        self.all()
            .into_iter()
            .filter(|row| row.workspace == workspace)
            // min_by_key keeps the first row on equal timestamps.
            .min_by_key(|row| std::cmp::Reverse(row.status.as_ref().map(|status| status.since)))
            .map(|row| row.project.as_str())
    }

    /// Whether any row, live or exited, is in `workspace` inside git.
    pub(crate) fn in_git(&self, workspace: &str) -> bool {
        self.feed
            .iter()
            .chain(self.recent.iter())
            .any(|row| row.workspace == workspace && row.git)
    }

    /// The feed row for `id`, live or left; a recent-only row does not qualify.
    pub(crate) fn feed_row(&self, id: &SessionId) -> Option<&Row> {
        self.feed.iter().find(|row| row.id == *id)
    }

    /// The row for `id`, live, exited or archived.
    pub(crate) fn row(&self, id: &SessionId) -> Option<&Row> {
        self.feed
            .iter()
            .chain(self.recent.iter())
            .chain(self.archived.values().flatten())
            .find(|row| row.id == *id)
    }

    /// The row with `key`, live, exited or archived; a key naming no
    /// row opens nothing.
    pub(crate) fn by_key(&self, key: u64) -> Option<&Row> {
        self.feed
            .iter()
            .chain(self.recent.iter())
            .chain(self.archived.values().flatten())
            .find(|row| row.key == key)
    }

    /// A refusal shows on the row, in place of its detail, as well as a
    /// notice; an unknown id changes nothing. Archived rows draw, so
    /// they show notes the same way.
    pub(crate) fn note(&mut self, id: &SessionId, note: String) {
        for row in self
            .feed
            .iter_mut()
            .chain(self.recent.iter_mut())
            .chain(self.archived.values_mut().flatten())
        {
            if row.id == *id {
                row.note = Some(note);
                return;
            }
        }
    }

    /// Drops the row for `id`, live, exited or archived: an accepted
    /// delete. A first-page `recent` asked again fills the gap.
    pub(crate) fn remove(&mut self, id: &SessionId) {
        for row in self
            .feed
            .iter()
            .chain(&self.recent)
            .chain(self.archived.values().flatten())
            .filter(|row| row.id == *id)
        {
            if let Some(at) = started(row) {
                note_start(&mut self.first_starts, &row.project, at);
            }
        }
        self.feed.retain(|row| row.id != *id);
        self.recent.retain(|row| row.id != *id);
        self.archived
            .values_mut()
            .for_each(|rows| rows.retain(|row| row.id != *id));
        self.archived.retain(|_, rows| !rows.is_empty());
    }

    /// The next key: unique, never reused, even after a row drops.
    fn fresh(&mut self) -> u64 {
        let key = self.next_key;
        self.next_key = self.next_key.saturating_add(1);
        key
    }
}

/// A `session_status` state as its row's glyph names it, with what it
/// waits on: "approval: \<summary\>" or "question: \<summary\>".
fn state_of(state: &SessionState) -> (State, Option<String>) {
    match state {
        SessionState::Streaming | SessionState::Tool { .. } => (State::Working, None),
        SessionState::Retrying => (State::Retrying, None),
        SessionState::Waiting { waiting } => {
            let kind = match waiting.kind {
                WaitingKind::Approval => "approval",
                WaitingKind::Question => "question",
                WaitingKind::Offer => "offer",
            };
            (State::Waiting, Some(format!("{kind}: {}", waiting.summary)))
        }
        SessionState::Jobs => (State::Jobs, None),
        SessionState::Idle => (State::Idle, None),
    }
}

/// A feed row from a `session_status` envelope. "Cannot read" is a newer
/// `schema_version` than this terminal reads, or a payload that does not
/// parse: the row is [`State::Unreadable`].
pub(crate) fn from_status(envelope: &Envelope) -> Row {
    let status = (envelope.schema_version == contract::SCHEMA_VERSION)
        .then(|| {
            serde_json::from_value::<SessionStatus>(Value::Object(envelope.payload.clone())).ok()
        })
        .flatten();
    let Some(status) = status else {
        return Row {
            key: 0,
            id: envelope.session_id.clone(),
            name: String::new(),
            workspace: String::new(),
            project: String::new(),
            git: false,
            state: State::Unreadable,
            left: None,
            waiting: None,
            spend: 0.0,
            jobs: 0,
            delegates: 0,
            clients: 0,
            note: None,
            status: None,
            sent: envelope.ts,
        };
    };
    let (state, waiting) = state_of(&status.state);
    Row {
        status: Some(status.clone()),
        key: 0,
        id: envelope.session_id.clone(),
        name: status.name,
        workspace: status.workspace,
        project: status.project,
        git: status.git.is_some(),
        state,
        left: None,
        waiting,
        spend: status.spend.cost.unwrap_or(0.0) + status.spend.subscription_cost,
        jobs: status.jobs,
        delegates: status.delegates,
        clients: status.clients,
        note: None,
        sent: envelope.ts,
    }
}

/// The rows of a `recent` answer's `result`: `{"sessions":[…]}`, each
/// with its session, project, workspace, name, how it ended, and its last
/// status when it wrote one, plus the answer's `total`: the hub's count
/// of listed rows, `None` when it carries none or no integer. A row
/// without a session id is skipped.
pub(crate) fn recent_rows(result: &Value) -> (Vec<Row>, Option<usize>) {
    let total = result
        .get("total")
        .and_then(Value::as_u64)
        .and_then(|total| usize::try_from(total).ok());
    let rows = result
        .get("sessions")
        .and_then(Value::as_array)
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| {
                    let id = session.get("session_id").and_then(Value::as_str)?;
                    let status = session.get("status").and_then(|status| {
                        serde_json::from_value::<SessionStatus>(status.clone()).ok()
                    });
                    let (state, waiting, spend) = match &status {
                        None => (State::Idle, None, 0.0),
                        Some(status) => {
                            let (state, waiting) = state_of(&status.state);
                            (
                                state,
                                waiting,
                                status.spend.cost.unwrap_or(0.0) + status.spend.subscription_cost,
                            )
                        }
                    };
                    // A row without a last status ran nothing: no jobs,
                    // delegates or clients.
                    let (jobs, delegates, clients) = match &status {
                        None => (0, 0, 0),
                        Some(status) => (status.jobs, status.delegates, status.clients),
                    };
                    let how = match session.get("how").and_then(Value::as_str) {
                        Some("crashed") => Left::Crashed,
                        _ => Left::Exited,
                    };
                    Some(Row {
                        key: 0,
                        id: SessionId(id.to_owned()),
                        name: session
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        workspace: session
                            .get("workspace")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        git: status.as_ref().is_some_and(|status| status.git.is_some()),
                        project: session
                            .get("project")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        state,
                        left: Some(how),
                        waiting,
                        spend,
                        jobs,
                        delegates,
                        clients,
                        note: None,
                        status,
                        sent: 0,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    (rows, total)
}

/// The quit question's count line: how many sessions work, and of them
/// how many are also open elsewhere. The overlay draws it under its
/// title (`docs/tui.md`, "Quit").
pub(crate) fn quit_count(working: usize, elsewhere: usize) -> String {
    let sessions = if working == 1 {
        "1 session working".to_owned()
    } else {
        format!("{working} sessions working")
    };
    let elsewhere = if elsewhere == 0 {
        String::new()
    } else if elsewhere == 1 {
        ", 1 also open elsewhere".to_owned()
    } else {
        format!(", {elsewhere} also open elsewhere")
    };
    format!("{sessions}{elsewhere}")
}

/// The close-all question's count line: how many live top-level sessions
/// it counted, of them how many work, how many are also open
/// elsewhere, and how many keepers of gone sessions it counted. The
/// overlay draws it under its title (`docs/tui.md`, "Quit"). No
/// keepers keeps today's string.
pub(crate) fn close_all_count(
    sessions: usize,
    working: usize,
    elsewhere: usize,
    keepers: usize,
) -> String {
    let sessions = if sessions == 1 {
        "1 session".to_owned()
    } else {
        format!("{sessions} sessions")
    };
    let mut line = format!("{sessions}, {working} working, {elsewhere} open elsewhere");
    match keepers {
        0 => {}
        1 => line.push_str(", 1 keeper"),
        _ => line.push_str(&format!(", {keepers} keepers")),
    }
    line
}

/// A resume line on exit: the session's id and the command resuming
/// it. The terminal is restored first, and one line prints per live
/// session.
pub(crate) fn exit_line(id: &SessionId, hub: Option<&str>) -> String {
    let suffix = hub.map(|hub| format!(" --hub {hub}")).unwrap_or_default();
    format!("{}  fiber resume {}{suffix}", id.0, id.0)
}

/// The delete question on the foot: the session and that deleting is
/// permanent. Deleting through the hub is permanent, so the terminal
/// asks first, naming the session.
pub(crate) fn delete_line(row: &Row) -> String {
    format!(
        "Delete {} ({})? It cannot be undone · Enter delete · Esc keep",
        title(row),
        row.id.0
    )
}

/// The import offer's head: what the import copies and that what is
/// already here stays. The frame below draws the per-source legend
/// and the footer from the offer itself.
pub(crate) fn import_head() -> String {
    "Bring settings from another harness into this home? Skills, commands, instructions and MCP servers copy over; files already here are left behind, never overwritten."
        .to_owned()
}

/// The cascade question on the foot: the session and every session
/// `--cascade` would add, named and counted. The hub names them in its
/// refusal, and the terminal asks again with the set it would remove.
pub(crate) fn cascade_line(row: &Row, others: &[SessionId]) -> String {
    let names: Vec<&str> = others.iter().map(|id| id.0.as_str()).collect();
    let continued = if others.len() == 1 {
        format!("and 1 session that continues it: {}", names.join(", "))
    } else {
        format!(
            "and {} sessions that continue it: {}",
            others.len(),
            names.join(", ")
        )
    };
    format!(
        "Delete {} ({}) {}? It cannot be undone · Enter delete all · Esc keep",
        title(row),
        row.id.0,
        continued
    )
}

/// The row's name as home draws it, or its id when it never had one:
/// each control character draws as a space, so a name never breaks the
/// row's line or the delete question (`docs/tui.md`, "Naming the
/// session"). The stored name keeps its characters.
pub(crate) fn title(row: &Row) -> String {
    if row.name.is_empty() {
        row.id.0.clone()
    } else {
        crate::text::controls_to_space(&row.name)
    }
}

/// A row's state glyph, the one set home's list, the rail and the
/// terminal title share (`docs/tui.md`, "State glyphs").
pub(crate) fn glyph(row: &Row) -> &'static str {
    // The still form: a working row's spinner draws through the frame
    // clock, which spins the glyph the frame asks for.
    match (&row.left, &row.state) {
        (Some(Left::Exited), _) => "○",
        (Some(Left::Crashed), _) => "✗",
        (None, State::Working | State::Retrying | State::Jobs) => "●",
        (None, State::Waiting) => "!",
        (None, State::Idle) => "✓",
        (None, State::Unreadable) => "?",
    }
}

/// A row's line: the glyph, the name or the id, the detail, and the
/// workspace's last path segment outside the launch project, joined by
/// two spaces with empty parts left out.
pub(crate) fn line(row: &Row, launch_project: Option<&str>) -> String {
    line_with(row, launch_project, glyph(row))
}

/// A row's line with `glyph` drawn first: the frame's spinner while the
/// row works, else the still glyph.
pub(crate) fn line_with(row: &Row, launch_project: Option<&str>, glyph: &str) -> String {
    let name = title(row);
    let mut detail = row.note.clone().unwrap_or_default();
    if detail.is_empty() {
        if row.state == State::Unreadable {
            detail = "cannot attach".to_owned();
        } else {
            let mut parts = Vec::new();
            if let Some(waiting) = &row.waiting {
                parts.push(waiting.clone());
            }
            if row.spend > 0.0 {
                parts.push(crate::format::money(row.spend));
            }
            detail = parts.join(" · ");
        }
    }
    let mut segment = String::new();
    if Some(row.project.as_str()) != launch_project {
        segment = row
            .workspace
            .split('/')
            .rfind(|part| !part.is_empty())
            .unwrap_or_default()
            .to_owned();
    }
    [glyph.to_owned(), name, detail, segment]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("  ")
}

#[cfg(test)]
#[path = "home_tests.rs"]
mod tests;
#[cfg(test)]
pub(crate) use tests::home_test_rows;
