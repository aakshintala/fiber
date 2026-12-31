# The OS sandbox

This page defines the OS sandbox policy, and what it costs a session. The
issue delivers the policy in implementation parts; this page records the
Linux behavior #3027's first behavior slice ships and the macOS behavior
#3630 adds. The policy is settled by [permissions: an opt-in OS sandbox,
and whether its commands skip the
reviewer](https://github.com/aakshintala/fiber/issues/3027); that ticket's
resolution holds the rationale and the rejected alternatives.

Vocabulary is `GLOSSARY.md`: sandbox names the feature, confined names a
call that ran inside it, and nothing else. The rule that judges calls is
`docs/permissions.md`, "Confinement"; the keys are
`docs/configuration.md`, "Keys". The `confined` event marker follows the
[ruling on #3027](https://github.com/aakshintala/fiber/issues/3027#issuecomment-6425832076).

## The rule

The sandbox is opt-in and off by default. When it is on, a shell call runs
confined on Linux under Fiber's own policy: Landlock plus seccomp; no srt,
no bubblewrap. A confined call takes the confined fast path unless the destructive-command guard matches it (`docs/permissions.md`, 'Fast paths'). A call the model marks
`unconfined: true` runs outside the sandbox and is reviewed exactly as with
the sandbox off. A `detach: true` call runs outside the sandbox and is always
reviewed; it takes no protected-path transaction.
A confined call whose sandbox cannot be applied fails;
Fiber never reruns it unconfined. `/sandbox on` turns the sandbox on for the
running session only, until `/reload` drops it; `/sandbox off` turns it back
off. An extension can turn it on through `host.drive`, but not off
(`docs/extensions.md`, "Host calls"). Turning it on while the sandbox is
unavailable sets the setting on
anyway: no call is confined. Calls that need reviewer judgment go to the
reviewer when enabled. When disabled, they run without review after earlier
permission checks; the session says so once. Each delegate inherits the parent's
effective sandbox settings at launch, including changes made during the session.
Fresh spawns, forks and resumes all take a new snapshot.

The sandbox's own read deny follows whatever the credential deny covers:
Fiber home's `credentials/`, `file` sources, and whatever #3025 adds, plus
the person's `sandbox.deny_read` paths.

## What a confined call can do

- Read any file except Fiber home's `credentials/`, its extension fetch
  staging directory and the person's extra denies (`sandbox.deny_read`),
  built at spawn by the ancestor walk below.
- Write the workspace and temp: the workspace root the session launched
  against, the system temp directory, and the extra paths the person grants
  (`sandbox.allow_write`, such as `~/.pi/agent`).

## What it cannot do

- Write outside the workspace, temp and granted paths: not directly, not
  through a grandchild, not through `python -c`, not through a symlink that
  leads out. A linked worktree needs Git metadata outside its workspace:
  its git directory and the shared `objects/`, `refs/` and `logs/`
  subdirectories. These grants do not grant the shared directory as a whole
  or socket access for pushes. So on Linux a `git commit` in a linked
  worktree can print `Unable to create '…/packed-refs.lock': Permission
  denied`: Git asks for that lock in the shared directory while it cleans up
  its merge state. When the command exits 0, the commit succeeded and there is
  nothing to redo.
  Linux has two limits. Below Landlock ABI 3 (before Linux 6.2) a confined
  call can still truncate a file outside those paths that the person may
  write. On every kernel it can still change the mode (`chmod`) of a file
  outside them.
- Reach extension fetch, update or release staging. It lives in
  `cache/extension-fetch/` in Fiber home, never in the system temp directory,
  so a confined call cannot change a source between its fetch and its
  install. The staging directory is denied like `credentials/`: the sandbox is
  unavailable for the session when a writable root covers it, such as a
  `sandbox.allow_write` grant of Fiber home's `cache/` or of the staging
  directory itself, or when a `deny_read` path lies inside a writable root
  ("How read denies are built").
- Open any socket: no internet, DNS, localhost TCP or Unix sockets, on
  Linux by the seccomp filter and on macOS by the Seatbelt policy's deny by
  default. This blocks the hub, session socket, `docker.sock` and
  ssh-agent. There is no setting that grants a socket; a command that
  needs one runs with `unconfined: true` and is reviewed.
- Change the shared `.git/config` and hooks; a linked worktree's `.git`
  pointer and its git directory's `commondir`; each registered worktree's
  `config.worktree`; a registered submodule's `.git` pointer and
  `.git/modules/<name>/config`, `hooks/` and `config.worktree`; or
  workspace-local `.fiber/` without trace. Unregistered nested repositories
  are out of scope. On Linux, writes to these paths can succeed during a
  confined call; Fiber records them before the call and restores them after
  it, reporting each change ("Protected paths" below). On macOS, the policy
  denies shared Git metadata, registered submodule metadata, every registered
  worktree's `config.worktree`, and the active worktree's `.git` entry,
  `commondir` and `.fiber/` paths.
- Signal a process outside it below Landlock ABI 6. From ABI 6, Landlock
  signal scoping covers every process outside the sandbox; below it a
  confined call can still `kill` same-user processes outside, though it
  cannot drive them. This is the measured limit of the Linux policy, stated
  here so no stronger protection is promised below ABI 6. Below ABI 6 the
  narrow supervisor-signal seccomp rule in "Protected paths" below covers
  the session and its hub instead.

## Protected paths

A confined call can still change the paths the session depends on: the
shared `.git/config` and hooks; each registered worktree's `config.worktree`;
linked worktrees' `.git` pointers and their git directories' `commondir`
files; each registered submodule's `.git` pointer and
`.git/modules/<name>/config`, `hooks/` and `config.worktree`; and
workspace-local `.fiber/`. Unregistered nested repositories are out of scope.
On Linux, Fiber records the named files and hooks directory before the call
and restores changes afterward; it never snapshots a whole metadata
directory. Fiber finds the repository's shared metadata with `git rev-parse
--git-common-dir`, given 10 s. When that lookup fails or times out, Fiber
decides from the nearest `.git` entry at or above the workspace, never from
Git's message, whose wording varies by platform and version. With no entry, a
`.git` file that has no `gitdir:` line, or one whose target is missing or
has no `HEAD`, the workspace itself is the identity. Anything else, such as a
`.git` directory or an entry Fiber cannot read, fails the call, as an
unapplied sandbox does. Git grants use the recorded
pointer and `commondir` bytes, never a running call's edits. The main
repository's writable Git objects, refs and logs are not protected: commits
must be able to update them. On macOS, the
policy denies shared Git metadata, every registered worktree's
`config.worktree`, registered submodule metadata, and the active worktree's
`.git`, `commondir` and `.fiber/` paths. A registered gitlink whose `.git`
entry is a directory rather than a regular Git pointer makes metadata
discovery fail closed, so confined calls fail rather than run without its
metadata protected.

Each confined call starts by checking the project's baseline. The baseline
is one JSON file per project under Fiber home, recording the protected
paths and their contents. The baseline records names, symlink targets and
paths as raw bytes, so a name that is not UTF-8 is compared and restored
exactly; a report shows such a path with U+FFFD in place of the bytes that
are not text, so two such paths that differ only in those bytes share one
report line. The baseline and its two locks live at `projects/<key>/protected-paths/`,
under the project's own key. When no confined call is running, the call
compares the live paths against the baseline, restores eligible differences
under the Linux rules below (every difference on macOS),
folds the result into its own report, and takes a fresh snapshot, but only
when every restore succeeded. A restore that fails keeps the baseline and
fails the call before it spawns, as an unapplied sandbox does: the failure
lines come first, then "The protected-path baseline is kept; confined calls
fail until every protected path restores. Fix the cause above, or delete
`<path to baseline.json>` to accept the current state." The path is the
project's real `baseline.json`. Each later call restores again from the same
baseline, so fixing the cause lets the next call proceed, and deleting the
baseline accepts the live paths as the new reference. When
other calls are running, the call reuses their recorded contents. A path
a running call has changed is that call's to restore at its end, but once a
call's restore has failed, Fiber leaves a `restore-failed` file beside the
baseline and the calls that would reuse it refuse to start in the same way,
until a call restores every path and removes it. If that file cannot be
written, Fiber renames the baseline to `baseline.json.failed` in the same
directory, keeping every byte, so the calls that would reuse it, in any
session, find no baseline and refuse. The next call with no other call running
renames it back, writes the `restore-failed` file and restores from it; if the
file still cannot be written, the call refuses as above, naming
`baseline.json.failed`, and leaves it in place. If the rename fails too, the
session remembers the failure and refuses its own reusing calls. If Fiber
can't write its state directory, a failed restore can't be carried over to
other sessions: a call from another session still reuses the baseline.
Deleting the baseline, and `baseline.json.failed` if it exists, accepts the
live paths: once no confined call is running, the next call takes a fresh
snapshot and removes the file. While calls are still
active, a call that finds the baseline missing fails as a missing baseline
(it cannot reuse one), until they end. An approved
Fiber `write` or `edit` to a protected path advances the baseline. If that
update cannot be written, the tool returns an error, but Fiber keeps the new
entries and recorded folders in session memory so active calls in that session cannot restore stale
bytes. Fiber refuses to start another confined call in that session until it
can persist those entries.

On Linux, a baseline also records the resolved writable folders of every
confined call that uses it: the workspace, temp directory, explicit grants
and Git data folders granted by `prepare`. Each call adds its exact grants
under the baseline lock before spawning; a failed write refuses the call.
A fresh snapshot starts the list again only after the exclusive active-lock
probe succeeds. A guardian process outside the confinement holds the
active lock for each command: it is the command's child subreaper, so every
process the command leaves behind stays its descendant, whatever that process
does with its process group or descriptors. A leftover, including one
surviving keeper death, therefore keeps the old baseline and its folders in
use until it exits. The guardian leads no group the command is in, and the
shell's `$$` is not its process group's id. The recorded pid is a relay that
ignores a signal sent to it alone, so any other sender must signal the group
(`kill -- -<pid>`). Below Landlock ABI 6 a confined
process can signal the guardian, which ends this tracking for the leftovers
that also closed their inherited hold. Approved Fiber writes keep the list. A baseline without
this optional field retains full restoration. macOS is unchanged; these
rules rely on Linux Landlock's namespace restrictions.

When the field is present, every restore (call end, next call start and dead
session recovery) applies these rules:

- A new worktree or submodule whose Git directory lies outside every recorded
  folder is left alone. Otherwise its registration is removed at call end,
  or quarantined after a dead session, as below. Repointing the call's own
  Git directory is still rolled back: its original directory was granted.
- For a recorded path outside every folder, differences are left alone unless
  its mode changed, or a file now contains a prefix of its old bytes, possibly
  followed by zeros: changes `chmod` or `truncate` could make. Those are
  restored. Hooks and `.fiber/` are compared file by file, not as whole trees.
- If a recorded worktree's Git directory is gone and no recorded folder
  covers the common directory's `worktrees/`, all its entries are skipped,
  even when its checkout was writable. An outside process removed it.

The main checkout, a grant covering the clone, and an overlapping call with
such a wide grant retain full restoration of the covered paths. Hosts must
not change the clone during a call that can write its `.git`.

These distinctions have limits:

- An outside config edit that only cuts the file's end off looks like
  truncation and is undone.
- If something outside adds to shared config and a call cuts that addition
  off, the loss is not noticed.
- If a worktree that ran a confined command is being deleted as another
  call ends, its `.git` file can be written back.
- A worktree removed and re-added under the same name between restores can
  get its old `.fiber/` back.
- An outside `git worktree move` is still undone where the folder was writable.
- A bind mount exposing the clone inside a granted folder is not detected.
- An older Fiber joining a newer baseline does not record its folders. End
  old sessions before relying on this distinction.

A registration eligible for restoration and made during a confined call by
anything but Fiber itself, such as a worktree or submodule, is removed when
the call ends, and its files are left in place.

After a session dies mid-call, an eligible worktree or submodule registered since its
last call started is moved aside at the next start: its git directory goes to
`<git common dir>/fiber-quarantine/<timestamp>/` and its `.git` file is renamed
in place to `.git.fiber-quarantined-<timestamp>`, and the notice says how to
put both back.

A session that died mid-call leaves a stale baseline behind. At startup,
before its first call, the next session finds no active holder, restores what
the dead session changed and reports it in a notice. It then takes a fresh
snapshot before any confined call runs. When a restore fails, the notice
names each failed path and its cause, and the baseline stays: the first
confined call fails as above until the restore succeeds or the baseline is
deleted.
Startup recovery never changes a baseline while a call holds it.

A baseline left by a dead call looks the same as one left by calls that
all ended, so Fiber marks the difference. A call that finds no other call
running leaves a `call-open` file beside the baseline, and the last call to
end removes it, so a baseline left by calls that all ended has none. A call
that starts, or a session that opens, with no other call running and the file
present treats the baseline as a dead call's. Each eligible worktree or submodule
registration the baseline does not hold is moved, not removed: its git
directory, under the repository's `worktrees` or `modules` directory, keeps
that relative path under `fiber-quarantine/<timestamp>/` in the git common
directory, and the checkout's `.git` file is renamed beside itself. Both moves
stay inside one directory tree, so no copy is involved. The checkout's own
files, including its `.fiber` directory, are not touched. Git no longer sees
the worktree. Fiber never cleans quarantine up; each later recovery adds a
new timestamped directory. An eligible registration a person made after the session died
and before the next start cannot be told from the dead call's, so it is moved
with it; renaming both entries back restores it. A registration made after the
last call ended, with no file present, is kept, and so is one Fiber made
itself. A move that fails refuses calls like a failed restore: the baseline
and the file stay; fix the cause or delete the baseline to accept the live
state. An end whose restore failed leaves the file with the
baseline, and the next start finishes the job.

Two locks guard the baseline. The baseline lock is exclusive and short: a
call holds it only while it reads, compares or writes the file, never while
a command runs. The active lock is shared and lasts the whole call: each
call holds it from start to its final report, including after adoption, so
the baseline stays fixed while any call is active. Every probe is
non-blocking, so a call ending under the baseline lock cannot deadlock a
call starting under the active lock. A recovery releases its active-lock probe
before the baseline lock, so a call queued on the baseline lock never finds
the probe held and reads the baseline the recovery just removed as a live
call's. A child that an unrelated spawn forks shares the lock on every
descriptor open at that moment, and Linux may release its copy after that
spawn has returned. So Fiber unlocks each of its own holds and probes before
closing it, which releases the lock for every copy at once. The one hold
Fiber never unlocks is the one a confined child inherits: Fiber opens it,
starts the child and closes its own copy under the process spawn lock, so no
other child copies it. That inherited hold still counts as a live call.
Evidence: [call-open lock races](../research/sandbox/call-open-locks.md).

The supervisor restores paths after collecting the call's final output,
outside the call's confinement. Restoration is not a sandbox write grant.
Fiber records and restores each protected path through open directory
descriptors: it resolves the entry's parent once, opens it without following
a link, and reaches every name below it through that descriptor, never
following a link in the entry's own name or any name below it. It restores a
file by building a new file (unnamed on Linux), renaming it over the old name
in one step, then checking that the name holds the inode it built and that the
inode holds the recorded bytes and mode. A path a call swaps while the
supervisor works cannot redirect its read or its write. A file a call slips in
as the replacement, or bytes it changes in the temporary file, are put right
from the supervisor's own descriptor; on a platform without unnamed files a
swapped temporary name fails the restore instead.
The ancestors above the parent are resolved once, not pinned.
Protection against signals from the call depends on the kernel. From
Landlock ABI 6, signal scoping covers every process outside
the sandbox and no seccomp signal rule is added. Below ABI 6, signals aimed
at the session or its hub fail with `EPERM`: `kill`, `tkill` and `tgkill`
toward either process, either process group or every process, and
`pidfd_open` of either pid. Signals to the call's own children keep working
on every kernel. A restore that fails is not retried within that call and not hidden: it
lands in the report's `failed` list with its cause, and the call's result,
completion event and warning line carry it the same way. Each changed path
gives the person one warning line, "Protected path `<path>` changed while a
confined call ran; Fiber restored it.", or, when the restore failed,
"…; Fiber could not restore it: `<cause>`.". The terminal UI draws it with
the call; a headless run prints it on stderr as `fiber: ` and the line.
A registration moved to quarantine is not restored, so the startup notice and a
call's own warning line share one sentence for it, "moved registrations to
quarantine: `<each move, with its source and destination>`; to put one back,
rename each destination back to the path named before it", and never say
Fiber restored it. Each path in a move is written exactly, with any comma it
holds.

## How read denies are built

At each confined spawn, for every denied path, Fiber walks from `/` towards
it. For each existing ancestor directory on the way, it grants read on every
entry except those leading to any denied path. The walk stops before listing a
folder that is denied or lies under a denied path. A directory gets a subtree
grant and a file gets a file grant. The denied path itself gets nothing.
When resolving configured paths and link targets, `..` is applied after any
preceding links have been followed.

- A missing component stops the walk; it does not move the deny point up.
  Nothing is granted for the missing component. An entry created later in an
  enumerated ancestor is a new entry in that directory and stays unreadable
  until the next call. That fails closed.
- Entries are opened with `O_PATH | O_NOFOLLOW` and symlinks get no grant.
  Landlock judges an access through a symlink by the target's resolved path,
  so the link reaches whatever its target is granted.
- Entries created in an enumerated ancestor during the call are unreadable
  until the next call.
- A `deny_read` path, or Fiber home's `credentials/`, that overlaps the
  workspace, the temp directory or any `allow_write` path makes the sandbox
  unavailable for the session. The overlap runs either way: the denied path
  inside a writable root, a writable root inside the denied path, or the two
  the same. Fiber shows one notice naming the path and falls back to ordinary
  review, as for an unavailable sandbox.
- Hard links to a denied file outside the denied path read as that other path
  and are out of scope.

## On both platforms

`/dev/null` is readable and writable on both platforms, outside the
ancestor walk and the write roots. `/dev/urandom` is readable, not writable,
the same way: git before 2.50, as some Linux distributions ship it, reads it
to name its temporary files, and it gives out random bytes and nothing about
the machine or the person. A `sandbox.deny_read` path that covers it
withholds the read. No other device is granted, except the shell's
inherited terminal, which keeps working. So on Linux a confined command
cannot open a new pseudo-terminal, which can fail as "out of pty devices";
such a command needs `unconfined: true`, and the `shell` definition tells
the model so.

Commits keep working on main checkouts and on worktrees: the worktree's own
git directory stays writable, as do the shared `objects/`, `refs/` and
`logs/` directories. Deny wins over those grants. On macOS, `.git/config`,
`.git/hooks/`, the active worktree's `.git` entry and git directory's
`commondir`, every registered worktree's `config.worktree`, each registered
submodule's `.git` pointer and `.git/modules/<name>/config`, `hooks/` and
`config.worktree`, and the active worktree's `.fiber/` stay unwritable.
Unregistered nested repositories are out of scope. On Linux, writes to the
named paths can succeed during a confined call; Fiber records and restores
them afterward, reporting each change as described in "Protected paths".

## On Linux

The policy is Landlock plus a seccomp filter, applied in the shell's
`pre_exec`. The floor is Landlock ABI 2 (Linux 5.19); below it the sandbox
reports unavailable and calls are reviewed. Non-Linux builds do not apply
this Linux policy.

Landlock grants read and execute on the entries the ancestor walk allows,
full access beneath each granted write root, read and write on granted
files, read, write and truncate on `/dev/null`, and read on `/dev/urandom`.
From ABI 3 truncation is restricted like writing; ABI 2 has no right for it.
No Landlock ABI covers mode changes, and the seccomp filter allows them,
because it cannot see paths and so would block `chmod` inside the workspace.
The seccomp filter denies the `socket`, `connect`, `bind`, `listen`,
`accept`, `accept4` and `io_uring_setup` syscalls unconditionally with
`EPERM`.

## On macOS

The policy is Seatbelt, applied by spawning through `/usr/bin/sandbox-exec`
(hardcoded, never `$PATH`) with an inline `-p` profile and `-D` bindings.
The profile denies by default. It grants writes to the canonicalized
workspace, the system temp directory (which reads `$TMPDIR`), `/tmp`, and
`allow_write`; reads stay wide except Fiber home's `credentials/` and
`deny_read`. Every dynamic path travels only as a separately supplied
`-DNAME=<path>` binding, referenced through its fixed parameter name; no
path text is interpolated into the profile source.

Devices and commits behave as in "On both platforms" above. The profile
also allows signaling processes in the same sandbox, reading sysctl values,
and looking up the Mach service
`com.apple.system.opendirectoryd.libinfo`. Unix sockets have no Seatbelt
operation of their own; the default deny covers their creation, and explicit
denies name the refusal for IP, DNS and launchd. A literal grant for
`/dev/null` and one file-ioctl allow preserve the inherited pty, so `stty` on
the shell's own terminal keeps working while `ps` and `pgrep` stay
unavailable.

The wrapped shell prints a fixed-prefix marker line before it runs the user
program; the reader strips exactly that first line, so user output is
byte-identical past it. A rejection by `sandbox-exec` means no marker, so
the call fails closed with the wrapper's diagnostic instead of ending
normally, and no move hands the call to a job before the marker is
observed. Availability needs only the `sandbox-exec` binary plus the same
overlap and resolution rules as Linux.

## When the sandbox is unavailable

Failure goes toward review. When the sandbox cannot be applied — no
Landlock, an old kernel below ABI 2, a missing `/usr/bin/sandbox-exec` on
macOS, or an unsupported platform — the event omits
`confined`, calls are reviewed as today and the session says so once, in a
`notice` with code `sandbox_unavailable`. A call
declared `confined` never runs unconfined: if applying the sandbox fails at
spawn, the call fails. The event wording is that ruling's:
`confined: the call runs only inside the sandbox; if the sandbox can't be
applied at spawn, the call fails and nothing runs.`

## Configuration

The person-only keys, defaults, and repository-config restrictions are listed
in [`docs/configuration.md`](configuration.md), "Keys".

The evidence is [research/sandbox/](../research/sandbox/), including the
opt-in probe matrices in `research/sandbox/opt-in/`.
