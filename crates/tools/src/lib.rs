//! The built-in tools (`docs/tools.md`). Reached only through the tool seam
//! (`docs/architecture.md`).

mod ask_user;
mod compact;
mod edit;
mod error;
mod files;
mod guidelines;
mod image;
#[cfg(test)]
#[path = "job_timing_tests.rs"]
mod job_timing_tests;
mod name_session;
mod pdf;
#[cfg(test)]
#[path = "picture_timing_tests.rs"]
mod picture_timing_tests;
mod read;
mod reviewer_notes;
mod reviewer_notes_save;
mod search;
mod session_list;
mod session_message;
mod session_search;
mod shell;
mod skill;
#[cfg(test)]
mod test_off;
mod tool_search;
mod tool_util;
mod web_fetch;
mod web_search;
mod write;

pub use ask_user::AskUser;
pub use compact::Compact;
pub use edit::Edit;
pub use files::{Files, PathGuard, PathLocks};
pub use image::ImageChild;
pub use name_session::NameSession;
pub use read::Read;
pub use reviewer_notes_save::ReviewerNotesSave;
pub use search::{find_main, grep_main};
pub use session_list::SessionList;
pub use session_message::SessionMessage;
pub use session_search::SessionSearch;
pub use shell::ReplacedEnd;
pub use shell::Shell;
pub use shell::guard::guard_note;
pub use shell::hosted::override_write_failure;
pub use shell::hosted::{adopted_end, adopted_flooded_end};
pub use shell::hosted::{keeper_spawn, kept_end};
pub use shell::restored::{AdoptedRun, AdoptedSink};
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use shell::sandbox::Prepared;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use shell::sandbox::SetupError as SandboxSetupError;
pub use shell::sandbox::check_available as sandbox_check_available;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub use shell::sandbox::prepare;
pub use shell::sandbox::protected::baseline::BASELINE_IDENTITY_BOUND;
pub use shell::sandbox::protected::{
    ProtectedPaths, ProtectedPathsOpenError, Registering, Report as ProtectedReport,
    RestoreFailure as ProtectedRestoreFailure,
};
pub use shell::sandbox::{Settings as SandboxSettings, Unavailable as SandboxUnavailable};
pub use skill::Skill;
pub use tool_search::ToolSearch;
pub use web_fetch::WebFetch;
pub use web_search::{BackendSearch, HostedSearch};
pub use write::Write;
