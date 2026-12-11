//! Complete process readers for tests that must not inherit the runner's ancestry.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, mpsc::Receiver, mpsc::Sender};
use std::time::Duration;

use support::peer::{EffectiveUid, ExitState, Pid, ProcessRead, ReadError};

/// A process reader for tests that need either unrelated or scripted ancestry.
#[derive(Debug, Default)]
pub enum ProcessReadScript {
    /// Reports an unrelated process with complete ancestry ending at PID 1.
    #[default]
    Unrelated,
    /// Reads process details from the supplied per-pid script. The boxed
    /// table keeps the unrelated default variant compact.
    #[allow(
        clippy::large_enum_variant,
        reason = "keep the default reader variant compact"
    )]
    Scripted(Box<ScriptedReads>),
}

/// Per-pid process data and controlled behavior for [`ProcessReadScript::Scripted`].
#[derive(Debug)]
pub struct ScriptedReads {
    /// Effective uid of the process making the reads.
    pub current: EffectiveUid,
    /// Effective uid by process id; missing entries are unreadable.
    pub euids: HashMap<Pid, EffectiveUid>,
    /// Parent process id by process id; missing entries are unreadable.
    pub parents: HashMap<Pid, Pid>,
    /// Full argument vector by process id; missing entries are unreadable.
    pub argvs: HashMap<Pid, Vec<Vec<u8>>>,
    /// Exit state by process id; missing entries are unreadable.
    pub exit_states: HashMap<Pid, ExitState>,
    /// Process ids whose effective uid reads are forced to be unreadable.
    pub unreadable_euid: HashSet<Pid>,
    /// Process ids whose parent reads are forced to be unreadable.
    pub unreadable_parent: HashSet<Pid>,
    /// Process ids whose argument-vector reads are forced to be unreadable.
    pub unreadable_argv: HashSet<Pid>,
    /// Process ids whose exit-state reads are forced to be unreadable.
    pub unreadable_exit_state: HashSet<Pid>,
    /// Parent values by process id: the first read returns the first pid and
    /// later reads keep returning the second.
    pub parent_after: HashMap<Pid, (Pid, Pid)>,
    /// Exit states by process id: the first read returns the first state and
    /// later reads keep returning the second.
    pub exit_state_after: HashMap<Pid, (ExitState, ExitState)>,
    /// Shared count of parent reads by process id.
    pub parent_reads: Arc<Mutex<HashMap<Pid, usize>>>,
    /// Shared count of exit-state reads by process id.
    pub exit_state_reads: Arc<Mutex<HashMap<Pid, usize>>>,
    /// A one-shot gate for the first parent read: signal `entered`, then wait
    /// for the test-owned release receiver within the supplied bound.
    pub pause_first_parent: Option<(Sender<()>, Mutex<Receiver<()>>, Duration)>,
    /// A one-shot gate for the first argv read: signal `entered`, then wait
    /// for the test-owned release receiver within the supplied bound.
    pub pause_first_argv: Option<(Sender<()>, Mutex<Receiver<()>>, Duration)>,
}

impl Default for ScriptedReads {
    fn default() -> Self {
        Self {
            current: EffectiveUid(0),
            euids: HashMap::new(),
            parents: HashMap::new(),
            argvs: HashMap::new(),
            exit_states: HashMap::new(),
            unreadable_euid: HashSet::new(),
            unreadable_parent: HashSet::new(),
            unreadable_argv: HashSet::new(),
            unreadable_exit_state: HashSet::new(),
            parent_after: HashMap::new(),
            exit_state_after: HashMap::new(),
            parent_reads: Arc::new(Mutex::new(HashMap::new())),
            exit_state_reads: Arc::new(Mutex::new(HashMap::new())),
            pause_first_parent: None,
            pause_first_argv: None,
        }
    }
}

impl ProcessReadScript {
    /// Builds a scripted reader from its process table.
    pub fn scripted(reads: ScriptedReads) -> Self {
        Self::Scripted(Box::new(reads))
    }
}

impl ProcessRead for ProcessReadScript {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        match self {
            Self::Unrelated => Ok(EffectiveUid(12_345)),
            Self::Scripted(reads) => Ok(reads.current),
        }
    }

    fn euid(&self, pid: Pid) -> Result<EffectiveUid, ReadError> {
        match self {
            Self::Unrelated => Ok(EffectiveUid(12_345)),
            Self::Scripted(reads) => {
                if reads.unreadable_euid.contains(&pid) {
                    return Err(ReadError::Unreadable {
                        pid,
                        what: "euid",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    });
                }
                reads.euids.get(&pid).copied().ok_or(ReadError::Unreadable {
                    pid,
                    what: "euid",
                    error_kind: std::io::ErrorKind::Other,
                    raw_os_error: None,
                })
            }
        }
    }

    fn parent(&self, pid: Pid) -> Result<Pid, ReadError> {
        match self {
            Self::Unrelated => Ok(if pid == Pid(1) { Pid(0) } else { Pid(1) }),
            Self::Scripted(reads) => {
                let (first_parent_call, read_number) = {
                    let mut counts = support::lock(&reads.parent_reads);
                    let first_parent_call = counts.values().all(|count| *count == 0);
                    let count = counts.entry(pid).or_default();
                    let read_number = *count;
                    *count = count.saturating_add(1);
                    (first_parent_call, read_number)
                };

                if first_parent_call
                    && let Some((entered, release, within)) = &reads.pause_first_parent
                {
                    entered.send(()).unwrap_or(());
                    crate::Deadline::after(*within)
                        .recv_or_fail(&support::lock(release), "the first parent read release");
                }

                if reads.unreadable_parent.contains(&pid) {
                    return Err(ReadError::Unreadable {
                        pid,
                        what: "parent",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    });
                }
                if let Some((first, later)) = reads.parent_after.get(&pid).copied() {
                    return Ok(if read_number == 0 { first } else { later });
                }
                reads
                    .parents
                    .get(&pid)
                    .copied()
                    .ok_or(ReadError::Unreadable {
                        pid,
                        what: "parent",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    })
            }
        }
    }

    fn exit_state(&self, pid: Pid) -> Result<ExitState, ReadError> {
        match self {
            Self::Unrelated => Ok(ExitState::Alive),
            Self::Scripted(reads) => {
                let read_number = {
                    let mut counts = support::lock(&reads.exit_state_reads);
                    let count = counts.entry(pid).or_default();
                    let read_number = *count;
                    *count = count.saturating_add(1);
                    read_number
                };
                if reads.unreadable_exit_state.contains(&pid) {
                    return Err(ReadError::Unreadable {
                        pid,
                        what: "stat",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    });
                }
                if let Some((first, later)) = reads.exit_state_after.get(&pid).copied() {
                    return Ok(if read_number == 0 { first } else { later });
                }
                reads
                    .exit_states
                    .get(&pid)
                    .copied()
                    .ok_or(ReadError::Unreadable {
                        pid,
                        what: "stat",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    })
            }
        }
    }

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        match self {
            Self::Unrelated => {
                if pid == Pid(1) {
                    Ok(vec![b"/sbin/init".to_vec()])
                } else {
                    Err(ReadError::Unreadable {
                        pid,
                        what: "argv",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    })
                }
            }
            Self::Scripted(reads) => {
                if let Some((entered, release, within)) = &reads.pause_first_argv {
                    let mut release = support::lock(release);
                    let has_run = match release.try_recv() {
                        Err(std::sync::mpsc::TryRecvError::Empty) => false,
                        Ok(()) => true,
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                            entered.send(()).unwrap_or(());
                            crate::Deadline::after(*within)
                                .recv_or_fail(&release, "the first argv read release");
                            false
                        }
                    };
                    if !has_run {
                        entered.send(()).unwrap_or(());
                        crate::Deadline::after(*within)
                            .recv_or_fail(&release, "the first argv read release");
                    }
                    // Keep the public gate shape unchanged: a queued unit records
                    // that this gate has fired, and later calls restore the marker.
                    let (used_tx, used_rx) = std::sync::mpsc::channel();
                    used_tx.send(()).unwrap_or(());
                    *release = used_rx;
                }
                if reads.unreadable_argv.contains(&pid) {
                    return Err(ReadError::Unreadable {
                        pid,
                        what: "argv",
                        error_kind: std::io::ErrorKind::Other,
                        raw_os_error: None,
                    });
                }
                reads.argvs.get(&pid).cloned().ok_or(ReadError::Unreadable {
                    pid,
                    what: "argv",
                    error_kind: std::io::ErrorKind::Other,
                    raw_os_error: None,
                })
            }
        }
    }
}

#[cfg(test)]
#[path = "process_read_tests.rs"]
mod tests;
