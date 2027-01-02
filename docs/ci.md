# CI

What runs in CI, on which runners, and what must pass before a pull request
merges and before a release ships. This is what is true now, not a plan. It
is settled by
[CI: what runs, where, and what gates a merge](https://github.com/aakshintala/fiber/issues/62);
that ticket's resolution holds the rationale and the rejected alternatives.

The checks themselves are set elsewhere: tests in `docs/testing.md`, lints
and file rules in `docs/code-quality.md`, crates and supply chain in
`docs/dependencies.md`, budgets in `docs/performance.md`, and the tool
definition size budget in `docs/tools.md`. What a release contains is
`docs/releasing.md`.

## Runners

CI is GitHub Actions on GitHub-hosted runners: `ubuntu-24.04` for Linux
x86_64, `ubuntu-24.04-arm` for Linux arm64, and a macOS arm64 runner. The
repository is public, so minutes cost nothing. The account is on GitHub Pro,
which runs at most 40 jobs at once and at most 5 macOS jobs at once, shared
by every repository on the account. A code pull request uses `lint`,
`test_archive`, two `test_parts` machines, `platform_checks`, and the
`test_linux` collector (six Linux x86_64 check/test jobs in all, plus
selection and verdict), plus `bug_red_linux` on bug pull requests unless
their body has a complete `## Budget breach` section. The archive and its
parts do not overlap; the collector starts after the parts finish. Outside
mutation shards, a pull request holds at most 6 Linux machines at once,
including a bug-red leg and the conditional `arm64_static_pie` job: 15% of
the account's 40 slots. The partition count is set once in selection (two),
not independently in each consumer. It stays at two even if the Linux run
misses the 15-minute target. Yard shares these slots; this split may merge
only after Yard's split has had a day of queue-time observation, and must
wait for Yard to cut parts if one job in ten waits over a minute.
Pull requests also run macOS arm64 jobs
(the macOS leg of `test` when an added or removed line contains `target_os` or
a changed `.rs` file present at head has `worktree` in its path,
`bug_red_macos` on the same bug pull requests under that same condition or
with the label `macos-proof`, `clippy_macos` when its diff touches a file
containing `target_os`, and `scripts_self_test_macos` when its diff touches
`scripts/`; these jobs run on the macOS arm64 runner
("On every pull request that changes code")). The `arm64_static_pie` job
runs on Linux arm64 when the diff changes `.cargo/config.toml`, the root
`Cargo.toml`, `rust-toolchain.toml`, `.github/workflows/ci.yml`,
`.github/workflows/release.yml`, or a workspace `Cargo.toml` outside
`research/`. It builds the release binary with the shared arm64 linker setup
in `.cargo/config.toml`: `musl-gcc`, `-C link-self-contained=no` and
`-static-pie` use the system musl `rcrt1.o` start file. The job checks that
the binary is a static PIE, launches it, and runs the paging jig. This
pull-request check does not replace the release and nightly launch checks in
`release.yml`.
Each macOS job holds one macOS slot against the 5-slot cap while it runs. No
macOS job is split or added by Linux test partitioning. A push to `main` holds
one more macOS slot than its macOS test leg: `platform_checks_macos` runs
beside it ("The backstop on `main`"). A push that selects `main` holds a
third, for the second part of the macOS tests ("Test partitions"). The scripts job is
selected only for pull requests
with a path under `scripts/`, never on the backstop. A pull request that fixes
a break or budget breach may exempt its bug-red legs only with an unfenced
`## Budget breach` section; see "The merge gate" for the required measurements
and effect. CI checks only that the section and both lines are present;
reviewers judge the measurements. Draft and ready pull requests select
the same jobs, except that a draft runs mutation testing only under the rule in
"The merge gate". The Linux arm64 test leg, `stress` and `release` run only
on the backstop, which is a push to `main`; the macOS arm64 test leg also
runs there and runs on a pull request when an added or removed line contains
`target_os`, or when a changed file present at head has a path that ends in
`.rs` and contains `worktree`. The selection then gives `test` a macOS-only
runner list. A bug pull request uses a macOS job (`bug_red_macos`) under the
same condition or with the label `macos-proof`; a pull request whose diff
touches a file containing `target_os` uses `clippy_macos`. The 40-job cap is the one CI reaches: from 2026-10-07 to
2026-10-09 every job that queued for more than 15 minutes waited while 38 or
more jobs ran, and the macOS cap held jobs back for 85 of 3,250 queued
minutes. A change that saves jobs, such as fewer mutants shards, shortens the
queue; one that saves only macOS jobs does not.

Nightly releases run in their own concurrency group (`release-nightly` in
`.github/workflows/release.yml`). A nightly may overlap a backstop run and
waits for a 5-slot macOS cap slot like any other queued job. The group does not cover the whole cap. Pull-request macOS jobs
(`test`, `bug_red_macos`, `clippy_macos` and `scripts_self_test_macos`), stable push releases (the `release-push` group), manually
dispatched workflows, and other repositories on the account still use macOS
slots beside a nightly.

Every runner has a C compiler, which `mlua` needs to build Lua
([ADR 0006](adr/0006-extension-runtime-lua.md)).

## The merge gate

One check is required to merge: `CI`. It passes only when every job the
selection chose succeeded and every job it did not choose was skipped. A
selected job that skips fails `CI`. If the selection itself fails, `CI`
fails. On a draft pull request the verdict
job reports as `CI (draft)`, so the required `CI` check stays pending. A
draft selects the same jobs as a ready pull request except mutation testing:
a draft runs it only when its head branch starts with `yard/` or it carries
the label `mutants` (see "On every pull request that changes code"). The
`bug_red` legs run on drafts too. Marking it ready runs the whole selection
again at the same head, reusing a same-head mutants pass.
The owner can merge without a green `CI` only by a break-glass merge
(`docs/workflow.md`, "Break-glass merge").

Every job in `.github/workflows/ci.yml` but the verdict job is in the
verdict job's `needs`, except the jobs that report without gating it
directly: `bench_comment`, `cache_prune`, `flake_decide`,
`flake_report`, `bug_red_linux`, `bug_red_macos`, `journey`, `journey_report`.
A run can conclude `failure` while `CI` passes, when the job that failed is
one of these: the merge verdict is the `CI` check, never the run's
conclusion.
The bug-red legs report nextest's status to the `bug_red` collector, or
`script-failed` when a red-commit script self-test fails before nextest. A
passing self-test falls through to nextest, whose status remains authoritative.
The collector is in the verdict's `needs`; raw results are not selection entries. A budget-breach pull
request may exempt these legs by including an unfenced `## Budget breach`
section in its body with both `Base:` and `Head:` measurements. Selection
skips the bug-red legs and collector only for that complete section, and
writes the exemption message to the selection summary. The docs check fails
when any other job is missing from `needs`, so a new job, such as a new
shard, cannot run without gating the merge.

The selection is one job that every other job waits for, so it does as
little as it can: it works out the selection and, on a pull request, runs
the docs check, below.

A branch does not have to be up to date with `main` to merge, and there is no
merge queue. The backstop on `main` catches two pull requests that each
passed alone but break together. Each push queues a backstop run. Lint,
`test_linux`, `test` and `release` use the diff since the last `main` commit
whose backstop passed; `stress` instead uses the pushed commit's first parent,
so it can finish even while `main` is red. A pull request runs `main`'s
workflow against its own head, so when a `main` commit changes `ci.yml`
together with the code it calls, a branch from before that commit fails on
what the workflow now passes, such as an unknown argument, until it merges
`main`. GitHub reads the workflow from `refs/pull/N/merge`, so a pull request
that edits `ci.yml` runs its own edit, and the pull request's own run proves
that edit.

A newer push to a pull request cancels that pull request's older run. A
label, a change from draft to ready or a reopen at the same head cancels
nothing: the run in flight finishes, then the new event's run, which waited,
runs the whole selection again at the same head. At most one run waits, and
a newer event replaces it before it starts. Rerunning everything keeps the
`CI` check, which is the latest run's, from hiding a failure in the earlier
run. A ready run still reuses a same-head mutants pass instead of rerunning
those shards ("On every pull request that changes code"). Pushes
to `main` share one group that cancels nothing: the running backstop finishes
and a newer push waits, replacing any older one that waits ("The backstop on
`main`").

## Selection

`scripts/check --scans` runs the docs check and the shared source scan list
without building workspace crates other than xtask and its dependencies. It
accepts `--base REV` and optional `scan:<name>` arguments to run only named
scans. It runs all selected scans even after a failure and reports their names
on one `scripts/check: failed:` line. Each selected scan prints its elapsed
whole seconds, including when it fails. The full check uses the same list for
code changes, as does `--rules-by-path`. The shared-only check skips
`unsafe-table` and `dependency-list`, which CI's selection job runs instead.
ShellCheck and cargo-about remain in the full check because they require
separately installed tools.

A pull request runs only what its diff can affect. `scripts/check-reviewer-eval` rebuilds and compares the committed reviewer-eval set when a diff touches `crates/loop/tests/fixtures/reviewer_eval/`, `crates/loop/examples/review.rs`, `crates/loop/tests/support/review.rs`, or the checker itself.

- A diff in which every file is Markdown, or is under `docs/` or
  `research/`, runs no job after the selection, whose docs check is the
  whole run. A file under `research/tui-prototype/` is an exception: it
  selects `lint`, which checks the prototype, and no tests. A script
  self-test's input selects `lint` too ("Script self-tests"). A file a crate
  compiles in is another exception, below. A file
  under `providers/` or `extensions/` is the last exception: it runs the
  package readers, below, even when it is Markdown.
- A diff that changes `Cargo.lock`, any `Cargo.toml`, `rust-toolchain.toml`,
  anything under `.github/` or `scripts/`, `clippy.toml`, `deny.toml`,
  `.cargo/config.toml` or `.config/nextest.toml` runs everything. The
  `arm64_static_pie` job is selected only for present changed paths matching
  `.cargo/config.toml`, the root `Cargo.toml`, `rust-toolchain.toml`,
  `.github/workflows/ci.yml`, `.github/workflows/release.yml`, or a workspace
  `Cargo.toml` outside `research/`; the selection chooses whether that job
  runs. These files are matched outside `research/`, which is not part of the
  workspace: a manifest there is a docs file.
- A file a crate compiles in runs that crate alone, not the crates that
  depend on it. This covers Markdown anywhere, and any file outside the
  crate. A change to `docs/events.md`, `docs/errors.md` or
  `docs/invocation.md` runs `contract`, whose tests check
  the code against them. A change to `docs/extensions.md` runs `extensions`,
  whose tests check its hook keys table against the code. A change to `docs/tui.md` runs `contract` and
  `tui`. A change to `docs/ci.md` or `docs/performance.md` runs `xtask`, whose tests pin the fast session_list ceiling to the 9V45 class data in `xtask/tests/class_data/`, recomputed from it by the `docs/performance.md` rule. A change to a built-in skill under `docs/skills/` runs `loop`, whose
  tests check it parses, and `main`, whose tests install it. The selector derives these files from the sources: every `include_str!` or `include_bytes!` string literal, and every `#[path]` module file, that names a Markdown file anywhere or any file outside its own crate maps that file to the crate that compiles it in. The gate fails when
  an include's argument is not a string literal. Tests read a repository file only by compiling it in,
  except a package reader's read of a first-party package through
  `CARGO_MANIFEST_DIR` (next item); the gate fails on any other run-time read.
  An `include_str!` path resolves from the source file that holds it.
- A diff under `providers/` or `extensions/` runs the binary-level tests
  and every crate whose tests read a first-party package. The selector lists
  the crates that read packages. The gate fails when the list and the source
  disagree.
- Any other diff runs the crates it touches and every crate that depends on
  them, read from the workspace's dependency graph
  ([ADR 0002](adr/0002-module-boundaries-are-crate-boundaries.md)).
  Binary-level tests depend on every crate that ships, so any change to one
  runs them. `xtask` ships in no binary, so a change to it alone runs its
  own tests. A changed file that is documentation, under `providers/` or
  `extensions/`, or a file a crate compiles in is not a candidate — docs
  files do not own a crate, and files a crate compiles in run their crate
  without dependents. For each crate the diff touches, when every candidate file in
  that crate is a test file — under `tests/`, named `tests.rs` or ending
  `_tests.rs`, or under a `snapshots/` directory — the diff runs that crate
  without the crates that depend on it, except the crates that depend on it
  only through a development-dependency, which run one hop with no further
  fan-out; a crate with any other candidate file runs with its dependents,
  where development-edges propagate one hop and normal edges transitively.
  Run-everything paths and diffs touching the prototype directory keep their
  rules above and below.
- Every diff that runs the binary-level tests also runs `fiber extension
  test` for every first-party package that has cases, not only the changed
  ones ("Testing an extension"). A change to Fiber's own code can break a
  package that did not change. The release-profile job, `release`, never runs
  on a pull request; the backstop measures it on every push ("The backstop
  on `main`").
- No diff selects `release` on a pull request, whatever it touches: not the
  binary-level tests, not the code the release job runs or the table it
  judges against (`crates/bench`, `xtask/src/bench*`, `scripts/release-size`,
  `scripts/stored-results`, `docs/performance.md`). A broken harness or judge
  fails the backstop run instead of failing the pull request.
- `release` always runs the "Session, memory kept after 10 busy turns"
  workload (`docs/performance.md`): a push measures every workload. The loop
  holds the session's state, so a diff elsewhere rarely moves the row.
- The backstop measures every timing row on its release binary
  (`docs/performance.md`), whatever the diff touches; the selector still maps
  each diff to rows for the record, but no pull request runs the head or base
  passes. `session start` maps to `crates/contract`, `crates/support`,
  `crates/log`, `crates/loop`, `crates/doors`, `crates/provider`,
  `crates/routing`, `crates/tools`, `crates/mcp`, `crates/jobs`, `crates/net`,
  `crates/worktree`, `crates/extensions`, `crates/config`, `crates/hub` or
  `crates/main`; `sessions list` to `crates/config`, `crates/cli`,
  `crates/doors`, `crates/hub`, `crates/contract`, `crates/support`,
  `crates/log`, `crates/worktree` or `crates/main`; the terminal rows
  (`terminal first frame`, `terminal attach`, `terminal wheel`) to the
  session-start crates plus `crates/tui` or `crates/cli`; `paging` to
  `crates/tui`, `crates/contract`, `crates/support` or `crates/log`;
  `sandbox setup` to `crates/tools/`. Every other path maps to every row, and
  a `.md` file under `crates/` counts as code. A regression that reaches a
  row through a dependency the mapping misses surfaces at the backstop.

The selector has its own tests.

## The listed files

A pull request's mutation testing blocks a merge only for the files where a
fault is dangerous: permissions and the command reviewer, saved sessions,
crashes, cancelling and processes, and secrets. `xtask/mutants-paths.txt` lists
them as `cargo mutants --file` globs, with `!` introducing an `--exclude`
glob, and `scripts/mutants-file-args` hands the same list to Selection and to
every mutants shard. `crates/tools/src/shell/guard.rs` is excluded: it only
adds a reviewer note, and its small plain and `sudo` note tests remain in the
suite, including when the test cut reaches them. The rest of the shell tree,
including new files, remains listed. In a listed file a missed mutant fails
`CI`; a timed-out mutant is named in the job summary but does not fail it,
even when another mutant is missed (which still fails). Other failures, such
as out of memory or disk, still fail. A diff that touches none of them starts no shard.
The scheduled run still mutates all code over its rotation and reports
survivors elsewhere without asking for a test. An `xtask` test fails when a
pattern matches no file. Taking a path off the list weakens a check and needs a
second role's agreement.

## Script self-tests

`scripts/check` runs the self-tests of our own scripts through
`scripts/test-script-selftests --base REV`, except in `--scans` and, unless
the diff is docs only and selects no crate, `--shared-only`. They all run when the change from the merge base with REV touches
`scripts/` or a file a self-test reads outside it, and otherwise none does.
`scripts/script-selftest-inputs` lists those files; a self-test that starts
reading another file adds it there, and one whose inputs cannot be listed runs
on every change. The reviewer-eval drift check runs code compiled from more
crates than can usefully be listed, so it also runs, alone, on any change under
`crates/`. On a pull request that runs no `test_linux`, a changed file in the
list selects `lint`, which runs them. They all run on `main`, so a missing entry shows there, and whenever
there is no base to compare with; `scripts/check` then runs them before
selection, which fails.

The self-tests run at the same time, at most as many as the check's thread
count, or one per CPU where the check keeps the runner's own count. Each one's
output is printed whole when it finishes, and any failure fails the run.
`leak-scan` and `measure-process-tree` read the machine's process table, so
each runs alone, before the rest.

## On every pull request that changes code

On every code pull request, ready or draft, `test_archive` builds the
selected Linux x86_64 test binaries once with `cargo nextest archive` through
`scripts/check --archive`. Two `ubuntu-24.04` machines (`test_parts`) run
`--partition` from that archive, with fail-fast disabled so both finish.
`platform_checks` runs clippy, script self-tests, extension cases and doc
tests beside the archive and partitions; `lint` runs the shared checks
beside them. The archive job also runs the leak probe against its build.
`test_linux` joins the partition results with `scripts/check --merge`, then
runs the ignored systemd tests from the same archive. When selection omits
`main`, the builder also archives just `hub_service` separately, preserving
that always-run check without enlarging the selected suite. It preserves the
`junit` artifact, retry lists, touched-retry check, head-vs-base comparison
and `mutants_eligible` output. Missing, unfinished or miscounted partitions
fail closed, as do leak failures; only complete test-only failures can be
compared with the base. All three new job IDs are in `ci`'s `needs` and
explicitly checked by its verdict. `scripts/check` without a split mode
still runs the whole gate locally (`docs/workflow.md`, "The gate").
A pull request fails only on the tests it newly broke against its base. The
Linux arm64 test leg of `test`, the release build and size check, and the
stress run move to the post-merge run on `main` ("The backstop on `main`").
When an added or removed line contains `target_os`, or a changed file present
at head has a path that ends in `.rs` and contains `worktree`, selection gives
`test` a macOS-only runner list. A file that only holds `target_os` elsewhere,
or a rename that changes no line, selects no macOS tests. The path trigger is
there because Git worktree code behaves differently on macOS without saying
`target_os`; it does not select `clippy_macos`. The pull request runs only that
macOS arm64 combination, while the backstop runs both test legs. `test_linux`
runs the original, unsplit platform checks on the backstop too, as does the
Linux arm64 leg of `test`. On the backstop the macOS checks are split over two
jobs. The macOS leg of `test` runs `scripts/check --platform-tests-only`:
nextest, the leak probe and its own leak scan, after the workspace build.
`platform_checks_macos` runs `scripts/check --platform-checks-only` beside it:
script self-tests, clippy, extension cases, doc tests, its own leak scan and
the release publish reachability check. Each of the two jobs scans for leaks
because a scan covers only the processes of its own run. The new job has a
60-minute limit, generous until it has twenty runs of history. It is in `ci`'s
`needs`, so its failure fails the run. A pull request's macOS leg is not split.
When the push selects `main`, the macOS leg of `test` is two machines instead
("Test partitions").
The unsplit platform check:

- first checks free space in the scratch directory and on the `target`
  filesystem (`scripts/check-resources preflight`), and exits 75 without
  building when either is too low (`docs/workflow.md`). On Linux,
  `FIBER_CHECK_DISK_FLOORS=ci` picks CI's floors instead of the local ones,
  for a machine that runs one check at a time; its only value is `ci`, and
  yard sets it only for checks it sends to such a machine. Hosts that run
  several checks at once keep the local floors. Any other value, or `ci` off
  Linux, exits 2.
- exits 75 when a compile or link step is killed for lack of resources
  (`scripts/check-resources classify`)
- compiles the selected crates with the debug profile, every target,
  through clippy and nextest; the whole workspace is built by the backstop
  ("The backstop on `main`")
- runs clippy with the workspace lints across all targets, so code compiled
  only for one platform is linted on that platform; it passes `--keep-going`,
  so the step goes on past a failed crate and lists the lint errors of every
  crate that can still be built (a crate that depends on a failed one is
  skipped)
- runs the selected tests under nextest, and doc-tests with
  `cargo test --doc`
- scans for processes the tests leaked, failing with their PIDs and commands
  (`docs/testing.md`, "Running tests")
- reports how many tests ran
- prints each phase's seconds as `== time: <phase> <n>s`, and all of them
  again before the pass or fail line, on success and on failure; the test
  build and the test run are separate phases
- runs the extension tests with the `fiber` and sibling `fiber-keeper` the
  test build made when the selection includes `main`; otherwise, or in the
  checks-only job, builds both before running the cases

When the pull request's diff touches a file containing `target_os`, a second
job (`clippy_macos`) lints the xtask-selected crates on the macOS arm64
runner: the workspace lints across all targets with `-D warnings`, clippy
only, no tests. An empty selection logs and succeeds without running cargo.
The trigger reads the names-only diff at the head commit, so a pull request
that moved a gated file still fires it and a deleted file never does; it
fires on pull requests only, never on the backstop. Its known gap: a
macOS-only error in a file containing no `target_os` does not trigger the
job.

When a pull request's names-only diff contains a path under `scripts/`, the
`scripts_self_test_macos` job runs `scripts/test-script-selftests` on macOS
arm64 with the runner's system `/bin/bash`, all of them ("Script
self-tests"). Before it, the job runs
`cargo fetch --locked` for `research/session-search`, so the offline clean in
the session-search lockfile self-test finds its registry index; the job restores
no Cargo cache. This is the same entry point that
`scripts/check` uses for its script self-tests. The job triggers only on pull
requests, never on the backstop; there `platform_checks_macos` runs them.
The job holds one macOS slot while it runs.

The debug profile sets `panic = "abort"`, as the release profile does, so
the `fiber` binary that binary-level tests start behaves like the one that
ships. Cargo ignores the setting when it builds the test harness.

When the Linux run fails, the job compares against the base commit before
the verdict runs. It writes the failed tests to a file as exact nextest ids,
one per line, then checks out the base commit in a scratch worktree and
reruns exactly those tests there, under the same retry profile the head ran
under. A base pass on retry still counts as a pass, so a retry never masks a
head break. The scratch checkout never touches the job's own checkout,
target directory or caches.

The verdict fails only the newly broken tests: an id that fails at the head
and passes at the base, or that the base list does not name because the pull
request added the test. An id that also fails at the base does not fail the
pull request, and an id the base lists but never runs is dropped and named. A
base that does not build, or whose test list fails, proves nothing old, so
every head failure fails the pull request. Both files travel to the verdict
as an artifact; a missing file fails closed there too.

### Test partitions

`scripts/check` can run the selected tests as several partitions, on several
machines. Pull requests use these modes on Linux, from one build. A push to
`main` uses them for the macOS tests (below); its other legs keep the
single-machine run. `scripts/check` with none of them still runs everything
in one command. `--platform-checks-only` runs the platform checks without
nextest or its leak probe, for the parallel `platform_checks` and
`platform_checks_macos` jobs. `--platform-tests-only` runs the other half,
nextest and the leak probe, for the macOS leg of `test` on the backstop.

A push splits the macOS tests in two when its selection includes `main`,
whose binary-level tests are most of the run: it took 896, 1,181 and 1,189 s
on one machine in three runs on 2026-12-29 and 30. Without `main`, splitting
saves under a minute, so one machine runs them. `cargo xtask plan` decides,
and lists the matrix legs in `test_legs`.

Each of the two machines builds the tests itself: it runs `scripts/check
--archive`, then `--partition` from its own archive. Downloading one machine's
build would need a third macOS job ahead of both, or would make the second
part wait for the first machine's build and the transfer. Building costs the
second machine's runner time, which is free on a public repository, and one
macOS slot. On the CI runner, four pushes to `main` on 2026-12-29 and 30 (runs
52690468501, 52662774597, 52626653316 and 52651095941) spent 532, 886, 535 and
518 s in "Build the whole workspace" and 63, 10, 359 and 72 s building the
tests, so the second machine repeats about 10 to 15 minutes of building. The
leak probe and the `alloc-stats` and `dhat-heap` runs happen on the first part
only. `test_macos_merge`, on Linux, joins the two parts with
`scripts/partition-results merge`, which fails on a missing part or a test run
twice or not at all, and joins their lists of tests that passed on retry into
the `flaky-tests-macos-26` artifact.

The Linux archive artifact is already zstd-compressed, so upload compression is
disabled. Each part downloads it, and the collector downloads it for ignored
tests; its retention is one day. This trades one upload and three downloads
against compiling the selected test binaries on each test machine. The
904 MB archive took 5 s to upload and 10 to 63 s to download on the three
jobs, against 4m47s for the step that builds it; transfer is cheaper than
recompiling.

Two hosted runs measured from run start:

| Run | Commit | Last test part | Collector finished | Result |
|---|---|---|---|---|
| 52234711933 | `9ed6e653` | 12m01s | 14m30s | Green |
| 52200068264 | `6f04e83c` | 12m33s | 23m52s | Failed tests rerun on the base |

Both runs held at most four Linux machines at once (lint, archive, platform
checks and arm64 launch). Both finished the test parts within 15 minutes;
the base rerun took the second run's collector beyond that target. Do not
increase the two parts to meet it; report the times and remaining cost if
it is missed.

- `scripts/check --archive FILE [--base REV]` builds the selected crates'
  tests and writes them to a nextest archive (`FILE` ends in `.tar.zst`),
  with the examples the tests start. It runs no test. A selection with no
  crate writes no archive and passes.
- `scripts/check --partition N/M --archive-file FILE --results DIR` runs part
  N of M from the archive and compiles no test. The archive unpacks into the
  checkout's `target`, and a test starts `fiber` by the path it was built at,
  so the checkout is the commit the archive was built from, at the same path
  as on the building machine. `NEXTEST_PROFILE` applies as in a whole run, so
  under `ci` a failed binary-level test retries once. The leak scan runs
  after the tests, and a leak fails the partition. `DIR/partition-N` then
  holds the partition's `junit.xml` and a `result.txt` with the partition, the
  number of tests the whole selection has, the leak scan's exit code and the
  run's exit code. nextest keeps its own thread count.
- `scripts/check --merge DIR` finds every `result.txt` under `DIR` and joins
  them (`scripts/partition-results`). It fails, naming each reason, when a
  partition is missing, unfinished or failed, when a test ran in two
  partitions, when the partitions disagree about the selected total, or when
  the tests they ran do not add up to it. It prints how many tests ran, and
  names each failed test's classname and name on stderr.

The merge writes to `DIR` what the steps after a whole run read:

| File | Holds | Read by |
|---|---|---|
| `junit.xml` | every partition's test cases | the `junit` artifact |
| `flaky-tests.txt` | the tests that passed on retry | `flake_decide`, `cargo xtask touched-retries` |
| `collection-complete.txt` | `true` when the partitions add up, else `false` | `flake_decide`, the `touched_retries` step |
| `head-failures.txt` | the failed tests' nextest ids | the comparison with the base, `mutants_eligible` |

`head-failures.txt` can excuse a failed run, because a test that also fails at
the base does not block. The merge leaves it out when the partitions do not
add up, when a partition's leak scan failed, even beside a failed test, and
when a partition failed with no failed test, so none of these can be excused.

These modes run only the tests: the leak probe, the script self-tests, clippy,
the extension cases and the doc-tests are not in them.

### The one-week trial

For one week after this gate lands, count pull-request CI failures where
`scripts/check` passed on the same head, and record the count on
[#4272](https://github.com/aakshintala/fiber/issues/4272). Near zero means a
follow-up can drop pull-request CI and keep the post-merge run.

The test jobs set `FIBER_DEADLINE_BACKTRACE=1`, so a test that times out in
`Deadline::recv_or_fail` adds the stuck process's stack to its failure
(`docs/testing/running.md`, "Timeout stack traces"). On Linux the job
installs `gdb` when the runner image lacks it.

A failed binary-level test retries once. A pass on retry does not fail the
run, except for a test the pull request touched (below): CI opens a flake
issue for the test's file, or comments on the open one
(`docs/testing.md`, "Flaky tests"). The consolidated `main::integration`
program retains area and file modules: for
`main::integration extension_host::reviewer_setup::the_setup_saves`, the title
stays `Flaky tests: main::reviewer_setup`. A root-level area test keeps
`Flaky tests: main::<area>`, and a formerly single-file integration test keeps
`Flaky tests: main::<file>`. Old area-binary ids are still recognized so
existing reports find the same issues. Consolidated non-main binaries, including
`config::integration`, `extensions::integration` and `provider::integration`,
are keyed per file module: `extensions::integration lua::case` gives
`Flaky tests: extensions::lua`. A unit-test binary is keyed per file,
as in `Flaky tests: extensions::host::exec`, and other single-file integration
binaries keep `Flaky tests: <binary>`. The retry is nextest's `ci` profile over
the `crates/main/tests` binaries, and two report jobs file the issue. The
read-only `flake_decide` job holds only `contents: read` and `issues: read`:
it downloads each selected test leg's exact `flaky-tests-<runner>.txt`
artifact, tolerating a missing artifact so the collate can report that leg as
partial when another selected leg has a readable list. It fails closed on a
cancelled or skipped selected leg before downloading anything (an empty list
with a true marker is a complete empty result): a leg whose tests failed but
whose list was written still feeds the collate, which fails closed only when
no readable list feeds it: no list at all, or an existing-but-empty list with
a `false` marker, which does not feed when no other readable list exists. The reporter files for the legs it
has. It then looks
up the complete open and closed issues, asks
`cargo xtask flake-report-events` which issue numbers need event fetches,
fetches only those endpoints, and runs
`cargo xtask flake-report --tested-commit` to decide one JSON-lines action
per unique title, probing ancestry itself only for each selected
latest fix, and passes main's head as `--main-ref` to check a fix taken
from a comment. It then runs `cargo xtask flake-classify`, which reads the
runner lists and the two file lists git diffs from the merge base, and
writes one classification line per unique title: a stale base, a
file the pull request owns, or the issue lookup. It uploads one combined
`flake-report-data` artifact carrying the decision lines plus the
classification lines. The write-only
`flake_report` job holds `contents: read`, `pull-requests: write` and
`issues: write`, checks nothing out and runs no Fiber code: it downloads
only that exact combined artifact, with no Actions API call and no added
permission, guards on it, comments on the open issue, and otherwise
carries out the one decided action per title after validating the reopen
predicates, labelling a new issue `test-only`, and rechecking the open
titles immediately before the write. Unknown decisions name the failed
lookup so the summary does too. One report writes at a time:
`concurrency.group: flake-report` with `cancel-in-progress: false` and
`queue: max` serialises runs, and GitHub cancels a new report past its 100
pending reports; two runs racing to file the same title can still file
twice, and the recheck keeps that window small. Pinned actionlint 1.7.12
does not know the `queue` key, so the workflow step ignores only that one
unsupported-schema diagnostic. The workflow-level
concurrency is unchanged: a newer push still cancels an older pull request
run, which can lose its report, and a later test run reports the flake
again. No other test retries.

The `stress` job runs only on the push to `main`, never on a pull request.
A test the push adds or changes runs 30 times under the `stress`
profile, which never retries. When the push fixes a flaky test,
each test the linked flake issue names runs 100 times, in every binary
that compiles it. One failure fails the run. On a pull request, a pass on the
retry above fails the test job when the pull request touched the test.

The `stress` job runs on Linux x86_64 beside the
test jobs and builds from the same restored cache. Its plan reads
the diff from the pushed commit's first parent. The tests it runs are
the test functions the diff adds or changes, found by
`cargo xtask stress-plan`. An empty plan skips the run unless a changed
source contains a test function, at least one indexed test binary compiles
it, and every such binary lists no tests; this error also applies when the
diff changes only helper code. A test-name mismatch is not caught when a
binary lists other tests. A changed file under `tests/` with no test
function selects nothing and skips the run. A source with a top-level
`#![cfg(...)]` inner attribute is excluded from this error. A test
function in a target whose `Cargo.toml` declares `test = false` is not one:
only an explicit `--test <name>` builds such a target, so a plain filter
matches nothing in it, and a diff whose touched test functions are all in
such targets skips the run. The plan is then intersected with
`cargo nextest list` on the runner. The plan writes the filter to
`$RUNNER_TEMP/stress.toml`, which the run step passes by path with
`--tool-config-file`; the filter text does not travel in an environment
variable or command-line argument. Linux caps each argument and environment
string at 128 KiB (`MAX_ARG_STRLEN`). The run step annotates an
`Argument list too long` failure as `Stress run could not start`. The
always-run cost step annotates a failed run step that never wrote its start
marker as `Stress step did not start`; no test ran. Both are job failures; the annotation says only why no test result exists. A touched test the runner
does not compile, such as
`cfg(target_os = "macos")` on this Linux x86_64 job, is dropped from the
plan, named in the job output and not stressed. It still runs in the
macOS leg on the backstop. A plan left empty by that intersection skips
the run. A run whose
filter matches no test, or whose iteration runs a different number of tests
than the plan names, fails the job. The plan names one test per instance:
a unit test that more than one `lib` or `bin` binary of its package lists is
named once for each. The count is read from the linked issue's
labels, which decide whether the push fixes a flaky test. Which tests
run 100 times is decided by the names: each test the linked flake issue names
runs 100 times and every other selected test runs 30; when the issue names no
test, every selected test runs 30 times. Nothing caps the test set: the job stresses
every test the plan selects. The job is in `ci`'s `needs`; a failure
fails the push's run and stops no merge. It writes its wall
time, runner minutes and selected tests to its job summary. On a pull
request, a touched test still gets nextest's one retry but a pass on that retry fails the
test job (`cargo xtask touched-retries`).

Names are the test ids on the linked issue's marker lines, the body and the
comments together: the filer's "The test `...` passed after a retry" sentence
names one test per sighting, normalised past the binary prefix. Old integration
program ids from before the programs merged are matched to their current
module-qualified names. The plan step
writes the body and each comment to a file and `stress-plan` reads the names
from it, matching each against the tests the plan selected; a name that
matches no selected test runs nowhere and is reported as unmatched in the
plan output. With names and a flaky-test fix the plan runs twice, `--only
named` and `--only rest`, writing one filter file per group; the run step
executes one nextest invocation per non-empty group, each with its own count
and its own check, skipping an empty group and naming it in the summary. A
heading per group carries its count, and the single aggregate cost step keeps
the job envelope.

The Linux x86_64 full-suite run uploads its JUnit XML as the `junit`
artifact, kept 7 days. It holds only XML this run wrote: the full-suite
`scripts/check` output after retry handling, uploaded before the focused
hub_service run overwrites `target/nextest/ci/junit.xml`.

On Linux x86_64 alone:

- `cargo fmt --check`
- a process signal appears only in the guarded helpers (`cargo xtask signal-sites`); the check scans Rust tokens, so comments never count, and its allowlist is a trust list: the files it names may send signals, every other file may not
- a child process is started only through `support::spawn::spawn` (`cargo xtask spawn-sites`), which holds one process-wide lock across `Command::spawn`: on macOS a pipe is made and marked close-on-exec in two steps, so a second start in between can inherit a first start's exec-status pipe and keep the first from returning. The check scans the Rust tokens of production code under `crates/`, leaving out test code, `fakes` and `fakes-contract`: it reports `.spawn()` with no argument, and `.output()` or `.status()` in a file that names both `process` and `Command`, or `git::command`. It cannot see `.output()` or `.status()` in a file that names neither, and its allowlist holds the files whose `.status()` is not a process's
- a pipe, a socket pair and a terminal are opened only through `support::spawn` (`pipe`, `socket_pair` and `openpt`; the same `cargo xtask spawn-sites`), which creates each one and marks it close-on-exec under that lock and runs nothing else under it: on macOS a child started between the two steps inherits it, and a finished program's output then stays open until that child exits. The check reports, in the same production code, `io::pipe` and a Unix socket's `pair` wherever they are named, and a call to `pipe`, `pipe_with`, `openpt`, `posix_openpt`, `openpty`, `forkpty` or `socketpair` that is not a method, a type's function or `support::spawn`'s. It cannot see a creating function imported under its bare name and passed by value
- known exceptions, the libraries in the production build that start programs themselves, outside the lock: `crossterm` runs `tput cols` and `tput lines` when it cannot read the terminal size from the kernel. Lua's `io.popen` and `os.execute` are compiled in, but no Lua state loads `io` or `os`
- no test file holds a wait bound of 1 s up to `fakes::MUST_SUCCEED_WITHIN`, in a `const`, a `Deadline::after` or `.within`, a wait call such as `await_requests`, a `.min` cap or a socket timeout setter (`cargo xtask must-succeed`, `docs/testing.md`, "Waits and timeouts"); the check scans Rust tokens, so comments never count, and its allow-list names only each kept bound (a poll slice, a fake-clock grace or step, a bound the code under test reads, a "nothing arrives" check); it reports each site by file path, then line
- a raised `WAITS`, `BUDGET` or `CLEANUP` bound, and a `Deadline::after` in a test that is 60 s or more or that the check cannot read, fail (`cargo xtask budget-bounds --base "$base"`, `xtask/src/budget_bounds.rs`); only lines changed against the merge base are scanned, as Rust tokens, so comments never count and unchanged lines never fail. A bound the check cannot read — a shared name outside its known list, or a computed `Duration` — fails closed: the long names (`WAITS`, `BUDGET`, `CLEANUP`, `MAX`) fail while the short ones (`WAIT`, `DEADLINE`, `MUST_SUCCEED_WITHIN`, `WHOLE_SUBSYSTEM_WITHIN`, `ZERO`) pass unruled, and anything else fails as not shown below 60 s; the check reports `Deadline::after({spelling}) is 60 s or more`, or `Deadline::after({spelling}) (readable: WAIT, DEADLINE, MUST_SUCCEED_WITHIN, WHOLE_SUBSYSTEM_WITHIN, Duration::ZERO) is not shown below 60 s`. A site is cleared by `// ruling: #N` on the source line holding the `after` ident, as in `crates/main/tests/support/mod.rs` (`Deadline::after(fakes::MUST_SUCCEED_WITHIN * 2) // ruling: #4075`); the doubled bound is the relation (`docs/testing.md`, "Waits and timeouts") asks for
- `narrating-comments --base "$base"` (`xtask/src/narrating_comments.rs`); checks added comment lines in Rust, shell, Python, TOML and YAML sources, plus files under `scripts/`, using the stateless line rules in [`docs/code-quality/lints.md`](code-quality/lints.md)
- every file a crate compiles in, Markdown anywhere or any file outside
  the crate, is derived from the sources, every include argument is a
  string literal, and no crate reads a repository file at run time but a
  package reader reading a first-party package ("Selection")
- no crate but `picture` and `main` has `image` or `fast_image_resize` in its
  normal dependency tree (`cargo xtask image-isolation`), so the session
  process links no image code
- no crate but `tui` and `main` has `ratatui` or `crossterm` in its normal
  dependency tree (`cargo xtask tui-isolation`), so no other crate depends on
  a crate admitted only for the terminal
- every direct normal dependency between workspace crates is granted by the
  quoted allow-list in `docs/architecture.md`, "The call rules"
  (`cargo xtask crate-edges`)
- no crate enables serde_json's `preserve_order` feature in any crate linked into a workspace binary or test, over every target and feature; build-dependency edges are excluded (`cargo xtask
  preserve-order`), so prompt bytes stay cacheable (`docs/prompt-cache.md`)
- string-typed closed-set sites stay capped per production file under `crates/` (`cargo xtask census-ratchet`): a file whose count rises above its inline maximum in `scripts/check` fails, a file missing from the list holds none, and lowering a count never fails; `cargo xtask census-ratchet --print` prints the current per-file counts
- `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings` in
  `research/tui-prototype`, when the diff touches it. The prototype is not a
  workspace member, so the checks above never reach it; it has its own
  `clippy.toml`, which drops the clock bans because the prototype reads the
  wall clock. A diff that touches `research/tui-prototype/` selects `lint`,
  whether or not it touches anything else; any other `research/` path alone
  selects the docs job alone
- `shellcheck --shell=sh` on `scripts/install.sh` and its test stubs, using the pinned 0.11.0 release downloaded by CI and verified with SHA-256
- `shellcheck --shell=bash` on every other `scripts/` shell file, using the pinned 0.11.0 release downloaded by CI and verified with SHA-256: a file at
  any depth under `scripts/`, other than `scripts/install.sh`, whose first line
  is a shebang naming `bash`, directly or through `env` with its options and
  assignments, plus every `scripts/lib/*.sh`. `cargo xtask shellcheck-files`
  lists them from the tree when the check runs, so a new bash script is
  checked with nothing added here or to `scripts/check`, and the command
  fails when it finds none
- actionlint over every file in `.github/workflows/`, when the diff changes
  one. A workflow change runs the whole selection ("Selection"), so the job is
  always selected. No `taiki-e/install-action` tool installs actionlint, so the
  step downloads the pinned release, v1.7.12, and checks its SHA-256. It also runs
  shellcheck on each `run:` script. Any finding fails the job. Locally it is
  optional: `brew install actionlint`, then `actionlint` from the repository
  root.
- cargo-deny's licence, source and ban checks
- the built-in tool definitions within their byte budget, with each
  definition's size printed
- mutation testing: `cargo-mutants --in-diff` on the listed files ("The listed
  files"), split across runners. It runs
  on a ready pull request and on a draft pull request whose head branch starts
  with `yard/` or that carries the label `mutants`, never on a push to `main`;
  another unlabelled draft skips it, and adding the label starts a run. A ready
  run whose pull request number and head sha
  match an earlier completed run on the same head, and whose every mutants
  shard in that run names the current merge parent in its job name and
  succeeded with the same shard count, reuses the pass instead of starting
  shards; `cargo xtask plan` decides, with the existing reuse matcher, from the current run's pull request number, head, base, and mutant count, and prints the result. Any lookup failure, head or
  pull request mismatch, a shard naming a different base, partial, cancelled,
  or failed shards, count mismatch, or self-match starts the shards. A reused
  run still lists the diff's mutants in the selection
  summary, and the draft rule above is unchanged. Shards start when the Linux
  x86_64 test job (`test_linux`) passes. They also start when every head test
  failure is confirmed to fail at base. In that case, every shard's nextest
  run excludes those exact test ids. A newly broken or unclassified head
  failure keeps the shards skipped and fails `CI`; a selected shard that skips
  also fails `CI`. The arm64 and macOS legs, the `test` job, run in parallel
  and still gate `CI`. Each shard runs `cargo mutants --in-place
  --baseline=skip --timeout 120`; `test_linux` already ran the head tests, and
  the base-red filter above leaves only tests that pass on the head.
  A systemd user scope caps the run at 12 GiB, leaving 4 GiB of the
  runner's 16 GiB for the host. `OOMPolicy=kill` kills the whole scope on an
  out-of-memory event, so the shard fails instead of counting a killed test as
  a caught mutant. If the run exits non-zero, the step prints the mutant in the
  newest scenario log under `mutants.out/log/`. Each shard prints its mutant
  list before the run and uploads `mutants.out` as a shard-named artifact, even
  if the run fails.
  Selection lists the diff's mutants in the listed files
  (`cargo mutants --in-diff --file --list`) to its
  job summary on every code pull request event, draft or not, whether or not
  shards will run. A run that selects no tests runs no mutants. The selection
  counts those mutants and plans one shard per 15 of them, rounded up, at
  most 16; Selection also lists every planned round-robin shard and compares
  their sorted concatenation with the full list, including duplicates, failing
  if they differ. A diff with no mutants, such as one that touches no listed file,
  starts none. Recent runs (#1461, #1395)
  tested a mutant in 13 to 27 seconds on a runner and the unmutated baseline
  took 1 to 3.5 minutes, so 15 mutants keep a shard near 10 minutes; a
  `crates/main` mutant takes 50 to 74 seconds. Shards split the list
  round-robin, so every shard holds the same mix of crates and
  the count alone sets its size. At most 8 shards of one pull request run at
  once, leaving 32 of the account's 40 job slots for other work. A pull request
  with 9 to 16 shards runs in two waves: ignoring queueing, the added delay is
  the time until a first-wave shard finishes (about one shard duration if they
  finish together), instead of all shards starting at once. Past 240 mutants
  the cap makes shards larger, and their time limit grows with them ("Job time
  limits"). The mutation step sets `CARGO_PROFILE_DEV_DEBUG=0` to reduce
  repeated builds and linking while retaining dev-profile debug assertions and
  the same tests. This differs from the shared build cache's debug information,
  so the first build may rebuild cached artifacts. The 15-minute target is not
  yet measured with this setting.
  Mutants run under nextest's `mutants` profile (`.cargo/mutants.toml`),
  which stops every running test at the first failure. A mutant that makes
  one test hang until its deadline is then caught by a faster test, not
  reported as a timeout.

  A separate workflow runs daily at 04:00 UTC against the scheduled commit,
  generating mutants across every workspace package. It runs one full-workspace
  nextest baseline under the `ci` profile, with the same retry as the test job
  (a failed binary-level test retries once), then a list job plans the new
  code's shards ("New code first", below), counts the workspace mutants and
  picks one rotation day's 16 shards. Once the baseline passes, the new code's
  shards run, then the rotation's.

  **New code first.** The list job finds the last scheduled run whose new-code
  shards all finished, from the `mutants-new-code-state` artifact that run
  saved, and takes the diff from the commit it covered to tonight's commit.
  The lookup needs `actions: read`, which only the list job holds. The edits in
  that diff (`cargo mutants --in-diff`) run in shards of at most about 160, at
  most 8 a night (1,280 edits), before the rotation. Edits past the cap are not
  dropped: the state keeps the same two commits, and the following nights run
  the next shards of that range, at its own head commit, until none are left;
  only then does a night take newer merges. A night on which a new-code shard
  fails saves no state, so the next starts from the same place. A night whose
  lookup of the last finished run failed saves no state either: the state from
  that run stays, so the next night goes on from where it stopped. With no saved
  state, the first run starts from the commit before the one that added
  `xtask/mutants-paths.txt`. If the lookup fails, or the history lacks what it
  needs, the run takes the last 48 hours of merges and its summary says so.
  The list job's summary says how many edits are left. A later job's summary
  gives, per package, the edits tried, caught, missed, timed out and unviable,
  with each missed edit's file and line. Missed edits in ordinary code are
  reported only, never filed as tickets.

  At most
  6 shards run at once, the rotation starting after the new code's, so the sweep holds at most 6 of the account's 40 Linux
  machines and pull request jobs get theirs. At 16, the 26 December sweep held
  16 machines, and Fiber's total peak that day was 30 (19 without the sweep),
  so pull requests waited up to 15 minutes. The 16 shards of
  that run took 38.4 machine hours: about 6.5 hours at 6 at once, against about
  3 at 16. A concurrency group prevents scheduled runs from
  overlapping. The rotation covers the whole list over `days = max(1,
  ceil(count / 2560))` days, so each day runs 16 shards of at most about 160
  mutants:
  the day is the days since 1970-01-01 modulo the rotation length, and its
  shards are `--shard k/T` with round-robin sharding for the 16 values of `k`
  starting at 16 times the day, where `T` is 16 times the rotation length. Each
  shard's artifact name and job summary carry its `k`, `T` and rotation day.
  The size rests on about 54 seconds a mutant: in the runs of 19 to 24 December
  2026, shards of about 283 mutants had a median mutation step of 255 minutes,
  and the slowest were cut off at the 300-minute step limit. At 49,733
  workspace mutants the rotation is 20 days of 155-mutant shards, which puts
  the median shard near 140 minutes.
  Both baseline and shard jobs install zsh and fish for the completion tests.
  Each shard always uploads `mutants.out`, including survivors and logs. A
  shard that finishes with only missed and timed-out mutants is green: its job
  summary lists each missed and each timed-out mutant's file and line in a
  listed file, and counts the rest per package. A mutant
  times out when its test run passes the 120-second `--timeout`, either because
  it loops or because no test catches it before a slow suite runs that long.
  Any other failure, such as a failed preflight test or an out-of-memory kill,
  is red. Survivors in listed files are filed after
  each full rotation as per-crate "kill or exempt" tickets; elsewhere the
  per-package counts are the whole report. The
  initial job limit is a generous 360 minutes because scheduled cold-run history
  is not available; each mutation step has a 300-minute limit. This report gates
  no pull request or merge.
- for a pull request where any issue its body resolves is labelled
  `bug`, the tests its first commit, the red commit, adds or changes run
  at the red commit on Linux x86_64, and also on macOS arm64 when an added or
  removed line contains `target_os`, a changed `.rs` file present at head has
  `worktree` in its path, or the pull request carries the label `macos-proof`.
  Each leg that runs must build the red commit. The check passes only when at
  least one test fails on at least one of them; a test may pass or have no
  match on the other. Without the macOS leg the Linux leg alone decides, so a
  bug whose test fails only on macOS fails the check until the label is added,
  which starts a run. Every test the pull request adds or changes must pass at
  its head on Linux x86_64, and on macOS arm64 too: before merge when the pull
  request runs the macOS leg of `test`, otherwise on the backstop.
  The red-test legs report nextest's status class, or `script-failed`
  when a red-commit script self-test fails before nextest. A passing self-test
  falls through to nextest, whose status remains authoritative. Added or
  changed JSON cases under `providers/*/tests/` and `extensions/*/tests/`
  run in their packages with `fiber` built from the red tree, isolated from
  untouched cases. A refused case, failed package install or provider data check
  that prevents cases from running is not proof. Each case step has a 60-second
  deadline; a case child or isolated package run that exceeds it counts as a
  failure. Case results use the same numeric statuses as
  nextest: 100 for a failing changed case, 0 for passing cases, 4 when none
  ran, and 101 for a build failure. A build failure wins over a test failure.
  The `bug_red`
  collector job is in the verdict's `needs`, so the proof gates the
  merge through the `CI` check; `CI` stays the only required check
  (`docs/workflow.md`, "The pull request"). A pull request whose every
  changed file is a docs file, as "Selection" defines it, passes the check
  with a message saying so: the doc was wrong and the code was right, so no
  test can show the bug. Test files in a target whose `Cargo.toml` declares
  `test = false` (today `main_journeys`) are left out of the plan, because
  only an explicit `--test <name>` runs them. A pull request whose red
  commit's only test files are such files passes the check, with a message
  saying its only touched tests are journey tests, which pull-request CI
  does not run until #3899 step 6; the legs agree on that result or the
  check fails. A red commit that also holds another test file runs that
  file and needs it to fail, and any other empty plan fails. Each leg
  plans only the touched tests its platform compiles, and names the ones
  it drops. A plan empty on both legs after that drop fails. When the
  journey target joins pull-request CI (#3899, step 6), the plans emit
  `--test <name>` for it instead. The label is read when the run's selection job
  runs, so a relabel takes effect at the next push or a whole-run rerun;
  rerunning only the failed job keeps the old reading.
- each profiling feature built once, without running it:
  `cargo check -p main --bins --tests --features alloc-stats` and
  `cargo check -p main --bins --tests --features dhat-heap`, so neither
  stops compiling unnoticed. The job's `timeout-minutes` is 12 to leave
  room for the two uncached checks alongside `scripts/check`. The backstop
  on `main` runs the tests that exist only under those features, on Linux
  x86_64, Linux arm64 and macOS arm64: the `diag` unit tests
  (`cargo nextest run -p diag --lib --features alloc-stats`) and one exact
  test each inside the `integration` binary
  (`test(=timings::alloc_stats::a_debug_tool_run_line_carries_alloc_fields)` under
  `alloc-stats`,
  `test(=timings::dhat_heap::ask_writes_dhat_heap_json_at_exit)` under `dhat-heap`),
  never the whole suite under either feature.

No pull request runs `release`. The backstop measures the release build on
every push ("The backstop on `main`").

One more Linux x86_64 job builds the release profile for the target that
ships, `x86_64-unknown-linux-musl` (`docs/releasing.md`), at the pushed
commit (`scripts/release-size`). On each head it builds, the script runs
`cargo xtask release-switch` on the stripped `fiber` and `fiber-keeper` to
refuse a debug clock control in either artifact, before writing the cache.
It checks the stripped `fiber` binary is under 30 MiB (31,457,280 bytes) and the `fiber-keeper` binary is under 3,622,720 bytes, then
runs the benchmarks that judge each push, every row at 5 runs including the
10-busy-turns workload (`docs/performance.md`). A breach
fails the backstop run instead of stopping a merge. A
commit that does not build fails the job the same way.

The release profile sets `lto = "fat"` and `codegen-units = 1`, which
shrinks the binary and lengthens the release build. Fiber's own crates, except
`tui` and `picture`, build at `opt-level = "s"`: they are the largest share of
the binaries' code, and drawing and image resizing, which stay at the default
`opt-level = 3`, are the paths where the smaller code costs measurable time.
Third-party crates stay at 3 (#2042).

Nothing in CI writes a snapshot, calls a live provider or reaches the public
network (`docs/testing.md`).

## The docs check

`scripts/check-docs` checks `docs/`, `GLOSSARY.md`, `AGENTS.md` and
`README.md`, offline, and the CI gate wiring below. It fails when:

- a relative Markdown link, or its `#anchor`, does not resolve
- a section citation, such as `` (`docs/workflow.md`, "The gate") ``, names a
  heading the file does not have, including a citation broken across lines
- a citation in code under `crates/`, `xtask/` or `scripts/` gives a line number (`docs/<file>.md:<n>`, `docs/<file>.md line <n>`) instead of the file and a quoted heading, or quotes a heading its file lacks, or names the doc path without backticks, and `xtask/doc-citations.allow` does not list it
- a backticked path under `docs/`, `crates/`, `scripts/`, `research/` or
  `.github/` does not exist. A path with a placeholder in it, such as
  `docs/<area>.md`, is not checked.
- a job in `.github/workflows/ci.yml` other than the verdict job and the
  report jobs is missing from the verdict job's `needs`, or the report
  jobs named in "The merge gate" differ from the check's own list
  (`cargo xtask ci-needs`)
- a `pub(crate)` or `pub(super)` function, const or static no other file
  of its crate names (`cargo xtask visibility`)

`xtask/doc-citations.allow` lists, per file, each such citation still allowed and how many times. A citation beyond its count fails, and so does an entry whose citation the code no longer holds. The PR that adds a rule seeds the list with the citations already in the code, and after that the list only shrinks. `cargo xtask doc-citations --print` prints it. The check reads every text file under those three directories except the allow table itself, whose own entries would otherwise read as citations.

It runs in the selection job on every pull request, not only docs-only
ones, because the change that breaks a citation is usually a code change
that renames or deletes what a doc points at. External URLs are not checked: nothing in CI reaches the
public network.

The same job, on every pull request and every push to `main`, checks that
the `unsafe` table in `docs/code-quality.md` matches the code
(`cargo xtask unsafe-table`) and that every crate from outside the workspace
that a `Cargo.toml` names is listed in `docs/dependencies.md`
(`cargo xtask dependency-list`), and checks that every workspace dependency
edge is allowed by the quotes in `docs/architecture.md`, "The call rules"
(`cargo xtask crate-edges`). Each compares a doc with the source, so a change
to either side can break it, and a docs-only diff, which runs no other job,
would otherwise skip it.

## Advisories

cargo-deny's advisory check blocks a pull request that changes `Cargo.lock`,
and blocks a release. It also runs daily on `main` and opens an issue, or
comments on the open one, when an advisory applies. A pull request that does
not change `Cargo.lock` is not failed by an advisory published after it was
opened.

## The break-glass audit

A break-glass merge (`docs/workflow.md`, "Break-glass merge") lands without a
green `CI`. The `break-glass audit` job in `scheduled.yml` is the detection
half: it finds merges to `main` that did so and checks that each one declared
it. It runs daily at 06:53Z and on `workflow_dispatch`.

The job fetches with `gh api` and hands the responses to
`cargo xtask break-glass-audit`, which makes every decision. It audits each
commit on `main` from the last 48 hours. The window is twice the cadence, so
one skipped or failed run leaves no gap; the overlap lists a merge twice,
which is harmless. Each commit maps to the merged pull request that carries
it, and that pull request's head must have a completed `CI` check run with
conclusion `success`. Only the exact name `CI` counts: a `CI (draft)` run does
not. When a head has several `CI` runs, the newest decides.

A merge with no green `CI` is listed on one line:
`merge <sha> head <sha> PR #<n> ticket <#n|-> <declared|undeclared>`. The
pull request body decides which: it declares break-glass only when it starts
with exactly `Break-glass:`, and the ticket is the first `#<number>` in it.
The job fails on an undeclared merge, and on a direct push to `main`, which
has no pull request and prints as `PR none`. A declared merge is listed and
passes. The last line counts what the run read:
`audited <n> merges, <k> without green CI, <u> undeclared`.

A result the job cannot read fails it: a `gh` error, a response that is not
JSON or lacks an expected field, or a check-run list shorter than its
`total_count`. A green run therefore means every merge in the window was read.
The declaration is the pull request body as it is at audit time and is
self-attested.

The job reads with the workflow token, `contents`, `pull-requests` and
`checks` at `read`, and uses no secret. It never reads the `main` ruleset, so
the owner's `bypass_actors` check after each break-glass merge
(`docs/workflow.md`, "Break-glass merge") is the other control, and nothing in
CI covers it. A red audit pauses no merges and is not part of any release
gate.

## The backstop on `main`

Each push to `main` queues a backstop run. It runs the lint, test_linux, test,
and release jobs the selection chooses from the diff since the last `main`
commit whose backstop passed. The stress job instead reads the diff from the
push's first parent. The tests run on all three platforms, and it compiles
the whole workspace. That is the parent
commit unless a run was cancelled or failed. A conflict between two merged
pull requests shows in a crate that depends on what the later one changed,
and the selection includes that crate. The release job runs on every push
and stores that commit's stripped binary pair in the build cache and its
benchmark results, the full suite at 5 runs, including the 10-busy-turns workload, as the `benchmarks-<sha>`
artifact, both for a later pull request's base. A push runs every gating row, as does the release workflow: neither passes `--skip-rows`. The results file records the stripped `fiber` binary's size in bytes; the
release-size log reports each executable's size. A size history is one
artifact per commit.

All pushes to `main` share a concurrency group (`ci-main`), which never
cancels a running run, so a running backstop finishes and lets `main` record
a pass during a stream of merges. Backstop pushes coalesce: a newer push
replaces a waiting backstop. The newest backstop's
selection covers every commit it replaced because it diffs from the last
passing commit. A replaced commit stores no release binary pair until that next
backstop runs; a pull request based on it compares against the nearest ancestor
that has one ("On every pull request that changes code"). When `main` is quiet,
that next backstop does not run until the next push, so a replaced commit has
no backstop result or stored release binary until then.

The backstop runs no mutants. Each pull request already tests its own diff's
listed files ("On every pull request that changes code"), and a second run on `main` would
repeat that cost.

When a backstop job such as lint, a test job, `stress` or `release` fails, the
run concludes `failure`, which is a red `main` bug (`docs/workflow.md`). It
never blocks a merge.

The backstop is the only run that saves the build cache. Pull requests
restore it and never write it, so branches do not fill the repository's
10 GB cache. Pull requests, the release gates and the scheduled mutants run also save the separately keyed Part 1 executable
cache on a miss, for the cross-version stop test; this cache is independent
of the build cache. When the backstop saves a new generation of the build cache, a final job
(`scripts/cache-prune`, the only one with `actions: write`) deletes the older
ones, and it keeps a stored release binary pair only for a commit among the 10
nearest first-parent commits of `main`'s head or of an open pull request's
base, the commits the 9-ancestor lookup can reach. A failed delete warns and
never fails the backstop; the job is not in `ci`'s needs.
The test job saves its cache once the workspace build succeeded,
even when a later check fails, and saves nothing when the build fails.
Dev and test builds carry line tables only (`Cargo.toml`, `[profile.dev]`),
which keeps the cache small and the link fast; a backtrace still names file
and line. rust-cache's key leaves out `[profile]`, so a profile change also
changes the `shared-key:` the build cache steps carry (`ci-opt-deps`; a
`key:` input is ignored beside it), or the old builds restore as an exact
match and every build recompiles the dependencies.

## The journey suite

After the backstop passes on `main`, and in the nightly before it publishes,
the journey suite drives that commit's `fiber` binary and its colocated
`fiber-keeper` through the paths a
person walks (`docs/testing.md`, "Journeys"). A failure opens an issue, or
comments on the open one. The selector considers at most 20 prior runs, newest first. After two or more consecutive failures of the same
journey, the comment appends `Streak: <n> consecutive failures since
<first-sha>.`, counting this run and using the full SHA of the first failing
commit; incomplete history keeps the plain sighting. It never blocks a merge,
and it is not part of the gate. In the nightly, a failure stops the publish
and reports. The nightly's report also runs when the run failed, such
as on a failed install smoke after the publish (`docs/ci.md`, "The nightly
install smoke"), so that failure does not hide the night's journey issues.

## Toolchain

`rust-toolchain.toml` pins the exact Rust version, 1.101.0. Local builds and
CI read the same file, and it is the only version Fiber supports
(`docs/dependencies.md`, "Toolchain").

A weekly scheduled job opens a pull request that bumps the pin when a newer
stable release exists. That pull request passes CI like any other. A lint
renamed in the new release fails it, because `unknown_lints` is denied
(`docs/code-quality.md`).

## The model catalog

On `main`, `.github/workflows/models-catalog.yml` runs `cargo xtask models-dev`
at 03:00 UTC daily. Start it manually with
`gh workflow run models-catalog.yml --ref main`. It opens a pull request when
the generated files differ from `main` (`docs/model-routing.md`, "What a
provider extension declares"). The workflow fetches models.dev's public
catalog with no credential, and opens the pull request with the toolchain bump
token so that CI runs ("Toolchain"). When an open
pull request from an earlier run exists, the workflow updates its branch
instead of opening a second one. On each changed run, it resets the
bot-managed `models-catalog` branch from `main` and overwrites it, so nobody
should push to it by hand. When generated files match `main`, the workflow
closes any stale pull request with
a comment naming the run and deletes the branch. On failure, it files or
comments on a `Model catalog update failed` issue with the run and the failed
step's output tail.

## Releases

`.github/workflows/release.yml` runs on every push to `main`. It also builds
a nightly pre-release on a daily schedule or a manual dispatch from `main`,
but only when `main` changed since the last nightly: its skip-when-unchanged
preflight computes the next nightly version, skips when that version's tag
already exists (a scheduled nightly after a manual one the same day), and
every later nightly job runs only when it publishes, reusing the same gate. A
nightly build first sets the `main` package's version in
`crates/main/Cargo.toml` and `Cargo.lock` together, so the binary it builds
reports that version. Stable preflight reads the release version and full selected commit SHA from the
release merge. It selects a release only when the version is stable and its
`v<version>` tag is absent at origin; it does not require a version change
from the push's parent. An existing tag lets preflight succeed and skips every
later stable job.

Stable preflight stops before acquiring files if the selected SHA is not a
full 40-character commit ID, is absent from the checkout, or is not an ancestor
of the release merge. The selected commit's `.github/workflows/` tree must also
match the release merge's tree, so the release API can publish without wider
workflow permissions. Do not merge between choosing that commit and publishing;
a workflow change makes the candidate ineligible.

The version identifies its newest candidate: the highest build number among
origin's `candidate-<version>` and `candidate-<version>-rc.<n>` tags and the
published releases of those names, never a nightly. Its tag must point at the
selected commit (annotated tags are peeled), and its Release must be a
published pre-release. A commit that an older candidate of the version points
at refuses with a message naming both candidates. Every later check, its smoke
included, reads that one tag's page and run.
The page must link one publishing attempt of a `release.yml` dispatch from
`main` in this repository, with a successful `Candidate publish` job. The latest
attempt of that same run must have exactly one completed, successful
`Candidate install smoke`, with a readable start time. A smoke-only rerun is
accepted; digests still come from that publishing run. Failed, cancelled,
skipped or running smoke, missing or ambiguous evidence, and unreadable replies
after bounded retries refuse with a named reason. API reads try the workflow
token first, then the public API; publish needs no new actions permission.

Preflight paginates stable releases and refuses a published non-draft stable
release equal to or higher than the selected version, compared numerically.
Unreadable or malformed listings refuse too. Drafts and pre-releases do not
count. The existing-tag no-op above applies only to initial preflight: once
promotion is selected, a new stable tag or equal/higher release refuses rather
than succeeding without publication. A published Release already named
`v<version>` also refuses even when its tag is missing or it is a pre-release;
an unreadable collision lookup refuses too.

The selected commit's `CHANGELOG.md` must hold a non-empty section headed
exactly `## <version>` (the form `/release-notes` reads; brackets fail).
Preflight reads it locally before release evidence. The section reaches `main`
in its own pull request before the candidate is chosen (`docs/releasing.md`,
"Cutting a release"). The binaries report those source notes; publication uses
the release merge's section. A failed tag listing, noncanonical or pre-release
version, version decrease, or missing merge section also refuses.

`candidate-files` acquires that candidate's files and the independent SHA-256
manifest retained by its publishing run. It requires one unexpired artifact
named for the full candidate tag on that exact run, downloads its validated ID, and
accepts only a zip containing the regular file `SHA256SUMS`. The artifact is
retained for 90 days. Missing, deleted, expired, ambiguous or unreadable evidence
refuses and says to build a later candidate. Every upload must match the manifest:
exactly the installer, five archives and five sidecars, with no missing, extra,
changed, unsafe or nonregular entry. Sidecars on the release page are not the
authority; replacing an archive and its sidecar together still refuses. Evidence
and provenance stay outside the asset directory in the current run's handoff.
Only this new job adds `contents: read` and `actions: read`; stable `publish`
keeps only `contents: write`.

No stable job compiles or signs Fiber. The candidate build, assets and gate
already perform the locked three-target build, Linux static-PIE/start checks,
notices, full unselected suite against the unpacked binaries, pinned older
binary checks, and fresh-home archive install. macOS signing/notarisation
finishes before the candidate's retained digests are recorded. Binary-level
cases use the unpacked `fiber` and matching `fiber-keeper`, except keeper
cases shortening the post-crash bound and moved-clock cases: those need
debug-only controls (`docs/tools.md`, "The keeper", and
`docs/testing/fakes.md`, "Fakes") and use the gate's debug build. The suite
checks that neither shipped binary contains the debug clock control and
that both debug binaries do contain it. A line-by-line
comparison found no stable-only check to lose. Stable still:

- checks fresh cargo-deny advisories in the selected commit's tree, with that
  tree's `deny.toml` and lockfile stamped to the candidate's final version
- gates the Linux x86_64 budget benchmarks on the unchanged candidate archive
- reports Linux arm64 and macOS arm64 measurements without gating; macOS uses
  the signed candidate archive, and benchmark names and `release-lower`
  provenance still use the selected commit (`docs/performance.md`)

`release-pack publish-release --candidate` wraps the shared draft, upload and
publish code with promotion checks. It repeats qualification, order, retained
artifact expiry and file verification before creating the draft and immediately
before publishing it. The late check redownloads the candidate files against
the handed-off retained manifest, detecting replacement during benchmarks. It
uploads only the verified filenames, unchanged, targets the candidate's commit
and publishes `v<version>` last with the merge's changelog section as notes.
The candidate page and tag stay. A refusal or upload failure cleans only this
invocation's identified draft, never a published release or another draft.
The API checks are immediate but cannot atomically lock remote changes; the
first real candidate and stable release remain the final production proof.
A nightly's install smoke ("The nightly install smoke") runs after publication
and leaves the published nightly in place on failure.

After a stable release, the release workflow writes a patch that lowers the
ceilings of `measured` rows as `docs/performance.md`, "When a budget is exceeded",
states, and lists the changes in its job
summary. A pull request applies that patch. If the report is missing, it logs
the absence and changes no ceilings. Nightly releases do not lower budgets.

A rehearsal dispatch (`gh workflow run release.yml --ref main -f rehearse=true`)
runs only the `rehearsal` job: every nightly and stable job skips. It proves
the draft, upload and publish wiring under the real publish working directory
and environment, against a throwaway pre-release version it deletes, with its
tag, in an always-run cleanup step. It publishes through the command the stable
publish job runs, `release-pack publish-release`, which takes its target from
`RELEASE_COMMIT`; the cleanup fails if the published Release targets another
commit. It does not prove the archives, which
carry stand-in bytes while the release gate proves the real ones.

The rehearsal resolves its target separately from stable preflight. It
compares `.github/workflows/` at `github.sha` and its first parent. When the
trees match, it targets the first parent and proves a release of a commit
behind `main`. When they differ, it targets `github.sha` and says in the
summary that a target behind `main` was not proven. The draft target, notes
range and cleanup all use the one resolved SHA. Cleanup fails if that SHA was
not resolved. The rehearsal shares draft/upload/publish mechanics; its stand-in
assets do not prove candidate qualification, retained-digest authentication,
production signing or the first real promotion.

Only `main` can run a rehearsal: the `release` environment deploys only from
`main`.

### Candidate runs

A dispatch with `candidate_commit` and `candidate_version` builds a release
candidate (`docs/releasing.md`, "Release candidates") and no nightly or stable
job runs. Adding `candidate_build=<n>`, 2 or higher, builds a later candidate of
that version. Any one of the three inputs selects the candidate path, so an
incomplete dispatch refuses instead of starting a nightly.
`candidate-preflight` validates the final version and build number, and refuses
reused or out-of-order ones before building (`docs/releasing.md`, "Release candidates").
`candidate-build`, `candidate-assets` and `candidate-gate` check out the chosen
commit, stamp the final version and run what the nightly's build, assets
and release gate run. `macos-sign` signs after the gate. `Candidate publish`
creates the draft pre-release under the full candidate tag
(`candidate-<version>`, or `candidate-<version>-rc.<n>`) and uploads the
files. Before publishing, it saves SHA-256 digests of every uploaded file in a
workflow artifact named for the candidate tag, retained for 90 days. Only
publish holds `contents: write`. A failed or cancelled publish deletes only
the draft whose page links that run attempt.

`Candidate install smoke` then installs the published candidate with
`scripts/install-candidate` in the nightly smoke's clean container and runs the
nightly smoke's four checks ("The nightly install smoke"), after one that
`fiber --version` names the candidate version and the commit's first seven
characters. Its last step writes the full candidate tag, its commit and the result
to the run summary, whatever the outcome. A failure fails the run and leaves
the pre-release published.

`candidate-hooks-version` runs `cargo xtask newest-stable` against origin's
tags before the smoke. The extension check expects `hooks` at that stable
version, because the candidate has no `v<version>` tag yet; every other row
must stay at the candidate's final version. A failed lookup fails the run and
skips the smoke. If a stable release arrives between lookup and smoke, rerun
the lookup and smoke jobs.

A candidate runs no journey suite, update check, benchmarks or site deploy,
and files no issue: a candidate failure is not a red nightly.

Candidate runs have their own concurrency group (`release-candidate`), with
`cancel-in-progress: false` and `queue: max`, so they run one at a time and may
overlap a nightly.

A nightly runs in its own concurrency group (`release-nightly`) and no
longer shares the backstop pushes' group (`ci-main`). A nightly may overlap
a backstop run, waiting for a macOS slot like pull-request jobs do. The
nightly group uses `queue: max`: up to 100 pending runs, and a full queue
cancels further arrivals. A rehearsal dispatch (`-f rehearse=true`)
keeps its own group and never blocks a nightly. Stable push releases (the
`release-push` group) still overlap nightlies.

### The nightly update check

The `nightly-update-check` job in `.github/workflows/release.yml` proves the
nightly a person on the previous nightly installs: it carries the same publish
gate as the nightly build, installs the previous nightly into a fresh home,
updates to the new nightly, and fails the run on the update's own failure.
A job-local fixture serves the nightly release list and tag commit; release
assets still redirect to their published GitHub URLs. This keeps the
check off the shared GitHub API quota instead of waiting and retrying after a
rate limit.
The previous nightly comes from the job's own tags: the just-published version
picks its predecessor through `cargo xtask nightly-pair`, and an empty listing
fails the lookup instead of reading as a skip. Fewer than two nightlies fail
the same way: the first nightly has no predecessor to install. The deciding
logic lives in `xtask`, tested like any other code (`docs/testing.md`,
"Levels"): the strict nightly-tag predicate the pair lookup and the fixture
prune share, and the deterministic probe, which re-runs the update against a
nightly-only origin fixture holding only the two captured tags. Unlike the
journey suite (`docs/ci.md`, "The journey suite"), a failure files a
`Nightly update check failed` issue and fails the job. After the merge, the
owner runs the workflow once from `main`
(`gh workflow run release.yml -R aakshintala/fiber --ref main`); a branch
cannot dispatch it.

### The nightly install smoke

The `nightly-install-smoke` job in `.github/workflows/release.yml` proves that
what a nightly published installs and works for a person with nothing set up.
Candidates reuse its checks with a stable `hooks` expectation ("Candidate runs").
It runs only after a nightly publishes, under the same publish gate as the
update check, on Linux x86_64; macOS can follow. The job runs in a clean
`ubuntu:24.04` container, and its install step fails when `$HOME/.fiber`
exists or `/dev/tty` opens, so "no Fiber home and no terminal" is checked, not
assumed. It checks out the nightly's own commit, with no credential, and
installs with that nightly's published `install.sh`:

```
curl -fsSL <this nightly's install.sh> | sh -s -- --channel nightly --no-path -- --model scripted/<fixture> --reviewer-model scripted/<fixture> --no-hub
```

The fixture is `scripts/nightly-install-smoke.json`, a scripted provider
(`docs/model-routing.md`, "The scripted provider") whose one call is a shell
command. The install and doctor steps set `DATABRICKS_TOKEN` to a dummy and
no step passes `--provider`: a provider login reads its key from the
installer's input, which under `curl | sh` is the exhausted script pipe, so
the environment variable is the only headless sign-in. Databricks ships no
reviewer model, which lets the doctor step find the reviewer finding if the
flag stops writing the setting. The dummy reaches no other step, so a stray
provider call has no token.

Each check is one step that runs `scripts/nightly-install-smoke <check>
<version>`; every `fiber` call in it runs in an empty directory with its input
from `/dev/null`:

- `install`: `fiber` and `fiber-keeper` are installed, `fiber --version` is
  exactly the nightly's version, and `fiber extension list` holds a row for
  every directory under `providers/` and `extensions/` of the checkout, each
  at the nightly's version, with one leading `v` tolerated on a row because a
  git install records the tag.
- `extension`: `fiber extension install hooks` reinstalls a first-party
  extension, and `hooks` stays at the nightly's version (`docs/extensions.md`,
  "Installing").
- `doctor`: `fiber doctor` exits 0, shows the dummy-token provider as found,
  prints no `reviewer model is not set`, and `fiber config get
  reviewer.model` is the fixture.
- `shell`: one `fiber ask` turn runs the fixture's shell call and its output
  reaches the event stream, which proves `fiber-keeper` is in place. The
  session runs in `auto`, with `reviewer.enabled` at its default `true`, where
  the reviewer would judge a shell call (`docs/permissions.md`, "Headless"),
  and the reviewer here is the same
  script; the check writes a standing rule that allows exactly the fixture's
  command first (`docs/configuration.md`, "Standing rules"), so the call never
  reaches it.

The installer reads the unauthenticated release list, held to 60 requests an
hour for each address. A rate-limited list, a list that omits the new nightly,
a failed image pull and a cancelled smoke each fail the job with no retry and
no wait, and the failure names the versions it compared.

A smoke failure leaves that nightly published, fails the run and, on a
scheduled run, opens or updates one `Nightly headless install smoke failed`
issue labelled `bug` through the `nightly-install-smoke-report` job, which holds
only `issues: write`, checks nothing out and runs no Fiber code. CI never
deletes or rolls back a release. The next scheduled nightly that runs the smoke
and passes closes the issue, as does a same-commit rerun of the failed jobs.
A manually dispatched run fails red and reports nothing, like any other manual
nightly failure: manual runs are for experiments. A failed smoke is a red
nightly. The stable release is
protected apart from CI: its go/no-go requires a passing smoke on the nightly
or candidate it is cut from (`docs/releasing.md`, "Cutting a release").

The checks are a shell script with its own self-test,
`scripts/test-nightly-install-smoke`, which `scripts/check` runs
(`docs/testing.md`, "Levels"). The job is proven by its first scheduled run
after the merge.

### Nightly failures

When a scheduled nightly has a failed or cancelled job, other than the update
check and the install smoke, which each file their own issue, the
`nightly-failure` job in
`.github/workflows/release.yml` opens a `Nightly release failed` issue
labelled `bug`, naming the run, the commit and the jobs that were not green,
or comments on the open one. It holds only `issues: write`, checks nothing out
and runs no Fiber code. A manual nightly files nothing: the person who started
it is watching.

What the artifacts are, how a release is triggered and how it is signed is
`docs/releasing.md`.

## The user docs site

The site's address is `https://aakshintala.com/fiber/`: GitHub serves the
repository's Pages, with GitHub Actions as the source, under the account's
custom domain. The front page is a product page, built from
`research/site-prototype/`; the user guide sits beside it. The site carries
the rest of `docs/` too, for readers who follow a link into an area doc. Every
docs page renders in the front page's theme, with the same palette and faces.
The front page's "Docs" link opens the rendered guide. The build fails when a
front-page link points at `docs/` on GitHub, or names a page or anchor the
build didn't write at the root, which is the stable docs.

`docs/` follows releases, not merges. `/fiber/` shows `docs/` at the newest
stable release tag, and `/fiber/nightly/` shows `docs/` at the newest nightly
tag, under a banner naming the nightly. The front page is read from the
deploying commit (`HEAD`), so a correction merged to main reaches the site on
the next deploy, without a release. The front page describes the newest stable
release, so text for an unreleased feature waits for that release. A deploy
replaces the whole site, so the release job and the nightly job each build
both trees from those two tags and deploy them together. They do so after the
release is published, or, for the nightly job, on a site-only dispatch. Until the first stable release, `/fiber/` shows the
front page and the nightly's docs. Nothing else hosts Fiber's documentation.

A site-only deploy publishes the site without a release. Use it when a
correction to the site cannot wait for the next nightly or stable release:

```sh
gh workflow run release.yml --ref main -f site_only=true
```

It runs only the `nightly-site` job, which builds from the newest stable and
nightly tags, and builds, tags and publishes no release. It waits behind a
running nightly. Combined with `rehearse`, `candidate_commit`,
`candidate_version` or `candidate_build`, it deploys nothing.

The command reference in `docs/user/` is generated from the same command
definitions as `fiber help` and shell completion. A test in the `fiber` crate
regenerates it and fails when the committed copy differs.

## Sampled breaking edits of the agent loop

`.github/workflows/loop-test-sample.yml` compares what the original tests of
`crates/loop` and the smaller set (`research/loop-test-cut/README.md`) catch.
It starts only on a pull request that changes
`research/loop-test-cut/mutants/request.json`, which names the base commit, the
seed and the number of edits. It reads the repository with `contents: read`,
uses no secret, gates no merge, and a newer run of the same pull request cancels
the older one.

The list job rebuilds the smaller set with `cut.py`, which fails the job when
the tree hash is wrong. It takes the full `cargo mutants --list` of
`crates/loop` in both trees, draws the sample from the base list with the seed,
and uploads the lists, the sample and the rebuilt crate.
`scripts/mutants-sample` matches each sampled edit to the smaller tree by its
change and its place in the function, not its line. An edit without exactly one
match is reported as unmatched and runs against the original tests only.

The unedited tests of each set must pass before any edit runs. At most 16 shards,
at most 8 of them at once so that other checks still get runners, then run
`cargo mutants --in-place --baseline=skip --timeout 120` on their edits, once
per set, testing `crates/loop` only, under the same `mutants`
profile, test fakes and 12 GiB cap as the scheduled run. Each shard prints one
line per edit and set: caught, missed, timeout or does not build, with its build
and test seconds. A missed edit does not fail the job. Each shard uploads those
lines and both `mutants.out` directories, even when it fails. The unedited
runs record their build and run times in the job summary and an artifact.

## Manually dispatched workflows

Seven workflows run only on manual dispatch. They never run on a push, pull
request or schedule. Start one with `gh workflow run <file> --ref <branch>`;
GitHub allows that only once the workflow file is on `main`.

- `bench.yml` runs the Linux arm64 release benchmark at its required `ref` input and uploads the benchmark artifact without publishing a release.
- `tui-demo.yml` builds the two static Linux binaries of the tui-prototype demo
  (`research/tui-prototype/demo`).
- `dependency-probe.yml` runs a probe on Linux x86_64, Linux arm64 and macOS
  arm64 and uploads one table per runner. Its `probe` input picks
  `dependency-rss` (the default; `docs/dependencies.md`, "Measuring memory")
  or `session-search` (`research/session-search/run.sh`), e.g.
  `gh workflow run dependency-probe.yml --ref main -f probe=session-search`.
- `attach-profile.yml` runs `bench --only timing` on Linux x86_64 under
  `perf record`, with fiber built with symbols and frame pointers, and uploads
  one artifact: `perf.data`, the folded stacks and flamegraph SVGs for every
  process and for the fiber processes alone, the fiber processes' self time per
  function (`fiber-symbols.txt`), and the harness's JSON. Its timings run under perf,
  so they are not budget evidence.
- `build-timings.yml` builds the whole workspace with `--timings` on Linux
  x86_64 and macOS arm64 from a warm dependency cache, times an incremental
  rebuild after touching one file each in `crates/tui` and `crates/support`,
  and uploads both timing reports as artifacts (#3789, step 1).
- `loaded-runs.yml` makes the 30 loaded runs a flaky-test fix shows
  (`docs/testing/running.md`, "Flaky tests"). It takes a `ref`, a `package`, a
  test `binary`, an optional `module` and a `runner`: `ubuntu-24.04` (the
  default), `ubuntu-24.04-arm` or `macos-26`. `package` is a workspace
  package's name, also one a dependency shares, such as `log`. For
  `hub_service` the runs include its ignored test, and on Linux the job first
  starts systemd's user instance. `cargo xtask loaded-runs` builds,
  loads that one runner with busy threads that stop when it exits, and makes
  separate `cargo nextest run` calls until 30 count, at most 60. A run whose
  one-minute load was below the CPU count does not count. It fails on the
  first failed run, when the filter selects no test on that runner, and when
  fewer than 30 runs count. The job summary names the runner and how the load
  was made, and tables each run's CPU count, load and result. The job holds
  only `contents: read` and stops after 240 minutes.
- `allocator-compare.yml` compares release binaries built with the musl
  system allocator, mimalloc and glibc's allocator. It also reruns the
  mimalloc build with `MIMALLOC_PURGE_DELAY=0`; its results are comparison
  data, not budget evidence (`research/allocator/README.md`).

## Job time limits

Every job sets `timeout-minutes`. A hung runner then fails at the bound, `gh-ci`
reports a failure, and `ci-triage` classifies it as infrastructure instead of
the pull request waiting out GitHub's 6-hour default.

A bound is about twice the job's median duration over its last 20 runs, rounded
up to a round number, and never under 5 minutes, because runner start-up
varies. A job with too little history gets a generous bound. There are two
exceptions. The `bug_red` legs are bounded at about twice their slowest recent
red commit, not their median, because a red commit that changes a signature
rebuilds every package that depends on it. Run 42403359939's red commit touched
ten packages, and its Linux leg took 10m48s. Over the week after #4376, the
slowest macOS leg took 20m43s (run 42907824464). So the Linux leg gets 25
minutes and the macOS leg 45. The other exception
is a mutants shard: a shard of `crates/main` mutants, whose tests drive the
binary, takes about 20 minutes (run 38420177975), so its bound is twice that
slow group, not twice the median. A shard of up to 15 mutants gets 40 minutes.
A larger shard, which only the cap makes, gets 40 minutes per 15 of its
mutants, rounded up, at most 360 minutes, GitHub's limit for a job. The selection
computes it (`cargo xtask plan`). A job that builds the workspace is bounded at
twice its cold-cache duration, since a pull request's first run after a cache
eviction or a `Cargo.lock` change builds cold. The median behind each bound is a comment beside its
`timeout-minutes` line. A job that gains work past its bound has the bound
raised in its workflow. The release gates (`release-gate`, `nightly-gate` and `candidate-gate`)
bound macOS at 56 minutes because a macOS cold build plus the full suite
measures 24-26 minutes (runs 39679547149/39660697905), twice that per the
cold-cache rule, plus 6 minutes for a Part 1 binary cache miss as in the test job; Linux is 33, because the Linux gate measures 17-20 minutes (runs 40487347149/40677917738/40865045602, the last cancelled by the earlier bound of 20), bounded at 30, plus 3 for the Part 1 cache miss.

The Selection job's checkout is bounded at 2 minutes and tried once more when
the first attempt fails or runs out of time, so a stalled fetch does not cancel
the job; a second failure fails it. The job's limit is its 5 minutes plus both
attempts, rounded up to 10.

Every `apt-get` step sets a 5-minute `timeout-minutes` and passes the workflow's
`APT_OPTS` (three retries, 20-second HTTP and HTTPS timeouts), so a silent mirror
fails the step, not the job. A mirror that trickles bytes never goes silent, so
the "Install zsh and fish" steps and the release job's "Install musl-tools
and time" step run `scripts/install-shells`. In `ci.yml` and
`mutants-scheduled.yml` each of them restores the `.deb` archives for zsh,
zsh-common, fish, fish-common and xsel, with any dependencies downloaded beside
them, from an Actions cache. The key holds the runner image (`ImageOS` and
`ImageVersion`), the architecture and the package list; the install step clears
the cache directory unless the restore reports an exact hit. On a hit the
archives are installed with dpkg from the cached archives, with no network call;
a dpkg failure fails the step, with no fallback to the network. On a miss each
download attempt (`apt-get update` and `apt-get install --download-only`) is
bounded at 90 s and retried after 5 s until it succeeds, apt resuming its
partial downloads, and the step's 5-minute bound ends the retries. After the
install passes, a save step stores the archives. The release job keeps its own
`musl-debs` cache for musl-tools and time, keyed by runner image, architecture
and package list with the same hit/miss semantics. Pull requests save this cache
as well as `main`, unlike the build cache. The `release.yml` steps restore no
cache and always download, with the same retry. The install is not bounded,
because killing dpkg mid-unpack leaves the dpkg lock held.

## Waiting on CI

Every workflow's third-party actions are pinned to a commit hash. The hash is
the latest release of each action's newest major version, which runs on the
Node.js version GitHub currently supports. An action still on a deprecated
Node.js version is moved to its newest major before it is pinned.

No job polls the Actions API in a loop. The backstop's one lookup of the
last passing `main` commit and the release job's stored-results lookup (one
artifact listing per commit, at most 10, and one download) are the Actions
API calls a workflow makes to find a run; the backstop's cache pruning also
lists and deletes cache entries.
Agents never wait on the `CI` check with a `gh run watch` loop, because such
loops have tripped GitHub's Actions rate limit.
[Yard](https://github.com/aakshintala/yard) waits on `CI` for its tickets with
few API calls; that wait lives in yard, not in this repository.
