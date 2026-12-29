# Call-open lock races under threaded sandbox tests

Ticket t-2822; investigated on Linux on 28–29 December 2026, starting at
`5354c7cf8`, with the earlier uncommitted spawn-lock fix retained.

## Cause and evidence

An active flock belongs to an open file description. A child forked by an
unrelated thread copies that description until close-on-exec cleanup. A
nonblocking exclusive probe can therefore report a peer even after the last
real call has released its descriptor. No call remains to remove `call-open`.
The same early return hides a marker-removal error.

The earlier spawn mutex was necessary but insufficient. The syscall trace
showed Linux's `CLONE_VM | CLONE_VFORK` posix_spawn path. In one failed
`registering_holds_the_baseline_lock_while_create_runs` run, a Git spawn
started between the expected blocked probe inside registration and the
unexpected blocked probe after registration returned. This is also a
production concern: independent calls start processes while other calls end.

The kernel ordering explains why releasing the spawn mutex when posix_spawn
returns is insufficient: in Linux v6.12 `fs/exec.c`, `begin_new_exec` calls
`exec_mmap` (which calls `exec_mm_release`) before `do_close_on_exec`.
Releasing the old mm wakes the vfork parent before descriptor cleanup.
Sources: [exec.c](https://github.com/torvalds/linux/blob/v6.12/fs/exec.c),
[fork.c](https://github.com/torvalds/linux/blob/v6.12/kernel/fork.c).

Temporary instrumentation recorded the test name, close probe path, and
all matching `/proc/*/fd` entries on WouldBlock. At the failed
`a_mark_that_cannot_be_removed_is_a_failed_entry` probe it recorded only the
parent's remaining probe descriptor: the transient child had already gone
by the time the scan reached it. Its report was
`ProtectedPaths { restored: [], failed: [] }`, rather than a removal failure.
The scan did not identify an active-lock child PID at that failure; no claim
is made that it did. A second instrument at spawn return did not catch a
remaining active descriptor either. Syscall tracing changed the timing:
17 of 21 traced group runs passed; all four failures were baseline-lock
release assertions, not active-mark tests.

`clearing_pending_keeps_new_worktrees_protected` also failed with the old
spawn barrier: its assertion said `persisted pending state must not hide
newly discovered worktrees`, with actual bytes `damaged pointer` instead of
the original `gitdir:` pointer. A false live-peer decision at begin reuses
the old baseline, missing the new worktree. The baseline lock alone does not
exclude unrelated forks, so begin and recovery need the spawn barrier too.

The fix retains close_call's spawn guard, guards the begin and recovery
probes, and selects Rust's fork/exec-status-pipe path with an empty Linux
pre_exec hook. Shared holds explicitly inherited by confined children are
unchanged. The registration test synchronizes its post-return release probe
against spawns; both assertions remain unchanged. The earlier regression
`the_last_end_clears_the_mark_when_a_child_holds_its_lock` is retained.
All diagnostic instrumentation was removed.

## Runs

Each sandbox group run executes 272 tests. All commands ran in a build slot.

- Old retained close-call fix, with diagnostic scans: first exact-command
  run failed both the marker-removal and cleared-pending tests.
- With the same old barrier and `--nocapture`: 6/10 group runs passed.
- `RUST_TEST_THREADS=1 cargo test -p tools --lib shell::sandbox`: 3/3 passed
  with the old barrier. Single-threading is evidence, not the fix.
- Controlled removal of only the new fork hook, leaving the new probe guards
  and test synchronization in place:
  `cargo test -p tools --lib shell::sandbox -- --test-threads=16` passed 8/10.
  Run 9 failed `a_call_that_ends_before_its_peer_leaves_the_open_mark_for_the_last_to_clear`
  (`the last call to end clears the mark`); run 10 failed
  `the_last_end_clears_the_mark_when_a_child_holds_its_lock`
  (`a child's copy of the lock is not a live call`). Existing tests reproduce
  the fault without a new test-only commit.
- Final implementation, no instrumentation, same exact command: 21/21 passed
  (20 repeated runs and one final verification).
  With `--nocapture`: another 10/10 passed. An earlier implementation with
  only the fork hook added passed 10/10 as well.

These are observed repetition counts, not a statistical proof that all future
runs pass. They isolate the fork hook's effect without weakening assertions,
retrying an assertion, or serializing the test runner.

## Follow-up: exec-status EOF is not a release (ticket t-2975)

The section above relies on the exec-status pipe's EOF to mean the child no
longer holds the lock. Linux v6.12 does not guarantee that. Read from source,
not reproduced:

- `do_close_on_exec`
  ([fs/file.c](https://github.com/torvalds/linux/blob/v6.12/fs/file.c))
  closes descriptors in ascending order, and `fput`
  ([fs/file_table.c](https://github.com/torvalds/linux/blob/v6.12/fs/file_table.c))
  only queues a last reference's release with `task_work_add`.
- `task_work_run`
  ([kernel/task_work.c](https://github.com/torvalds/linux/blob/v6.12/kernel/task_work.c))
  runs from the head of the list, where the newest entry is, so the pipe,
  closed after `active.lock`, can be released before it.

So a copy of a lock is never left to a child's exec to release. Fiber unlocks
its own holds and probes: `flock(2)` releases a lock on an explicit `LOCK_UN`
through any descriptor of the open file description
([flock(2)](https://man7.org/linux/man-pages/man2/flock.2.html)). The confined
child's hold must not be unlocked, so it is opened, inherited and closed by the
parent under the spawn lock, where no other child is forked.
