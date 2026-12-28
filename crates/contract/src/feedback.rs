//! The feedback seam (`docs/architecture.md`, "The call rules"): the
//! report builder lives in `cli`, which `tui` may not call, so `contract`
//! defines the writer type and `main` injects it. Vocabulary only: no
//! behaviour beyond the types both sides name.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::SessionId;
use crate::codes::ErrorCode;

/// Writes a feedback report for `description` and the workspace and session
/// on screen when there is one, with the screen's captured frame shapes, and
/// returns its path with the issue link: the injected writer `main` supplies,
/// so the TUI names this seam and never `cli`.
pub type WriteFeedback = Arc<
    dyn Fn(&str, Option<&Path>, Option<&SessionId>, &[FrameShape]) -> Result<FeedbackDone, String>
        + Send
        + Sync,
>;

/// How many painted frames the screen keeps for a feedback report: 20
/// wheel steps at 3 rows cover 60 rows, more than a 48-row screen, so a
/// full screen of scrolling stays in the ring. Picked, not measured.
pub const RING_DEPTH: usize = 20;

/// One colour channel of a shaped cell: the 16 ANSI names, an 8-bit
/// index, a truecolour triple, or the terminal default. Closed, so the
/// report renderer matches it exhaustively and no other value can reach
/// the wire. Holds no glyph and no string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeColor {
    /// The terminal default.
    Reset,
    /// ANSI black.
    Black,
    /// ANSI red.
    Red,
    /// ANSI green.
    Green,
    /// ANSI yellow.
    Yellow,
    /// ANSI blue.
    Blue,
    /// ANSI magenta.
    Magenta,
    /// ANSI cyan.
    Cyan,
    /// ANSI white.
    Gray,
    /// ANSI bright black.
    DarkGray,
    /// ANSI bright red.
    LightRed,
    /// ANSI bright green.
    LightGreen,
    /// ANSI bright yellow.
    LightYellow,
    /// ANSI bright blue.
    LightBlue,
    /// ANSI bright magenta.
    LightMagenta,
    /// ANSI bright cyan.
    LightCyan,
    /// ANSI bright white.
    White,
    /// An 8-bit colour index.
    Indexed(u8),
    /// A truecolour triple.
    Rgb(u8, u8, u8),
}

/// One shaped cell's painted style: foreground, background, underline
/// colour and modifier bits, each the value the paint pass left on the
/// cell. Holds no glyph and no string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StyleValue {
    /// The cell's painted foreground.
    pub fg: ShapeColor,
    /// The cell's painted background.
    pub bg: ShapeColor,
    /// The cell's painted underline colour.
    pub ul: ShapeColor,
    /// The cell's modifier bits, passed through opaquely.
    pub mods: u16,
}

/// What a shaped cell holds: blank or content, a wide lead's
/// continuation, or a cell the diff omits. Closed, so the report
/// renderer matches it exhaustively.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    /// A blank narrow cell.
    Blank,
    /// A content narrow cell.
    Content,
    /// A column continuing a wide lead.
    Continuation,
    /// A cell the diff omits.
    Exempt,
}

/// One shaped cell: its kind, whether it leads a wide cell, and its
/// palette slot. Fields stay private so only the constructor builds
/// one: no string or glyph can be smuggled into a shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapeCell {
    kind: ShapeKind,
    wide: bool,
    style: usize,
}

impl ShapeCell {
    /// Builds the cell the encoder classified: its kind, whether it
    /// leads a wide cell, and its palette slot.
    pub fn new(kind: ShapeKind, wide: bool, style: usize) -> Self {
        Self { kind, wide, style }
    }

    /// What the cell holds.
    pub fn kind(&self) -> ShapeKind {
        self.kind
    }

    /// Whether the cell leads a wide cell.
    pub fn wide(&self) -> bool {
        self.wide
    }

    /// The cell's slot in its frame's palette.
    pub fn style(&self) -> usize {
        self.style
    }
}

/// One shaped row: its cells, in column order. Built only through the
/// constructor, so no string or glyph can be smuggled into a shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShapeRow {
    cells: Vec<ShapeCell>,
}

impl ShapeRow {
    /// Builds a row from its cells, in column order.
    pub fn new(cells: impl IntoIterator<Item = ShapeCell>) -> Self {
        Self {
            cells: cells.into_iter().collect(),
        }
    }

    /// The row's cells, in column order.
    pub fn cells(&self) -> &[ShapeCell] {
        &self.cells
    }
}

/// One captured frame's shape: its geometry, the scroll state that
/// produced it, its palette and its rows, oldest first in the ring.
/// Holds no glyph and no string.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrameShape {
    /// The frame's width in cells.
    pub width: u16,
    /// The frame's height in cells.
    pub height: u16,
    /// The top wrapped row while scrolled up; `None` follows.
    pub top: Option<usize>,
    /// Whether newer rows wait below the viewport.
    pub has_new: bool,
    /// The frame's styles by first appearance.
    pub palette: Vec<StyleValue>,
    /// The frame's rows, top first.
    pub rows: Vec<ShapeRow>,
}

/// Classifies one cell's width for the shape alphabet, from flags and a
/// width alone, never a symbol string: widths 0 and 1 are narrow, 2 is
/// wide with one continuation, and 3 or more is wide with `width - 1`
/// continuations. Exempt short-circuits with no trailing: the diff
/// omits these cells. Returns the kind, whether the cell leads a wide
/// cell, and how many continuations follow it.
pub fn encode_cell(width: u16, blank: bool, exempt: bool) -> (ShapeKind, bool, u16) {
    if exempt {
        return (ShapeKind::Exempt, false, 0);
    }
    let kind = if blank {
        ShapeKind::Blank
    } else {
        ShapeKind::Content
    };
    match width {
        0 | 1 => (kind, false, 0),
        _ => (kind, true, width - 1),
    }
}

/// Reads the structured `doctor` report the CLI prints and the `/doctor`
/// view shows: the injected reader `main` supplies, so the TUI names
/// this seam and never `cli`. A failure carries the capture's text, as
/// the headless door prints it.
pub type ReadDoctor = Arc<dyn Fn() -> Result<DoctorReport, String> + Send + Sync>;

/// One accepted startup report, shared by the plain-text CLI and `/doctor`.
/// It holds facts, not a rendered transcript, so consumers cannot drift by
/// interpreting display text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorReport {
    /// Whether startup passed, or every blocking line with its fix.
    pub verdict: DoctorVerdict,
    /// Fiber's own version, permissions, MCP count and optional guide notice.
    pub fiber: DoctorFiber,
    /// The selected model and the credential source it uses, when known.
    pub model: DoctorModel,
    /// Installed providers, in readiness order with the default provider first.
    pub providers: Vec<DoctorProvider>,
    /// Declared extension secrets that are not stored or cannot be read.
    pub extensions: Vec<DoctorExtensionSecret>,
    /// Hub state and the detail lists captured from its environment.
    pub hub: DoctorHub,
    /// The log directory and newest error and crash, when present.
    pub logs: DoctorLogs,
}

/// The startup outcome; the blocked case carries its adjacent fix lines.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoctorVerdict {
    /// A session can start.
    Ready,
    /// A session cannot start for these reasons.
    Blocked {
        /// Blocking lines, in startup order, each with its fix.
        blockers: Vec<String>,
    },
}

/// The facts grouped under Fiber.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorFiber {
    /// The version text, including the short build commit when available.
    pub version: String,
    /// The permission mode, if configuration loaded.
    pub permissions: Option<String>,
    /// Number of configured MCP servers, if configuration loaded.
    pub mcp_servers: Option<usize>,
    /// Whether Fiber home has no installed user guide.
    pub user_guide_missing: bool,
}

/// The selected default model and its provider credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorModel {
    /// The configured model, if one was readable.
    pub name: Option<String>,
    /// The provider that resolved the model, if it is installed.
    pub provider: Option<String>,
    /// Whether no signed-in provider has a reviewer model source.
    pub reviewer_model_missing: bool,
    /// The selected credential label and source, when the provider is known.
    pub credential: Option<DoctorCredential>,
}

/// The reviewer-model finding shared by the plain-text CLI and `/doctor`.
pub fn doctor_reviewer_line(model: &DoctorModel) -> Option<&'static str> {
    model
        .reviewer_model_missing
        .then_some("reviewer model is not set: run `fiber setup --reviewer-model <provider/model>`")
}

/// How ready one provider's credential source is, without validating it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum DoctorReadiness {
    /// A non-empty environment value or an existing source was found.
    Found,
    /// The source is read by extension or command code that doctor does not run.
    NotChecked,
    /// No usable source was found.
    Missing,
}

/// One provider and its selected and alternate credential labels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorProvider {
    /// The provider label shown to the person.
    pub name: String,
    /// Readiness used to order this provider among its peers.
    pub readiness: DoctorReadiness,
    /// Credential labels, alphabetical, with source and presence only.
    pub credentials: Vec<DoctorCredential>,
    /// Whether this is the provider used by the configured default model.
    pub is_default: bool,
    /// A models.dev match warning, without changing startup readiness.
    pub models_dev_warning: Option<String>,
}

/// A credential label and its source; it never contains the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCredential {
    /// The configured label.
    pub label: String,
    /// The non-secret source description.
    pub source: DoctorCredentialSource,
    /// Whether presence was found, not checked, or missing.
    pub readiness: DoctorReadiness,
}

/// Where a provider credential is sourced, without the credential value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoctorCredentialSource {
    /// Stored under this credential path.
    Stored {
        /// The path relative to Fiber home.
        path: String,
    },
    /// Read from an environment variable.
    Environment {
        /// The variable's name.
        name: String,
    },
    /// Read from a file.
    File {
        /// The file path.
        path: String,
    },
    /// Read by a command, which doctor never runs.
    Command {
        /// The command's program name, without arguments.
        program: String,
    },
    /// Read by provider extension code, which doctor never runs.
    Extension {
        /// The extension-declared source description.
        description: String,
    },
    /// No source was configured or stored.
    Missing,
    /// The source could not be inspected safely.
    Unreadable {
        /// Why the source could not be inspected.
        reason: String,
    },
}

/// A missing secret declared by an enabled extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorExtensionSecret {
    /// The extension that declares the secret.
    pub extension: String,
    /// The secret name used by `fiber login`.
    pub name: String,
    /// Whether the secret is missing or could not be inspected.
    pub status: DoctorExtensionSecretStatus,
}

/// Why an extension secret is listed in the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoctorExtensionSecretStatus {
    /// The secret is missing and this command stores it.
    Missing {
        /// The login command that stores the secret.
        login: String,
    },
    /// The secret could not be inspected.
    Unreadable {
        /// Why the secret could not be inspected.
        reason: String,
    },
}

/// Hub state and the environment lists available to a session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorHub {
    /// Whether the local hub is running and its environment was captured.
    pub state: DoctorHubState,
    /// PATH entries, in source order.
    pub path: Vec<String>,
    /// Other environment variable names, in source order.
    pub variables: Vec<String>,
    /// How the hub obtained its environment, when it is known.
    pub source: Option<String>,
}

/// The local hub state relevant to startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DoctorHubState {
    /// No hub socket answered.
    NotRunning,
    /// A hub answered and returned its environment.
    Running,
    /// The hub could not be reached for another reason.
    Unknown {
        /// The connection failure.
        reason: String,
    },
    /// The hub runs, but its environment could not be read.
    EnvironmentUnknown {
        /// Why the environment is unknown.
        reason: String,
    },
}

/// The log directory and its newest diagnostic files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorLogs {
    /// The directory containing diagnostic logs.
    pub directory: PathBuf,
    /// The newest error line, if any.
    pub newest_error: Option<DoctorLogError>,
    /// The newest crash file, if any.
    pub newest_crash: Option<DoctorCrash>,
}

/// The newest error record and the path that opens its log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorLogError {
    /// The file name within the log directory.
    pub file: String,
    /// The path to open when the row is activated.
    pub path: PathBuf,
    /// Its age in the report's injected clock.
    pub age: String,
    /// The diagnostic error code.
    pub code: ErrorCode,
    /// The diagnostic error message.
    pub message: String,
}

/// The newest crash file and its age.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DoctorCrash {
    /// The crash file path to open when the row is activated.
    pub path: PathBuf,
    /// Its age in the report's injected clock.
    pub age: String,
}

/// Reads only the first startup blocker line and whether its fix is a key.
pub type ReadDoctorBlocker = Arc<dyn Fn() -> Option<(String, bool)> + Send + Sync>;

/// The instruction printed when a report is too long for its issue link.
pub const ATTACH_INSTRUCTION: &str =
    "The full report was too long for a link: attach the report file.";

/// What a feedback write returns: the report's path and its issue link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeedbackDone {
    /// The report file written under the current directory.
    pub path: PathBuf,
    /// The new-issue link carrying the report, or its description.
    pub link: String,
    /// True when the link carries the description fallback, so the person attaches the report file.
    pub attach: bool,
}

#[cfg(test)]
#[path = "feedback_tests.rs"]
mod tests;
