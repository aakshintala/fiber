//! Shell command hosting and the keeper's internal lines (`docs/tools.md`,
//! "The keeper").

use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender;

use serde::{Deserialize, Serialize};

use crate::{JobId, SessionId};

/// How many output frames and endings a hosted call may hold ahead of its
/// driver: past this the keeper's reader waits instead of buffering the
/// flood in the session (see #4054). 64 frames of at most 8 KiB are 512 KiB
/// standing. // ruling: #4054
pub const HOST_EVENT_QUEUE: usize = 64;

/// How many queued frames one runner pass takes: the pass copies its burst
/// about eight times over (the burst itself, the fresh bytes, the decoded
/// text, the splitter's carry and lines, the joined batch and its JSON), so
/// 16 frames of at most 8 KiB peak near 1 MiB transiently. Queue plus burst
/// stay under the handover's 4 MiB growth budget (see #4054). // ruling: #4054
pub const HOST_BURST_FRAMES: usize = 16;

/// The fixed request a delegate writes over its stdin socketpair.
pub const LIFELINE_QUERY: &[u8; 8] = b"FIBERQRY";
/// The fixed keeper reply is a tag plus four little-endian pid bytes.
pub const LIFELINE_REPLY_LEN: usize = 5;
/// Maximum time spent acquiring, writing and receiving a lifeline query.
pub const LIFELINE_QUERY_BOUND: std::time::Duration = std::time::Duration::from_secs(10);

/// Runs shell processes outside the session process.
pub trait CommandHost: Send + Sync {
    /// Starts a process and delivers its output and ending through `events`.
    /// The channel holds [`HOST_EVENT_QUEUE`] frames: a driver that falls
    /// behind applies backpressure to the keeper instead of queueing without
    /// bound. // ruling: #4054
    fn start(&self, spec: Spawn, events: SyncSender<HostEvent>) -> Result<Started, HostError>;
    /// The environment sets this host adds to every process it starts,
    /// beyond those in [`Spawn::env`].
    // The default is an empty list either way: `vec![]` changes no behaviour a consumer sees.
    #[cfg_attr(false, mutants::skip)]
    fn added_env(&self) -> Vec<(String, std::ffi::OsString)> {
        Vec::new()
    }
    /// Asks a running process to stop, returning whether it was known.
    fn stop(&self, id: &str) -> bool;
    /// Writes text into a process's terminal.
    fn write(&self, id: &str, text: &str) -> Result<(), HostError>;
    /// Names the job and files that survive the session's death. `lines` is
    /// whether the job delivers monitor lines, independent of `errors_path`.
    fn adopt(
        &self,
        id: &str,
        job_id: &JobId,
        output_path: &Path,
        errors_path: Option<&Path>,
        lines: bool,
    ) -> Result<(), HostError>;
}

/// A shell process to start. Arguments and environment may contain secrets,
/// so this type deliberately has no `Debug` implementation.
#[derive(Serialize, Deserialize)]
pub struct Spawn {
    /// The session's identifier for this hosted call.
    pub id: String,
    /// The executable.
    pub program: PathBuf,
    /// Arguments following the executable name.
    pub args: Vec<String>,
    /// The working directory.
    pub cwd: PathBuf,
    /// Explicit environment sets, applied after environment scrubbing.
    pub env: Vec<(String, String)>,
    /// Input and terminal setup.
    pub stdin: HostStdin,
    /// The deadline from process start, in milliseconds; no bound when absent.
    pub timeout_ms: Option<u64>,
    /// Maximum bytes across the process's output streams.
    pub output_cap: u64,
    /// Confinement settings and the session-owned protection baseline.
    pub sandbox: Option<Sandbox>,
}

/// Confinement carried to the keeper's command builder.
#[derive(Serialize, Deserialize)]
pub struct Sandbox {
    /// Whether operating-system confinement is enabled.
    pub enabled: bool,
    /// Extra writable paths.
    pub allow_write: Vec<PathBuf>,
    /// Paths hidden from the command.
    pub deny_read: Vec<PathBuf>,
    /// Fiber home, excluded from ordinary command access.
    pub fiber_home: PathBuf,
    /// The workspace confinement root.
    pub workspace: PathBuf,
    /// The session's protection baseline, when one was acquired.
    pub baseline: Option<PathBuf>,
}

/// The only input modes a hosted shell command accepts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostStdin {
    /// No input pipe.
    Null,
    /// A pseudo-terminal owned by the keeper.
    Pty,
    /// A Unix socketpair whose peer remains open in the keeper.
    SocketPair,
}

/// A started process's group, for read-only liveness probes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Started {
    /// The process group id.
    pub pgid: u32,
    /// The process start time, used to distinguish a reused process id.
    pub start_time: u64,
}

/// A hosted operation could not reach or start its process.
#[derive(Debug, thiserror::Error)]
#[error("hosted call {id}: {io}")]
pub struct HostError {
    /// The hosted call identifier.
    pub id: String,
    /// The underlying failure's text.
    pub io: String,
}

/// One output stream from a hosted process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stream {
    /// Standard output, or a combined ordinary shell stream.
    Out,
    /// Standard error, kept separately for monitors.
    Err,
}

/// A hosted process's reaped ending.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exit {
    /// The shell's exit code, when it exited normally.
    pub code: Option<i32>,
    /// The terminating signal, when it was signalled.
    pub signal: Option<i32>,
    /// The keeper stopped it at its deadline.
    pub timed_out: bool,
    /// The keeper stopped it at its output cap.
    pub output_cap: bool,
    /// The keeper had begun stopping it before it ended. A stop that
    /// reaches the keeper after the ending does not set it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub stopped: bool,
    /// The first job output file that could not be written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_write_failure: Option<std::path::PathBuf>,
}

/// Output and endings delivered to the session's shell driver.
#[derive(Debug)]
pub enum HostEvent {
    /// Bytes read before the process's ending.
    Output {
        /// The stream that produced these bytes.
        stream: Stream,
        /// Raw bytes; decoding belongs to the shell driver.
        bytes: Vec<u8>,
    },
    /// The process ended and its output readers drained.
    Exit(Exit),
}

/// Session-to-keeper control lines. The stdin pipe is a separate lifeline.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToKeeper {
    /// Start a tool call.
    Start(Spawn),
    /// Stop a tool call or adopted job.
    Stop(String),
    /// Write to a terminal.
    Write {
        /// The hosted call identifier.
        id: String,
        /// Text to write.
        text: String,
    },
    /// Hand the process to a job after `job_started` is durable.
    Adopt {
        /// The hosted call identifier.
        id: String,
        /// The job the session opened.
        job_id: JobId,
        /// Absolute path to the job's output file.
        output_path: PathBuf,
        /// Absolute path to a monitor's error file, when separate.
        errors_path: Option<PathBuf>,
        /// Whether the job delivers monitor lines to the model.
        lines: bool,
    },
    /// The session has durably written this call's job ending.
    Confirmed(String),
    /// A normal session shutdown, rather than a crash. `Shutdown(true)`
    /// is the frozen keeper-stop line: `fiber stop` and `/close all`
    /// deliver exactly `{"shutdown":true}` on a keeper's crashed-socket,
    /// so a newer Fiber stops any older keeper. The encoding never
    /// changes; a new stop shape would strand older keepers.
    Shutdown(bool),
    /// A resuming session asks which session this keeper holds. It changes
    /// nothing: the keeper answers [`FromKeeper::Identity`].
    Identify(SessionId),
    /// The identified session asks the keeper to release the log and hand
    /// over its jobs. `true` is the only valid value.
    Handover(bool),
    /// The resuming session holds the lock and is ready for the jobs' output
    /// as frames. `true` is the only valid value.
    Adopted(bool),
}

/// Keeper-to-session control lines. Output encoding happens at the process
/// boundary, not in the shell driver.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FromKeeper {
    /// Process creation succeeded.
    Started {
        /// The hosted call identifier.
        id: String,
        /// The new process group id.
        pgid: u32,
        /// The process start time, used to distinguish a reused process id.
        start_time: u64,
    },
    /// Process creation failed.
    Failed {
        /// The hosted call identifier.
        id: String,
        /// The spawn failure's text.
        error: String,
    },
    /// Bytes read from a process pipe or terminal.
    Output {
        /// The hosted call identifier.
        id: String,
        /// The originating stream.
        stream: Stream,
        /// Base64-encoded bytes.
        bytes: String,
    },
    /// A reaped process whose pipe readers have drained.
    Exit {
        /// The hosted call identifier.
        id: String,
        /// The process ending, flattened into the wire object.
        #[serde(flatten)]
        exit: Exit,
    },
    /// The session this keeper holds, answering [`ToKeeper::Identify`].
    Identity {
        /// The held session.
        session_id: SessionId,
    },
    /// The log is released and the jobs below are the session's again; an
    /// empty list means the keeper has none left.
    Handover {
        /// The jobs still accounted for, each with its files.
        running: Vec<KeptJob>,
    },
    /// Every handed-over job now sends its output as frames. `true` is the
    /// only valid value.
    AdoptDone(bool),
}

/// A job a keeper hands to a resuming session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptJob {
    /// The keeper's identifier for the hosted call.
    pub id: String,
    /// The durable job.
    pub job_id: JobId,
    /// Absolute path to the job's output file.
    pub output_path: PathBuf,
    /// Absolute path to a monitor's error file, when separate.
    pub errors_path: Option<PathBuf>,
    /// Whether the keeper still holds the job's terminal input.
    pub tty: bool,
    /// Whether the job delivers monitor lines to the model.
    pub lines: bool,
}

#[cfg(test)]
#[path = "keeper_tests.rs"]
mod tests;
