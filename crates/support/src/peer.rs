//! Kernel process identity for socket attribution (`docs/permissions.md`,
//! "Sessions on the sockets"): the peer process id of an accepted local
//! socket, and the parent and owner walk from any process to PID 1. This
//! module knows nothing of Fiber commands; hub and doors recognize the
//! session shape at their own refusal boundaries.

use std::collections::HashSet;
use std::os::unix::net::UnixStream;

#[cfg(any(target_os = "macos", test))]
use std::os::unix::ffi::OsStrExt;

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

/// A walk that could not be completed: an effective uid or a parent pid
/// that could not be read. Names the pid whose data was unreadable, so the
/// caller names it in the `from_session` rejection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IncompleteWalk {
    /// The pid whose effective uid or parent pid could not be read.
    pub pid: Pid,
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
    },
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

    fn argv(&self, pid: Pid) -> Result<Vec<Vec<u8>>, ReadError> {
        argv_of(pid)
    }
}

/// A single kernel ancestry read, with the target's parent and every
/// matching strict ancestor. A stop pid can fill the parent or grandparent
/// field without being read or matched. If a requested stop pid is not
/// reached, the walk returns no parent or grandparent metadata, keeper flag,
/// or ordinary matches. Same-owner predicate matches remain separate for
/// recognizing a retained handover peer (`docs/permissions.md`, "Sessions on the sockets").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessWalk {
    /// The first strict ancestor, or the requested stop pid when it is the
    /// direct parent. `None` means no parent or a missed requested stop.
    pub parent_pid: Option<Pid>,
    /// The second strict ancestor, or the requested stop pid when one
    /// ancestor lies below it. `None` means no grandparent or a missed stop.
    pub grandparent_pid: Option<Pid>,
    /// Whether the same-owner direct parent is a keeper; false when the
    /// requested stop itself is the direct parent or is not reached.
    pub parent_is_keeper: bool,
    /// Matching strict ancestors, nearest first; empty if a requested stop is not reached.
    pub matched_pids: Vec<Pid>,
    /// Same-owner strict ancestors matching the predicate before the
    /// requested stop, nearest first. On a missed stop, an unreadable argv is
    /// reported here without changing ordinary attribution. Doors uses these
    /// matches only to recognize a retained handover peer
    /// (`docs/permissions.md`, "Sessions on the sockets").
    pub same_owner_matches_before_stop: Result<Vec<Pid>, IncompleteWalk>,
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
    stop_pid: Option<Pid>,
) -> Result<(Vec<ProcessInfo>, bool), IncompleteWalk> {
    let mut ancestors = Vec::new();
    let mut seen = HashSet::new();
    seen.insert(pid);
    let mut child = pid;
    // The pid whose parent read produced `child`: re-reading its parent
    // observes a reparenting when `child` itself has since exited.
    let mut predecessor: Option<Pid> = None;
    loop {
        let mut parent = match read.parent(child) {
            Ok(parent) => parent,
            Err(_) => {
                // `child` exited after it was recorded as its
                // predecessor's parent: drop it and re-read the
                // predecessor's parent once, continuing only from a
                // changed parent, which proves the reparenting. With
                // no predecessor there is nothing to compare, so the
                // walk stays incomplete naming `child`.
                let Some(previous) = predecessor else {
                    return Err(IncompleteWalk { pid: child });
                };
                ancestors.pop();
                let reread = read
                    .parent(previous)
                    .map_err(|_| IncompleteWalk { pid: previous })?;
                if reread == child {
                    return Err(IncompleteWalk { pid: child });
                }
                // The re-read observes `previous`'s current parent, so the
                // walk continues from there: restore `child` to the
                // surviving predecessor, or a second exit would re-read
                // the vanished pid's parent and refuse.
                child = previous;
                reread
            }
        };
        if parent == Pid(0) {
            return Ok((ancestors, false));
        }
        if stop_pid == Some(parent) {
            return Ok((ancestors, true));
        }
        if !seen.insert(parent) {
            return Err(IncompleteWalk { pid: parent });
        }
        let euid = match read.euid(parent) {
            Ok(euid) => euid,
            Err(_) if parent == Pid(1) => EffectiveUid(0),
            Err(_) => {
                // The just-read parent exited mid-walk: re-read the
                // child's parent once and continue only from a changed
                // parent, which proves the child was reparented.
                let reread = read
                    .parent(child)
                    .map_err(|_| IncompleteWalk { pid: child })?;
                if reread == parent {
                    return Err(IncompleteWalk { pid: parent });
                }
                parent = reread;
                if parent == Pid(0) {
                    return Ok((ancestors, false));
                }
                if stop_pid == Some(parent) {
                    return Ok((ancestors, true));
                }
                if !seen.insert(parent) {
                    return Err(IncompleteWalk { pid: parent });
                }
                match read.euid(parent) {
                    Ok(euid) => euid,
                    Err(_) if parent == Pid(1) => EffectiveUid(0),
                    Err(_) => return Err(IncompleteWalk { pid: parent }),
                }
            }
        };
        if parent == Pid(1) {
            ancestors.push(ProcessInfo { pid: parent, euid });
            return Ok((ancestors, false));
        }
        if ancestors.len() >= 4096 {
            return Err(IncompleteWalk { pid: parent });
        }
        ancestors.push(ProcessInfo { pid: parent, euid });
        predecessor = Some(child);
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
/// Walks strict ancestors until the optional hub process, without reading the
/// stop process. A complete walk that misses a requested stop returns no
/// ordinary process metadata or matches; it keeps same-owner predicate
/// matches separately for the session-side handover check.
pub fn walk_ancestors<F, K>(
    peer_pid: Pid,
    read: &dyn ProcessRead,
    stop_pid: Option<Pid>,
    mut predicate: F,
    mut is_keeper: K,
) -> Result<ProcessWalk, IncompleteWalk>
where
    F: FnMut(&[Vec<u8>]) -> bool,
    K: FnMut(&[Vec<u8>]) -> bool,
{
    let current = read
        .current_euid()
        .map_err(|_| IncompleteWalk { pid: peer_pid })?;
    let (ancestors, reached_stop) = ancestors_until(peer_pid, read, stop_pid)?;
    let reached_boundary = stop_pid.is_none() || reached_stop;
    let parent_pid = if reached_boundary {
        ancestors.first().map(|ancestor| ancestor.pid).or(stop_pid)
    } else {
        None
    };
    let grandparent_pid = if reached_boundary {
        if let Some(ancestor) = ancestors.get(1) {
            Some(ancestor.pid)
        } else if ancestors.len() == 1 && reached_stop {
            stop_pid
        } else {
            None
        }
    } else {
        None
    };
    let mut matched_pids = Vec::new();
    let mut same_owner_matches = Vec::new();
    let mut same_owner_error = None;
    let mut parent_is_keeper = false;
    for (index, ancestor) in ancestors.into_iter().enumerate() {
        if ancestor.euid != current {
            continue;
        }
        let argv = match read.argv(ancestor.pid) {
            Ok(argv) => argv,
            Err(_) if !reached_boundary => {
                same_owner_error = Some(IncompleteWalk { pid: ancestor.pid });
                break;
            }
            Err(_) => return Err(IncompleteWalk { pid: ancestor.pid }),
        };
        if reached_boundary && index == 0 {
            parent_is_keeper = is_keeper(&argv);
        }
        if predicate(&argv) {
            same_owner_matches.push(ancestor.pid);
            if reached_boundary {
                matched_pids.push(ancestor.pid);
            }
        }
    }
    let same_owner_matches_before_stop = match same_owner_error {
        Some(error) => Err(error),
        None => Ok(same_owner_matches),
    };
    Ok(ProcessWalk {
        parent_pid,
        grandparent_pid,
        parent_is_keeper,
        matched_pids,
        same_owner_matches_before_stop,
    })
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
    std::fs::read(proc_path(pid, file)).map_err(|_| ReadError::Unreadable { pid, what: file })
}

/// The second value of the `Uid:` line of `/proc/<pid>/status`: the
/// effective uid, after the real uid.
#[cfg(target_os = "linux")]
fn parse_status_euid(bytes: &[u8], pid: Pid) -> Result<EffectiveUid, ReadError> {
    let text = std::str::from_utf8(bytes).map_err(|_| ReadError::Unreadable {
        pid,
        what: "status",
    })?;
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        if fields.next() == Some("Uid:") {
            let euid = fields
                .nth(1)
                .and_then(|field| field.parse::<u32>().ok())
                .map(EffectiveUid)
                .ok_or(ReadError::Unreadable {
                    pid,
                    what: "status",
                })?;
            return Ok(euid);
        }
    }
    Err(ReadError::Unreadable {
        pid,
        what: "status",
    })
}

/// The parent pid after the last `)` of `/proc/<pid>/stat`: the command
/// name itself may hold spaces and parentheses.
#[cfg(target_os = "linux")]
fn parse_stat_parent(bytes: &[u8], pid: Pid) -> Result<Pid, ReadError> {
    let text =
        std::str::from_utf8(bytes).map_err(|_| ReadError::Unreadable { pid, what: "stat" })?;
    let after = text
        .rsplit_once(')')
        .map(|(_, tail)| tail)
        .ok_or(ReadError::Unreadable { pid, what: "stat" })?;
    after
        .split_whitespace()
        .nth(1)
        .and_then(|field| field.parse::<u32>().ok())
        .map(Pid)
        .ok_or(ReadError::Unreadable { pid, what: "stat" })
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
        return Err(ReadError::Unreadable {
            pid,
            what: "cmdline",
        });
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

/// The path the kernel wrote into a NUL-terminated byte buffer: the bytes up
/// to the first NUL, never an empty path.
#[cfg(any(target_os = "macos", test))]
fn path_from_cstr(bytes: &[u8]) -> Option<std::path::PathBuf> {
    let end = bytes.iter().position(|byte| *byte == 0)?;
    let path = bytes.get(..end)?;
    if path.is_empty() {
        return None;
    }
    Some(std::path::PathBuf::from(std::ffi::OsStr::from_bytes(path)))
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
    let pid_arg =
        libc::c_int::try_from(pid.0).map_err(|_| ReadError::Unreadable { pid, what: "pid" })?;
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdshortinfo>::zeroed();
    let size =
        libc::c_int::try_from(std::mem::size_of::<libc::proc_bsdshortinfo>()).map_err(|_| {
            ReadError::Unreadable {
                pid,
                what: "proc_bsdshortinfo",
            }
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
        return Err(ReadError::Unreadable {
            pid,
            what: "proc_bsdshortinfo",
        });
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
    let missing = || ReadError::Unreadable { pid, what: "argv" };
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
    let pid = i32::try_from(pid.0).map_err(|_| ReadError::Unreadable { pid, what: "pid" })?;
    Ok([ctl_kern, query, pid])
}

#[cfg(any(target_os = "macos", test))]
fn argv_from_sysctl(
    pid: Pid,
    mut mib: [i32; 3],
    mut query: impl FnMut(&mut [i32; 3], Option<&mut [u8]>, &mut usize) -> i32,
) -> Result<Vec<Vec<u8>>, ReadError> {
    let unreadable = || ReadError::Unreadable { pid, what: "argv" };
    let mut length = 0usize;
    let sized = query(&mut mib, None, &mut length);
    if sized != 0 || length == 0 || length > 1 << 20 {
        return Err(unreadable());
    }
    let mut buffer = vec![0u8; length];
    let read = query(&mut mib, Some(&mut buffer), &mut length);
    if read != 0 {
        return Err(unreadable());
    }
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
        unsafe { libc::sysctl(mib.as_mut_ptr(), 3, old, length, std::ptr::null_mut(), 0) }
    })
}

/// Every pid the kernel lists right now, best-effort: whatever
/// `proc_listallpids` reports, skipping nothing. The holder scan filters and
/// matches these; it never kills.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_listallpids into a caller-sized pid buffer: the size probe passes no buffer, and the fill passes a buffer the probe sized"
)]
#[must_use]
pub fn all_pids() -> Vec<u32> {
    // SAFETY: the size probe passes a null buffer with no room, so the
    // kernel writes nothing and reports how many pids it holds.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    if count == 0 {
        return Vec::new();
    }
    let mut buffer: Vec<libc::pid_t> = vec![0; count];
    let Ok(size) = libc::c_int::try_from(buffer.len() * std::mem::size_of::<libc::pid_t>()) else {
        return Vec::new();
    };
    // SAFETY: `buffer` is `count` whole pids alive for the call, and `size`
    // is its whole length; the kernel fills it or fails.
    let filled =
        unsafe { libc::proc_listallpids(buffer.as_mut_ptr().cast::<libc::c_void>(), size) };
    let Ok(filled) = usize::try_from(filled) else {
        return Vec::new();
    };
    buffer.truncate(filled.min(buffer.len()));
    buffer
        .into_iter()
        .filter_map(|pid| u32::try_from(pid).ok())
        .collect()
}

/// The current directory and executable image of one macOS process,
/// best-effort: whatever the kernel reports, skipping what it does not, so a
/// vanished or foreign-owned process contributes nothing. The holder scan
/// matches these against the directory; it never kills.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[must_use]
pub fn dirs_of(pid: Pid) -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    if let Some(dir) = current_dir_of(pid) {
        dirs.push(dir);
    }
    if let Some(image) = image_of(pid) {
        dirs.push(image);
    }
    dirs
}

/// The current directory of one macOS process from its vnode info, or
/// nothing when the kernel does not report it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_pidinfo PROC_PIDVNODEPATHINFO into a caller-sized proc_vnodepathinfo: the pid converts losslessly, the flavor and zero arg are fixed, and the buffer is exactly one structure the kernel fills or fails"
)]
fn current_dir_of(pid: Pid) -> Option<std::path::PathBuf> {
    let pid_arg = libc::c_int::try_from(pid.0).ok()?;
    let mut info = std::mem::MaybeUninit::<libc::proc_vnodepathinfo>::zeroed();
    let size = libc::c_int::try_from(std::mem::size_of::<libc::proc_vnodepathinfo>()).ok()?;
    // SAFETY: `pid_arg` is the wanted pid, the flavor and zero arg select
    // the vnode-path info of that pid, and `info` with `size` is one whole
    // `proc_vnodepathinfo` of plain integers the kernel fills or fails.
    let read = unsafe {
        libc::proc_pidinfo(
            pid_arg,
            libc::PROC_PIDVNODEPATHINFO,
            0,
            info.as_mut_ptr().cast::<libc::c_void>(),
            size,
        )
    };
    if read != size {
        return None;
    }
    // SAFETY: the call above filled every byte or failed, and the size
    // check holds a whole structure.
    let info = unsafe { info.assume_init() };
    // SAFETY: `vip_path` is one contiguous kernel-filled path of plain
    // bytes; reading it never outruns the structure.
    let raw = unsafe {
        std::slice::from_raw_parts(
            info.pvi_cdir.vip_path.as_ptr().cast::<u8>(),
            std::mem::size_of_val(&info.pvi_cdir.vip_path),
        )
    };
    path_from_cstr(raw)
}

/// The executable image of one macOS process from `proc_pidpath`, or nothing
/// when the kernel does not report it.
#[cfg(target_os = "macos")]
// Mutants run on Linux, where this is not compiled; the macOS test job runs it.
#[cfg_attr(false, mutants::skip)]
#[allow(
    unsafe_code,
    reason = "proc_pidpath into a caller-sized byte buffer: the pid converts losslessly, the buffer is MAXPATHLEN zeroed bytes alive for the call, and the size is its whole length"
)]
fn image_of(pid: Pid) -> Option<std::path::PathBuf> {
    let pid_arg = libc::c_int::try_from(pid.0).ok()?;
    let length = usize::try_from(libc::MAXPATHLEN).ok()?;
    let mut buffer: Vec<libc::c_char> = vec![0; length];
    let Ok(size) = u32::try_from(buffer.len()) else {
        return None;
    };
    // SAFETY: `buffer` is `length` whole bytes alive for the call, and
    // `size` is its whole length; the kernel fills it or fails.
    let read =
        unsafe { libc::proc_pidpath(pid_arg, buffer.as_mut_ptr().cast::<libc::c_void>(), size) };
    if read < 0 {
        return None;
    }
    // SAFETY: the buffer was zeroed and the kernel filled at most `length`
    // bytes, so a NUL ends it; reading to that NUL never outruns it.
    let raw = unsafe { std::slice::from_raw_parts(buffer.as_ptr().cast::<u8>(), buffer.len()) };
    path_from_cstr(raw)
}

#[cfg(test)]
#[path = "peer_tests.rs"]
mod tests;
