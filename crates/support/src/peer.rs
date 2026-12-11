//! Kernel process identity for socket attribution (`docs/permissions.md`,
//! "Sessions on the sockets"): the peer process id of an accepted local
//! socket, and the parent and owner walk from any process to PID 1. This
//! module knows nothing of Fiber commands; hub and doors recognize the
//! session shape at their own refusal boundaries.

use std::time::Duration;

use crate::clock::Clock;
use std::collections::HashSet;
use std::os::unix::net::UnixStream;

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
compile_error!("socket process attribution is supported only on Linux and macOS");

/// The kernel could not report a peer process id for the socket.
#[derive(Debug, thiserror::Error)]
pub enum PeerCredentialError {
    /// The socket has no local peer process the kernel reports.
    #[error("the socket has no local peer process: {0}")]
    Unavailable(#[from] std::io::Error),
}

/// A kernel process id. Distinct from an effective uid so one never passes
/// where the other belongs (`docs/code-quality.md`, "Types").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pid(pub u32);

/// A kernel-reported effective uid. Distinct from a process id so one never
/// passes where the other belongs (`docs/code-quality.md`, "Types").
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EffectiveUid(pub u32);

/// Whether kernel process state says that a process is exiting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitState {
    /// The process is not in an exiting state.
    Alive,
    /// The process has set `PF_EXITING` but is not yet a zombie.
    Exiting,
    /// The process is in the kernel's `Z` or `X` state.
    Dead,
}

impl std::fmt::Display for Pid {
    // `docs/errors.md` does not promise formatting for internal kernel ids.
    #[cfg_attr(false, mutants::skip)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl std::fmt::Display for EffectiveUid {
    // `docs/errors.md` does not promise formatting for internal kernel ids.
    #[cfg_attr(false, mutants::skip)]
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// The peer process id the kernel reports for an accepted local socket:
/// `SO_PEERCRED` on Linux, `LOCAL_PEERPID` on macOS. A failure is an
/// error, never silence: the caller fails closed on it.
pub fn peer_pid(stream: &UnixStream) -> Result<Pid, PeerCredentialError> {
    peer_pid_inner(stream)
}

/// One strict ancestor: its pid and its kernel-reported effective uid. The
/// walk never reads argument vectors; the caller reads them only for the
/// processes whose effective uid matches its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// The ancestor's pid.
    pub pid: Pid,
    /// The ancestor's kernel-reported effective uid.
    pub euid: EffectiveUid,
}

/// A walk that could not be completed. Names the pid whose data was
/// unreadable, the read that failed and its position in the walk, so the hub
/// can record a faithful diagnostic and the caller can name the pid in its
/// `from_session` rejection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteWalk {
    /// The pid whose process data could not be read.
    pub pid: Pid,
    /// Which read failed, such as `status`, `stat`, `cmdline`, `euid`,
    /// `parent` or `argv`.
    pub what: &'static str,
    /// The operating-system error kind returned by the failed read.
    pub error_kind: std::io::ErrorKind,
    /// The raw operating-system error code, when one was reported.
    pub raw_os_error: Option<i32>,
    /// The failing pid's depth from the socket peer, with its parent at 1.
    pub depth: usize,
    /// The child whose parent read led the walk to the failing pid.
    pub child: Pid,
}

impl IncompleteWalk {
    fn from_read_error(error: ReadError, depth: usize, child: Pid) -> Self {
        match error {
            ReadError::Unreadable {
                pid,
                what,
                error_kind,
                raw_os_error,
            } => Self {
                pid,
                what,
                error_kind,
                raw_os_error,
                depth,
                child,
            },
        }
    }

    fn from_read_error_at(error: ReadError, pid: Pid, depth: usize, child: Pid) -> Self {
        let mut incomplete = Self::from_read_error(error, depth, child);
        incomplete.pid = pid;
        incomplete
    }

    fn invalid(pid: Pid, what: &'static str, depth: usize, child: Pid) -> Self {
        Self {
            pid,
            what,
            error_kind: std::io::ErrorKind::InvalidData,
            raw_os_error: None,
            depth,
            child,
        }
    }
}

/// What a process-data read can refuse with. Every variant names the pid,
/// so [`ancestors`] and the refusal paths name it too.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ReadError {
    /// The process's data could not be read.
    #[error("process {pid}: {what}")]
    Unreadable {
        /// The process whose data could not be read.
        pid: Pid,
        /// Which read failed, such as `status`, `stat` or `cmdline`.
        what: &'static str,
        /// The operating-system error kind, or the parser's invalid-data kind.
        error_kind: std::io::ErrorKind,
        /// The raw operating-system error code, when one was reported.
        raw_os_error: Option<i32>,
    },
}

impl ReadError {
    fn invalid(pid: Pid, what: &'static str, error_kind: std::io::ErrorKind) -> Self {
        Self::Unreadable {
            pid,
            what,
            error_kind,
            raw_os_error: None,
        }
    }

    fn from_io(pid: Pid, what: &'static str, error: std::io::Error) -> Self {
        Self::Unreadable {
            pid,
            what,
            error_kind: error.kind(),
            raw_os_error: error.raw_os_error(),
        }
    }
}

/// Independent kernel reads of one process's identity: the caller's own
/// effective uid, and any process's effective uid, parent pid and full
/// argument vector including `argv[0]`. Each read stands alone, so an
/// unreadable one fails without touching the others.
pub trait ProcessRead {
    /// The calling process's kernel-reported effective uid.
    fn current_euid(&self) -> Result<EffectiveUid, ReadError>;
    /// The process's kernel-reported effective uid.
    fn euid(&self, pid: Pid) -> Result<EffectiveUid, ReadError>;
    /// The process's kernel-reported parent pid, `Pid(0)` for PID 1.
    fn parent(&self, pid: Pid) -> Result<Pid, ReadError>;
    /// Whether kernel process state says that this process is exiting.
    /// Readers without an exit-state source treat it as alive.
    fn exit_state(&self, _pid: Pid) -> Result<ExitState, ReadError> {
        Ok(ExitState::Alive)
    }
    /// The process's full kernel argument vector, including `argv[0]`.
    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError>;
}

/// The kernel's own process data: `/proc` on Linux, `sysctl` on macOS.
#[derive(Debug, Clone, Copy, Default)]
pub struct KernelProcessRead;

impl ProcessRead for KernelProcessRead {
    fn current_euid(&self) -> Result<EffectiveUid, ReadError> {
        Ok(EffectiveUid(rustix::process::geteuid().as_raw()))
    }

    fn euid(&self, pid: Pid) -> Result<EffectiveUid, ReadError> {
        euid_of(pid)
    }

    fn parent(&self, pid: Pid) -> Result<Pid, ReadError> {
        parent_of(pid)
    }

    #[cfg(target_os = "linux")]
    fn exit_state(&self, pid: Pid) -> Result<ExitState, ReadError> {
        parse_exit_state(&read_proc(pid, "stat")?, pid)
    }

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        argv_of(pid)
    }
}

/// A single kernel ancestry read, with the target's parent and every
/// matching strict ancestor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessWalk {
    /// The first strict ancestor, or `None` when the target has no parent.
    pub parent_pid: Option<Pid>,
    /// The second strict ancestor, or `None` when the parent has no parent.
    pub grandparent_pid: Option<Pid>,
    /// Whether the same-owner direct parent is a keeper process.
    pub parent_is_keeper: bool,
    /// Matching strict ancestors, nearest first.
    pub matched_pids: Vec<Pid>,
}

/// A process walk stopped at a requested boundary, or completed without
/// reaching it. A complete miss is distinct from an unreadable walk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BoundedProcessWalk {
    /// The matching ancestors read before the boundary or end of the tree.
    pub walk: ProcessWalk,
    /// Whether the peer or one of its ancestors was the boundary pid.
    pub reached_boundary: bool,
}

/// Every strict ancestor of `pid` through PID 1, nearest first. Reads each
/// ancestor's effective uid and parent pid but never an argument vector.
/// PID 1 is treated as root if its effective uid cannot be read. An
/// unreadable effective uid for any other pid or unreadable parent pid ends
/// the walk naming that pid, as does a repeated pid (a kernel-data cycle) or
/// a 4097th ancestor before PID 1 (an unbounded walk), except that a
/// just-read parent that exits mid-walk re-reads the child's parent once
/// and continues only from a changed parent, which proves the child was
/// reparented (`docs/permissions.md`, "Sessions on the sockets"). PID 1
/// itself always terminates the walk.
pub fn ancestors(pid: Pid, read: &dyn ProcessRead) -> Result<Vec<ProcessInfo>, IncompleteWalk> {
    ancestors_until(pid, read, None).map(|(ancestors, _)| ancestors)
}

fn ancestors_until(
    pid: Pid,
    read: &dyn ProcessRead,
    boundary: Option<Pid>,
) -> Result<(Vec<ProcessInfo>, bool), IncompleteWalk> {
    if boundary == Some(pid) {
        return Ok((Vec::new(), true));
    }
    collect_ancestors(pid, pid, None, read, boundary, AncestorReads::new(pid))
}

fn ancestors_after_reparent(
    root: Pid,
    child: Pid,
    parent: Pid,
    read: &dyn ProcessRead,
    boundary: Option<Pid>,
    retained: Vec<ProcessInfo>,
) -> Result<(Vec<ProcessInfo>, bool), IncompleteWalk> {
    collect_ancestors(
        root,
        child,
        Some(parent),
        read,
        boundary,
        AncestorReads::with_prefix(root, retained),
    )
}

struct AncestorReads {
    ancestors: Vec<ProcessInfo>,
    children: Vec<Pid>,
    seen: HashSet<Pid>,
}

impl AncestorReads {
    fn new(root: Pid) -> Self {
        let mut seen = HashSet::new();
        seen.insert(root);
        Self {
            ancestors: Vec::new(),
            children: Vec::new(),
            seen,
        }
    }

    fn with_prefix(root: Pid, ancestors: Vec<ProcessInfo>) -> Self {
        let mut state = Self::new(root);
        let mut child = root;
        for ancestor in &ancestors {
            state.children.push(child);
            child = ancestor.pid;
            state.seen.insert(ancestor.pid);
        }
        state.ancestors = ancestors;
        state
    }
}

fn collect_ancestors(
    root: Pid,
    mut child: Pid,
    mut first_parent: Option<Pid>,
    read: &dyn ProcessRead,
    boundary: Option<Pid>,
    mut state: AncestorReads,
) -> Result<(Vec<ProcessInfo>, bool), IncompleteWalk> {
    loop {
        let mut parent = match first_parent.take() {
            Some(parent) => parent,
            None => match read.parent(child) {
                Ok(parent) => parent,
                Err(error) => {
                    // A parent listed on the preceding read may have exited.
                    // Drop it and re-read its child's parent once, continuing
                    // only from a changed parent, which proves reparenting.
                    let depth = state.ancestors.len();
                    if depth == 0 {
                        return Err(IncompleteWalk::from_read_error(error, 0, root));
                    }
                    let Some(previous) = state.children.last().copied() else {
                        return Err(IncompleteWalk::from_read_error(error, depth, root));
                    };
                    state.ancestors.pop();
                    state.children.pop();
                    let reread = match read.parent(previous) {
                        Ok(parent) => parent,
                        Err(error) => {
                            let child = state.children.last().copied().unwrap_or(root);
                            return Err(IncompleteWalk::from_read_error(
                                error,
                                state.ancestors.len(),
                                child,
                            ));
                        }
                    };
                    if reread == child {
                        return Err(IncompleteWalk::from_read_error(error, depth, previous));
                    }
                    // The re-read observes `previous`'s current parent, so the
                    // walk continues from there instead of reading an exited pid.
                    child = previous;
                    reread
                }
            },
        };
        if parent == Pid(0) {
            return Ok((state.ancestors, false));
        }
        let depth = state.ancestors.len() + 1;
        if !state.seen.insert(parent) {
            return Err(IncompleteWalk::invalid(parent, "parent", depth, child));
        }
        let euid = match read.euid(parent) {
            Ok(euid) => euid,
            Err(_) if parent == Pid(1) => EffectiveUid(0),
            Err(error) => {
                // The just-read parent may have exited. Re-read the child's
                // parent once and continue only from a changed parent.
                let reread = match read.parent(child) {
                    Ok(parent) => parent,
                    Err(error) => {
                        let child = state.children.last().copied().unwrap_or(root);
                        return Err(IncompleteWalk::from_read_error(
                            error,
                            state.ancestors.len(),
                            child,
                        ));
                    }
                };
                if reread == parent {
                    return Err(IncompleteWalk::from_read_error(error, depth, child));
                }
                parent = reread;
                if parent == Pid(0) {
                    return Ok((state.ancestors, false));
                }
                let depth = state.ancestors.len() + 1;
                if !state.seen.insert(parent) {
                    return Err(IncompleteWalk::invalid(parent, "parent", depth, child));
                }
                match read.euid(parent) {
                    Ok(euid) => euid,
                    Err(_) if parent == Pid(1) => EffectiveUid(0),
                    Err(error) => {
                        return Err(IncompleteWalk::from_read_error(error, depth, child));
                    }
                }
            }
        };
        if boundary == Some(parent) {
            return Ok((state.ancestors, true));
        }
        if parent == Pid(1) {
            state.ancestors.push(ProcessInfo { pid: parent, euid });
            return Ok((state.ancestors, false));
        }
        if state.ancestors.len() >= 4096 {
            return Err(IncompleteWalk::invalid(parent, "parent", depth, child));
        }
        state.ancestors.push(ProcessInfo { pid: parent, euid });
        state.children.push(child);
        child = parent;
    }
}

/// Every strict ancestor of `peer_pid` whose argument vector the
/// `predicate` matches, nearest first. The caller's own effective uid is
/// read first; an argument vector is read only for an ancestor sharing it,
/// so a foreign-owned ancestor contributes nothing and its arguments are
/// never read. An unreadable owner, parent, or same-owner argument vector
/// names its pid. The accepted socket peer's own arguments are never read:
/// only strict ancestors are walked.
pub fn walk_ancestors<F, K>(
    peer_pid: Pid,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
    predicate: F,
    is_keeper: K,
) -> Result<ProcessWalk, IncompleteWalk>
where
    F: FnMut(&[Vec<u8>]) -> bool,
    K: FnMut(&[Vec<u8>]) -> bool,
{
    walk_ancestors_bounded(peer_pid, None, read, clock, predicate, is_keeper).map(|walk| walk.walk)
}

/// Walks strict ancestors only through `boundary`, reporting a complete
/// miss separately from unreadable process data. The peer itself counts as
/// reaching the boundary without reading its arguments.
pub fn walk_ancestors_until<F, K>(
    peer_pid: Pid,
    boundary: Pid,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
    predicate: F,
    is_keeper: K,
) -> Result<BoundedProcessWalk, IncompleteWalk>
where
    F: FnMut(&[Vec<u8>]) -> bool,
    K: FnMut(&[Vec<u8>]) -> bool,
{
    walk_ancestors_bounded(peer_pid, Some(boundary), read, clock, predicate, is_keeper)
}

fn walk_ancestors_bounded<F, K>(
    peer_pid: Pid,
    boundary: Option<Pid>,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
    mut predicate: F,
    mut is_keeper: K,
) -> Result<BoundedProcessWalk, IncompleteWalk>
where
    F: FnMut(&[Vec<u8>]) -> bool,
    K: FnMut(&[Vec<u8>]) -> bool,
{
    if boundary == Some(peer_pid) {
        return Ok(BoundedProcessWalk {
            walk: ProcessWalk {
                parent_pid: None,
                grandparent_pid: None,
                parent_is_keeper: false,
                matched_pids: Vec::new(),
            },
            reached_boundary: true,
        });
    }
    let current = read
        .current_euid()
        .map_err(|error| IncompleteWalk::from_read_error_at(error, peer_pid, 0, peer_pid))?;
    let (mut ancestors, mut reached_boundary) = ancestors_until(peer_pid, read, boundary)?;
    loop {
        let parent_pid = ancestors
            .first()
            .map(|ancestor| ancestor.pid)
            .or_else(|| reached_boundary.then_some(boundary).flatten());
        let grandparent_pid = ancestors.get(1).map(|ancestor| ancestor.pid).or_else(|| {
            (reached_boundary && ancestors.len() == 1)
                .then_some(boundary)
                .flatten()
        });
        let mut matched_pids = Vec::new();
        let mut parent_is_keeper = false;
        let mut child = peer_pid;
        let mut recollected = None;
        for (index, ancestor) in ancestors.iter().enumerate() {
            if ancestor.euid == current {
                match read.argv(ancestor.pid) {
                    Ok(argv) => {
                        if index == 0 {
                            parent_is_keeper = is_keeper(&argv);
                        }
                        if predicate(&argv) {
                            matched_pids.push(ancestor.pid);
                        }
                    }
                    Err(error) if is_empty_cmdline(&error) || is_missing_cmdline(&error) => {
                        let new_parent =
                            resolve_empty_argv(ancestor.pid, child, index + 1, error, read, clock)?;
                        if new_parent != ancestor.pid {
                            let retained = ancestors.iter().take(index).cloned().collect();
                            let (next, next_reached) = ancestors_after_reparent(
                                peer_pid, child, new_parent, read, boundary, retained,
                            )?;
                            recollected = Some((next, next_reached));
                            break;
                        }
                    }
                    Err(error) => {
                        return Err(IncompleteWalk::from_read_error(error, index + 1, child));
                    }
                }
            }
            child = ancestor.pid;
        }
        if let Some((next, next_reached)) = recollected {
            ancestors = next;
            reached_boundary = next_reached;
            continue;
        }
        return Ok(BoundedProcessWalk {
            walk: ProcessWalk {
                parent_pid,
                grandparent_pid,
                parent_is_keeper,
                matched_pids,
            },
            reached_boundary,
        });
    }
}

/// A `cmdline` read of a live process that returned no words.
fn is_empty_cmdline(error: &ReadError) -> bool {
    matches!(
        error,
        ReadError::Unreadable {
            error_kind: std::io::ErrorKind::InvalidData,
            ..
        }
    )
}

/// A `cmdline` read that finds the process gone: `/proc/<pid>/cmdline` is
/// `NotFound` once the process has exited.
fn is_missing_cmdline(error: &ReadError) -> bool {
    matches!(
        error,
        ReadError::Unreadable {
            what: "cmdline",
            error_kind: std::io::ErrorKind::NotFound,
            ..
        }
    )
}

/// Re-reads `child`'s parent once after `pid`'s argument vector proved
/// unreadable because `pid` is exiting or gone. A changed parent proves the
/// child was reparented and the walk continues from it; an unchanged or
/// unreadable parent leaves the walk incomplete as `cmdline_exiting` with the
/// original error.
fn reread_exiting_parent(
    pid: Pid,
    child: Pid,
    mut original: IncompleteWalk,
    read: &dyn ProcessRead,
) -> Result<Pid, IncompleteWalk> {
    match read.parent(child) {
        Ok(parent) if parent != pid => Ok(parent),
        Ok(_) | Err(_) => {
            original.what = "cmdline_exiting";
            Err(original)
        }
    }
}

fn resolve_empty_argv(
    pid: Pid,
    child: Pid,
    depth: usize,
    error: ReadError,
    read: &dyn ProcessRead,
    clock: &dyn Clock,
) -> Result<Pid, IncompleteWalk> {
    let missing = is_missing_cmdline(&error);
    let original = IncompleteWalk::from_read_error(error, depth, child);
    if missing {
        // The process is already gone, so there is no state to wait for.
        return reread_exiting_parent(pid, child, original, read);
    }
    let deadline = clock.now() + Duration::from_millis(100);
    loop {
        match read.exit_state(pid) {
            Ok(ExitState::Alive) => return Err(original),
            Ok(ExitState::Dead) | Err(_) => {
                return reread_exiting_parent(pid, child, original, read);
            }
            Ok(ExitState::Exiting) => {
                let now = clock.now();
                if now >= deadline {
                    let mut incomplete = original;
                    incomplete.what = "cmdline_exiting";
                    return Err(incomplete);
                }
                clock.sleep(Duration::from_millis(5).min(deadline.saturating_duration_since(now)));
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn peer_pid_inner(stream: &UnixStream) -> Result<Pid, PeerCredentialError> {
    use std::os::unix::io::AsFd as _;
    let credential =
        rustix::net::sockopt::socket_peercred(stream.as_fd()).map_err(std::io::Error::from)?;
    let pid = u32::try_from(credential.pid.as_raw_pid())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "a negative peer pid"))?;
    Ok(Pid(pid))
}

#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "getsockopt LOCAL_PEERPID on a borrowed Unix socket: the fd is open, the option level and name are fixed, and the out buffer is a sized int"
)]
fn peer_pid_inner(stream: &UnixStream) -> Result<Pid, PeerCredentialError> {
    use std::os::unix::io::AsRawFd as _;
    let mut peer: libc::c_int = 0;
    let mut length =
        libc::socklen_t::try_from(std::mem::size_of::<libc::c_int>()).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "peer pid size exceeds socklen_t",
            )
        })?;
    // SAFETY: the socket fd is open for the call, the level and option
    // name are the fixed LOCAL_PEERPID pair, and `peer` with `length`
    // is a sized int the kernel fills or fails.
    let read = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_LOCAL,
            libc::LOCAL_PEERPID,
            (&mut peer as *mut libc::c_int).cast::<libc::c_void>(),
            &mut length,
        )
    };
    if read != 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    u32::try_from(peer)
        .map(Pid)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidData, "a negative peer pid"))
        .map_err(PeerCredentialError::Unavailable)
}

#[cfg(target_os = "linux")]
fn proc_path(pid: Pid, file: &str) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("/proc/{}/{file}", pid.0))
}

#[cfg(target_os = "linux")]
fn read_proc(pid: Pid, file: &'static str) -> Result<Vec<u8>, ReadError> {
    std::fs::read(proc_path(pid, file)).map_err(|error| ReadError::from_io(pid, file, error))
}

/// The second value of the `Uid:` line of `/proc/<pid>/status`: the
/// effective uid, after the real uid.
#[cfg(target_os = "linux")]
fn parse_status_euid(bytes: &[u8], pid: Pid) -> Result<EffectiveUid, ReadError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ReadError::invalid(pid, "status", std::io::ErrorKind::InvalidData))?;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("Uid:") {
            let euid = fields
                .nth(1)
                .and_then(|field| field.parse::<u32>().ok())
                .map(EffectiveUid)
                .ok_or_else(|| {
                    ReadError::invalid(pid, "status", std::io::ErrorKind::InvalidData)
                })?;
            return Ok(euid);
        }
    }
    Err(ReadError::invalid(
        pid,
        "status",
        std::io::ErrorKind::InvalidData,
    ))
}

/// The parent pid after the last `)` of `/proc/<pid>/stat`: the command
/// name itself may hold spaces and parentheses.
#[cfg(target_os = "linux")]
fn parse_stat_parent(bytes: &[u8], pid: Pid) -> Result<Pid, ReadError> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| ReadError::invalid(pid, "stat", std::io::ErrorKind::InvalidData))?;
    let after = text
        .rsplit_once(')')
        .map(|(_, tail)| tail)
        .ok_or_else(|| ReadError::invalid(pid, "stat", std::io::ErrorKind::InvalidData))?;
    after
        .split_whitespace()
        .nth(1)
        .and_then(|field| field.parse::<u32>().ok())
        .map(Pid)
        .ok_or_else(|| ReadError::invalid(pid, "stat", std::io::ErrorKind::InvalidData))
}

/// The exit state and `flags` field of `/proc/<pid>/stat`: the command name
/// can contain parentheses, so fields are read after its last `)`.
#[cfg(target_os = "linux")]
fn parse_exit_state(bytes: &[u8], pid: Pid) -> Result<ExitState, ReadError> {
    let invalid = || ReadError::invalid(pid, "stat", std::io::ErrorKind::InvalidData);
    let text = std::str::from_utf8(bytes).map_err(|_| invalid())?;
    let after = text
        .rsplit_once(')')
        .map(|(_, tail)| tail)
        .ok_or_else(invalid)?;
    let mut fields = after.split_whitespace();
    let state = fields.next().ok_or_else(invalid)?;
    // After the state come ppid, pgrp, session, tty_nr and tpgid, then flags
    // (field 9 of `proc_pid_stat(5)`); minflt follows it.
    let flags = fields
        .nth(5)
        .and_then(|field| field.parse::<u64>().ok())
        .ok_or_else(invalid)?;
    if matches!(state, "Z" | "X") {
        Ok(ExitState::Dead)
    } else if flags & 0x4 != 0 {
        Ok(ExitState::Exiting)
    } else {
        Ok(ExitState::Alive)
    }
}

/// The NUL-separated words of `/proc/<pid>/cmdline`: one trailing NUL ends
/// the last word rather than starting an empty one.
#[cfg(target_os = "linux")]
fn parse_cmdline_argv(bytes: &[u8], pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
    let mut words: Vec<Vec<u8>> = bytes
        .split(|byte| *byte == 0)
        .map(|word| word.to_vec())
        .collect();
    if words.last().is_some_and(|last| last.is_empty()) {
        words.pop();
    }
    if words.is_empty() {
        return Err(ReadError::invalid(
            pid,
            "cmdline",
            std::io::ErrorKind::InvalidData,
        ));
    }
    Ok(words)
}

#[cfg(target_os = "linux")]
fn euid_of(pid: Pid) -> Result<EffectiveUid, ReadError> {
    parse_status_euid(&read_proc(pid, "status")?, pid)
}

#[cfg(target_os = "linux")]
fn parent_of(pid: Pid) -> Result<Pid, ReadError> {
    parse_stat_parent(&read_proc(pid, "stat")?, pid)
}

#[cfg(target_os = "linux")]
fn argv_of(pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
    parse_cmdline_argv(&read_proc(pid, "cmdline")?, pid)
}

/// Whether `candidate` is `dir` itself or lives under it. The match ends at
/// a directory separator, so a sibling lane's longer same-prefixed directory
/// never matches.
#[must_use]
pub fn within_dir(dir: &std::path::Path, candidate: &std::path::Path) -> bool {
    candidate.starts_with(dir)
}

/// The parent pid and effective uid of one process from the kernel's
/// `proc_bsdshortinfo` (`bsd/sys/proc_info.h`): `pbsi_ppid` is the parent,
/// and `pbsi_uid` is the effective uid beside the real `pbsi_ruid`.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_pidinfo PROC_PIDT_SHORTBSDINFO into a caller-sized proc_bsdshortinfo: the pid converts losslessly, the flavor and zero arg are fixed, and the buffer is exactly one structure the kernel fills or fails"
)]
fn bsdinfo_of(pid: Pid) -> Result<libc::proc_bsdshortinfo, ReadError> {
    let pid_arg = libc::c_int::try_from(pid.0)
        .map_err(|_| ReadError::invalid(pid, "pid", std::io::ErrorKind::InvalidInput))?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let size =
        libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdshortinfo>()).map_err(|_| {
            ReadError::invalid(pid, "proc_bsdshortinfo", std::io::ErrorKind::InvalidInput)
        })?;
    // SAFETY: `pid_arg` is the wanted pid, the flavor and zero arg select
    // the short bsd info of that pid, and `info` with `size` is one whole
    // `proc_bsdshortinfo` of plain integers the kernel fills or fails.
    let read = unsafe {
        libc::proc_pidinfo(
            pid_arg,
            libc::PROC_PIDT_SHORTBSDINFO,
            0,
            info.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };
    if read != size {
        return Err(ReadError::from_io(
            pid,
            "proc_bsdshortinfo",
            std::io::Error::last_os_error(),
        ));
    }
    // SAFETY: the call above filled every byte or failed, and the size
    // check holds a whole structure.
    Ok(unsafe { info.assume_init() })
}

/// The next NUL-terminated word and what follows it.
#[cfg(any(target_os = "macos", test))]
fn take_word(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    let end = bytes.iter().position(|byte| *byte == 0)?;
    let word = bytes.get(..end)?;
    let rest = bytes.get(end..)?.strip_prefix(&[0])?;
    Some((word, rest))
}

/// The argument vector from a `KERN_PROCARGS2` buffer: `argc`, the exec
/// path, zero padding, then exactly `argc` words. A short, wordless or
/// wordless-first buffer reads as unreadable, never as a shorter vector:
/// padding zeros are skipped only before the first word, so a corrupt
/// buffer fails instead of shifting words.
#[cfg(any(target_os = "macos", test))]
fn parse_procargs2(bytes: &[u8], pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
    let missing = || ReadError::invalid(pid, "argv", std::io::ErrorKind::InvalidData);
    let argc_at: [u8; 4] = bytes
        .get(..4)
        .ok_or_else(missing)?
        .try_into()
        .ok()
        .ok_or_else(missing)?;
    let want = usize::try_from(i32::from_ne_bytes(argc_at))
        .ok()
        .ok_or_else(missing)?;
    if want == 0 {
        return Err(missing());
    }
    let Some((exec, mut rest)) = take_word(bytes.get(4..).ok_or_else(missing)?) else {
        return Err(missing());
    };
    if exec.is_empty() {
        return Err(missing());
    }
    while let Some(next) = rest.strip_prefix(&[0]) {
        rest = next;
    }
    let mut argv = Vec::new();
    for _ in 0..want {
        let Some((word, next)) = take_word(rest) else {
            return Err(missing());
        };
        argv.push(word.to_vec());
        rest = next;
    }
    if argv.first().is_some_and(|first| first.is_empty()) {
        return Err(missing());
    }
    Ok(argv)
}

#[cfg(any(target_os = "macos", test))]
fn sysctl_mib(pid: Pid, ctl_kern: i32, query: i32) -> Result<[i32; 3], ReadError> {
    let pid = i32::try_from(pid.0)
        .map_err(|_| ReadError::invalid(pid, "pid", std::io::ErrorKind::InvalidInput))?;
    Ok([ctl_kern, query, pid])
}

#[cfg(any(target_os = "macos", test))]
fn argv_from_sysctl(
    pid: Pid,
    mut mib: [i32; 3],
    mut query: impl FnMut(&mut [i32; 3], Option<&mut [u8]>, &mut usize) -> std::io::Result<()>,
) -> Result<Vec<Vec<u8>>, ReadError> {
    let mut length = 0usize;
    query(&mut mib, None, &mut length).map_err(|error| ReadError::from_io(pid, "argv", error))?;
    if length == 0 || length > 1 << 20 {
        return Err(ReadError::invalid(
            pid,
            "argv",
            std::io::ErrorKind::InvalidData,
        ));
    }
    let mut buffer = vec![0u8; length];
    query(&mut mib, Some(&mut buffer), &mut length)
        .map_err(|error| ReadError::from_io(pid, "argv", error))?;
    buffer.truncate(length);
    parse_procargs2(&buffer, pid)
}

#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
fn euid_of(pid: Pid) -> Result<EffectiveUid, ReadError> {
    Ok(EffectiveUid(bsdinfo_of(pid)?.pbsi_uid))
}

#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
fn parent_of(pid: Pid) -> Result<Pid, ReadError> {
    Ok(Pid(bsdinfo_of(pid)?.pbsi_ppid))
}

#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "sysctl KERN_PROCARGS2 with a fixed mib: the name pointer and count are fixed, the size probe passes no buffers, and the fill passes a buffer the first call sized"
)]
fn argv_of(pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
    let mib = sysctl_mib(pid, libc::CTL_KERN, libc::KERN_PROCARGS2)?;
    argv_from_sysctl(pid, mib, |mib, buffer, length| {
        let old = buffer.map_or(std::ptr::null_mut(), |bytes| {
            bytes.as_mut_ptr().cast::<libc::c_void>()
        });
        // SAFETY: `mib` is three valid ints, the size probe passes a null
        // buffer, and the fill passes the sized mutable output buffer.
        let result =
            unsafe { libc::sysctl(mib.as_mut_ptr(), 3, old, length, std::ptr::null_mut(), 0) };
        if result == 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    })
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
