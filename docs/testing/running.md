# Running tests

How the suite is run, and how a flaky test is worked. It is part of `docs/testing.md`.
Which behaviour a test checks, and at which level, is `docs/testing.md`, "What a test is for".

## Integration test programs

`main`, `doors`, `log`, `xtask`, `tools` and `fakes` collect integration
modules in `tests/integration/main.rs`; `tui` uses `tests/jigs/main.rs`.
Shared helpers are declared once at the program root. `tools` keeps allocation
measurements together in `tests/alloc/main.rs`, and `fakes` keeps `tests/alloc.rs`:
those programs install a counting global allocator, unlike ordinary tests.
`main_journeys` remains a separate, explicitly selected post-merge program.
Module paths, not additional test programs, distinguish files. For example,
run main's reload file with `cargo nextest run -p main --test integration
-E 'test(/^session_turns::reload::/)'`.

## Running tests

Nextest writes a JUnit report for default-profile runs to `target/nextest/default/junit.xml`.

Dev and test builds compile every dependency at `opt-level = 3` and Fiber's
own crates unoptimised (`Cargo.toml`, `[profile.dev.package."*"]`): tests that
search, parse or lay out text spend most of their time in dependencies, and an
edit still rebuilds Fiber's crates as fast as before.


Tests run under cargo-nextest. Each test runs in its own process and is killed
past its timeout. `cargo test` is not a substitute: it runs a crate's tests as
threads of one process, and a child process one test spawns holds the file
locks another test holds until the child execs, so lock-release and
extension-load tests fail there and pass under nextest. A process per test
does not contain what the test starts: every test that starts a process, at
any level, runs it in its own process group, and reaps the group on every
path, including failure and timeout, with SIGKILL through a guarded helper.
Tests outside `support` use `fakes::process_group::kill_group` and `Watchdog`;
`support` tests use its own test-only watchdog and guarded process-group
signal, because `support` has no workspace dependencies. The fixtures ignore
SIGTERM on purpose (`docs/testing/fakes.md`, "Fakes"). A binary-level test's
watchdog, started beside Fiber, kills Fiber's process group when the test
process dies. A shell test's fixtures stop themselves (a stop file, 120 s at most) and the test signals no process.
A filter that matches no
tests fails: nextest exits 4 with "no tests to run", where `cargo test` prints
"0 passed" and exits 0. `--test` takes a test target's name, such as `integration`, not a file path. To run one program, pass `-E 'binary(=<target>)'`; for one file in it, also select its module path. To run one test, pass `-E 'test(=<name>)'`, where `<name>` is the test's full path within its binary, module included: `test(=process_group::cont_signal_tests::cont_name_reads_as_cont)` in `fakes`, not `test(=cont_name_reads_as_cont)`, which matches nothing. Doc-tests run under `cargo test --doc`. `scripts/check` runs nextest with one thread per CPU the host has free, from the load when the run starts, and prints the count; a loaded host runs fewer tests at once rather than starving each of them. Locally the count is `floor(cpus - load)`, at least 2 and at most `cpus`, printed as `== nextest threads: N (C cpus, load L)`: `scripts/check` reads the CPU count (`getconf _NPROCESSORS_ONLN`) and the one-minute load (`/proc/loadavg`, or `sysctl -n vm.loadavg` on macOS) and passes both to `cargo xtask threads <cpus> <load>`, which prints N. Under `GITHUB_ACTIONS` the gate keeps the runner's own count instead, printing that it does so and passing no `--test-threads`. A partition run (`docs/ci.md`, "Test partitions") does the same on any host.

The full `scripts/check` run exports `FIBER_CHECK_RUN`, and
`scripts/leak-scan` fails that run when a process still carries it after the
tests, listing each leak's PID, command, and nextest test identity
(`NEXTEST_BINARY_ID` and `NEXTEST_TEST_NAME`). A process without either identity value is reported as
`test: unknown (not in env)`. The scan only reports: reaping stays the test's job,
above. A process carrying the nonce whose executable is a shared build-cache
server the toolchain starts (today only `sccache`) is listed in a warning and
does not fail the run, since such a server outlives the run by design; a new
name joins the list in `scripts/leak-scan` only through a pull request that
cites the process.
A test that clears a child's environment puts `FIBER_CHECK_RUN`
back, along with the available nextest identity variables, by using
`fakes::child_env()`, so `fiber` and the processes it starts carry the
nonce. The exception is the case processes of `fiber extension test`,
which Fiber starts with a cleared environment. A shell-tool command gets
the nonce through the session's environment: `fiber ask` passes its
caller's, and a hub a test starts gets no `SHELL`, so it uses its
inherited environment (`docs/invocation.md`, "A session's environment").
When the full run's selection includes `main`, `scripts/test-leak-probe` leaks a
process through the shell tool under `fiber ask`, with its own nonce, and
requires the scan to name its PID. The probe names the same packages as the
test build and picks its binary with a filterset, so it reuses that build.
Rules mode (`scripts/check --rules-by-path`) runs neither the leak scan nor
the leak probe.
Each test partition (`docs/ci.md`, "Test partitions") runs the leak scan, not
the leak probe.
On macOS `ps` withholds the environment of some processes, such as
`sh` and `sleep`, so the nonce scan cannot name them. After it the scan
reads the user's processes reparented to init that started after
`scripts/check` began: one whose executable is under this worktree's
`target/` fails the check and is named, and one whose command is `sh`,
`bash` or `sleep` is listed in a warning that says it may belong to another
run, without changing the exit status. Neither case sends a signal. An
orphan that is neither is still invisible on macOS: it is caught by the
test's own cleanup above, not the scan.

The Linux cross-version stop test, and the test on Linux and macOS that an
older Fiber's session reopens after `fiber update`, need `FIBER_OLDER_BIN`, an
absolute path to an executable built from Part 1. An unset or unusable path,
or one to the current build, fails the test rather than skipping it. Neither
test builds or fetches another version. CI provides the pinned binary through
a cache.

When `scripts/check` is about to run either test with `FIBER_OLDER_BIN`
unset, in any mode including a partition, it supplies it: it builds the commit its `older_commit` names into
`older/<commit>/fiber` under the Cargo target directory, so once per build
slot, and reuses that file until the commit changes. A value already set is
used unchanged. To run either test without `scripts/check`, set
`FIBER_OLDER_BIN` to that file.

Run the suite from a shell outside any Fiber session. Inside one, such as
through a session's shell tool, a test that starts `fiber session` through
the shared session-spawn test helper is refused before it starts a child,
with the helper's ancestor diagnostic. In a Yard job running on Fiber this
refusal is expected, not a host fault: run the tests that do not start a
session, name the refused tests in the job report, and end done. The check
step runs all the tests, including those refused in the job.

When diagnosing a flaky test that the job cannot run for this reason, do not
rerun it. Work from the code and the failed check's log, quoting the failing
assertion in the diagnosis; let the check step prove the fix. If the log and
code settle no cause, say what evidence would settle it.

A test that starts `fiber` and sends
a session `prompt` is refused with `from_session` only when the caller and
target walks share a session process hosted by that hub
(`docs/permissions.md`, "Sessions on the sockets"). A nested hub's prompt
is allowed because the outer session belongs to another hub. The refusal
says nothing about the code under test.

The completion tests need bash, zsh and fish on PATH, on Linux and macOS: they never skip at runtime for a missing shell, so a machine without one fails them.

A test that runs a command, directly or through a scripted tool call, uses
only the shells above and the standard Unix tools every runner has, such as
`grep`, `sed` and `awk`. `rg`, `jq` and other tools a developer installs are
absent on the Linux runners, and a scripted call to one fails there.

A test never depends on the length of a temporary path: macOS's are long and
Linux's short. A test that needs a line cut makes the line long enough to cut
on any temporary path.

The tests need a user other than root: root bypasses file modes, so the tests
that deny a file or socket by mode fail with a message saying so.

Every portable test runs on all three release targets. A test that applies to
one platform is compiled only for that platform, never skipped at runtime. CI
reports the number of tests run on each target, so an empty suite cannot pass.

Each test uses its own temporary directory and checks only its own processes
and files, never a machine-wide count.

A temporary directory made under `$HOME` records the process that made it. The next one made beside it with the same prefix removes any whose process has exited, so a killed run's leftovers go at the next run.

Every process-group signal in a test goes through a helper that refuses a
group id of 1 or less: `kill(-1)` signals every process the user owns. Tests
outside `support` use the guarded helper in `fakes`; `support` tests use its
local watchdog and `support::group::signal`. Code that signals a process or
group refuses an id of 1 or less the same way, and `scripts/check` fails on a
signal sent anywhere else. A test of that refusal passes the probe signal `0`, or
tests the refusal as a function that signals nothing, so a mutant that removes
the check sends nothing. Mutation testing runs in CI only, never on a
developer machine.

## Flaky tests

### Timeout stack traces

Set `FIBER_DEADLINE_BACKTRACE=1` on the test process to collect a stack when
`Deadline::recv_or_fail` times out: it samples the test process. A timeout
reported through `Diag::report` samples its Fiber child when given a pid;
without a pid it adds no stack. `report_closed` never samples. The setting is
read only after a timeout, except on Linux, where test spawns read it before
exec to grant the test parent ptrace access to the child (a kernel without the
Yama module has no grant to make, and the child starts without one). Unset it, or set
any other value, to keep today's panic text unchanged.

On Linux, Fiber uses `gdb` to attach: the test process grants it ptrace
access for self-sampling; for a child, the pre-exec grant to the parent allows
its debugger to attach. On macOS, Fiber uses `/usr/bin/sample` for one
second. Fiber does not install either tool. Other targets report that no
sampler is configured.

A missing tool, refused attach, unsuccessful exit, empty stack, or sampler
thread spawn failure adds an unavailable note to the panic. A sampler that
exceeds its 10-second bound is killed with its process group, then its worker
thread is joined. The panic keeps the original wait name in every case.

A failed binary-level test retries once. The binary-level tests are the test
binaries in `crates/main/tests/`: `integration` collects the area directories
and formerly single-file programs, while `main_journeys` stays separate for
its opt-in post-merge run. Each area's `mod.rs` declares its files, so a test
is named `<area>::<file>::<test>` in `integration`. A new binary-level test
file joins its area's `mod.rs`; shared support is declared once by
`tests/integration/main.rs`. No
other test retries, including the unit tests in `crates/main/src/`. A pass on retry does not block the
merge, unless the pull request added or changed that test, in which case
the test job fails (`docs/ci.md`). Flakes are tracked per test file. CI opens one flake issue for the file,
naming the test and its failure, or comments on the file's open issue. The
issue's title is `Flaky tests: ` followed by the file's key: an area
binary retains its file key after consolidation, so
`main::integration extension_host::reviewer_setup::the_setup_saves` files
`Flaky tests: main::reviewer_setup`. A root-level test in an area module falls
back to its area title, as in `Flaky tests: main::extension_host`. Old binary
ids keep matching these same titles. Consolidated non-main binaries, including
the `integration` binaries of `config`, `extensions` and `provider`, are keyed
by file module under the package: `extensions::integration lua::case` gives
`Flaky tests: extensions::lua`. A unit-test id
is its module path without the test name or a trailing `tests` module,
because inline `mod tests` lives in its parent's file. Its key appends that
path to the binary: `extensions
host::exec::tests::an_escaped_stdin_holder_does_not_hang_the_run` gives
`Flaky tests: extensions::host::exec`, `extensions
host::tool_tests::a_denied_call_has_no_artifact` gives
`Flaky tests: extensions::host::tool_tests`, and a crate-root test such as
`extensions tests::x` or `extensions x` gives `Flaky tests: extensions`. A
single-file integration binary such as `main::hub_service` keeps its
binary title. Each body the report writes (the issue, a
sighting comment, a pull request comment) names the tested commit on its own
line: `tested <sha> = main <base> + head <head>` on a pull request run, where
the merge commit's parents are main and the pull request head, and
`tested <sha>` on a push run. The shas are full, so the
`git merge-base --is-ancestor` check below takes them as written. The first
failure's text is kept to 1,000,000 characters; longer text is cut
and `...[dropped N chars]` is appended. A body longer than GitHub's
65,536-character limit is written whole across follow-up comments. Within one report job a file's title files or comments once; a repeat
is skipped, and a repeated title takes its runner and detail from its first
occurrence in file-name byte order. On a pull request run the report reads
the failing file from the panic path: when main changed that file since
the run's tested base it files nothing and notes the stale base in the
summary, and when the pull request itself changed that file it comments on
the pull request instead of filing. A failure with no panic path, or any
failure on a push run, files as usual. A flake issue closes when the cause its tests share is fixed, never by
rerunning. A failure on a
commit that does not contain the fix (`git merge-base --is-ancestor <fix> <commit>` is false) neither
reopens the closed issue nor counts against the fix.
A flake issue also closes when its file has gone quiet: no sighting, in CI
or a local gate, for 14 days and for at least 500 runs of the `CI`
workflow since the last one, both counted from that sighting's date. Both
bounds must hold, so a stretch with little CI doesn't count as quiet. Triage closes
it as not planned, without a fix commit, so any later failure reopens it
under the rule below.

A test file has one flake issue for its whole life. When no issue with its title
is open, the report looks for a closed one. A failure on a commit that
contains that issue's fix reopens it, with the sighting as a comment, and
puts `needs-triage` back on it: the fix did not hold, so its root cause was
wrong. The fix is the most recent `closed` event's `commit_id`: the commit
that closed the issue. When that commit is null, the fix is the commit in
the newest `Resolved by #<n>, merged as <40-hex sha>.` line in a comment
by `switchyard-agents[bot]` since the latest `reopened` event. Without such
a comment the issue reopens on any failure. An unreadable comments listing
makes the action unknown, so the report writes nothing. A comment's commit
counts as the fix only when it is on main. When CI's checkout lacks it, when
it is not an ancestor of main's head, or when main's head can't be read, the
action is unknown, and the job summary says so. This is checked before the
commit the failure ran on. Where
a file has several closed issues, the most recently closed is the one: the
greatest close time wins, and on a tie the higher issue number. Where the
issue has several `closed` events, the latest wins the same way: the
greatest `created_at`, and on a tie the greater event `id`. Only a file with
no flake issue at all gets a new one. The decision emits exactly one action
per unique title, whatever the runner lists repeat; the unit tests assert
that contract.

A sighting outside CI, such as in a local gate, is a comment on the same
file's issue with its command and output; a file with no issue gets one. For the
new issue's milestone, see `docs/agents/triage-labels.md`, "Sorting a new
ticket".
The issue is worked as one ticket: its pull request names the cause the
file's flaky tests share, such as a fixture, a wait helper or a timing
pattern, and fixes that, not one test at a time. It shows the whole file
passing 30 times under load, the count the CI `stress` job uses
(`docs/ci.md`), as 30 separate runs of `cargo nextest run -E
'binary(=<target>)'`. Where the file is one module of a shared test binary,
such as `shell_look.rs` in `screen_looks`, each run selects that module, as
`-E 'binary(=<target>) & test(/^<module>::/)'`, and a failure in another
module goes on that module's own issue. One `--stress-count 30` run does not qualify, because
nextest cannot check the load between its own attempts. Each run first prints
the CPU count and the one-minute load, read the way `scripts/check` reads
them (above), and a run counts only when the load it reports
is at least the CPU count; an unloaded run is inconclusive and reruns, and a
failure under any load is a failure. The pull request says how the load was made.

The `loaded-runs.yml` workflow (`docs/ci.md`, "Manually dispatched
workflows") is how the 30 loaded runs are made. Shared build hosts are not
loaded for them. Start it on a runner whose platform compiles the file's
flaky tests:

```sh
gh workflow run loaded-runs.yml --ref main -f ref=<branch> -f package=<package> \
  -f binary=<target> -f module=<module> -f runner=ubuntu-24.04
```

Leave `module` out to run the whole binary. `runner` is `ubuntu-24.04` (the
default), `ubuntu-24.04-arm` or `macos-26`. The ref must hold `cargo xtask
loaded-runs`, so a branch without it merges `main` first. The job summary holds
the table the pull request links.
A pull request that only adds failure context to a flaky file's tests, such as
a log tail in a panic message, is not that pull request: it closes nothing, names
no cause, changes no wait, timeout, retry, fixture or test step, and so needs no
30 runs.

Crate-level and cross-crate tests never retry: they are deterministic, so a
failure there is signal.

## Journey suite

The main journeys in `crates/main/tests/main_journeys.rs` drive the release
binary, so build it first, then name it and an empty failures file the
suite appends to rather than creating:

```
cargo build --release -p main
: > /tmp/journey-failures.txt
FIBER_JOURNEY_BIN=$PWD/target/release/fiber \
FIBER_JOURNEY_FAILURES=/tmp/journey-failures.txt \
cargo nextest run -p main --test main_journeys
```

Without the variables the run panics naming the missing one, not how to
satisfy it. A journey failure does not block a merge (`docs/ci.md`,
"The journey suite").
