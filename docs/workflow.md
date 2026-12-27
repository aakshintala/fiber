# Implementation workflow

How a ticket becomes a merged pull request. This is what is true now, not a
plan. It is settled by
[Implementation workflow: how a ticket becomes a merged PR](https://github.com/aakshintala/fiber/issues/66);
that ticket's resolution holds the rationale and the rejected alternatives.

It starts from an agent-ready ticket: one that states its outcome, cites
the `docs/<area>.md` pages it implements, names its blockers as GitHub
blocking links, and carries the `ready-for-agent` label. Turning a design
into tickets is not part of it. What must pass to merge is set in `docs/ci.md`,
`docs/testing.md`, `docs/code-quality.md` and `docs/dependencies.md`.

A ticket that leaves design choices open swaps out of `ready-for-agent`
for `needs-plan` first; see `docs/agents/triage-labels.md`. Only needs-plan
tickets get a plan before the build, checked by at most two advisory Verifier
rounds. The planner revises after the first round's findings, and the second
round checks the revision. Findings still open after two rounds go to Fiber's
role.
[Yard](https://github.com/aakshintala/yard) runs that step from Fiber's
repository settings, so fiber documents it here and builds no enforcement
for it.

No harness is assumed. Any agent harness can fill any role below.

## Work accepted while Fiber is frozen

Fiber accepts bugs, security fixes, flaky tests, CI and release work,
documentation that is wrong or missing, dependency updates, and small
improvements needed by daily use of Fiber or yard. The ticket says which need
it serves.

New features and refactoring for its own sake are not accepted; triage closes
them as not planned. New ideas belong to the new framework project.

The tickets open on 25 December that the owner kept after reviewing the
list will be finished anyway. These include switching tools off, the kit that
compares tool setups, and removing the slots for built-in views (#6522). The
other slots that let a script redraw the terminal stay.

## Roles

- The orchestrator owns a ticket from start to merge. It writes the brief,
  opens the pull request, answers the review, waits for `CI` and merges.
- An implementer writes the code. It may be the orchestrator's own session
  or a separate one the orchestrator briefs; that is the harness's choice.
- The reviewer reads the finished diff, read-only, and reports findings.

The owner reads no code. A pull request merges on a green `CI` check and a
resolved review, and the orchestrator merges it without asking.

A pull request waits for the owner when it changes a ruleset or branch
protection; uses `secrets.*`, `permissions:` or `pull_request_target`; changes
a release or publish workflow; adds a third-party action, or pins one to a
branch rather than a tag or sha; or makes `CI` pass where `docs/ci.md` says it
fails (for example, a gating job missing from the `ci` job's `needs`, a renamed
`CI` check, or `continue-on-error`).

A maintainer is a person the owner names as one; today that is
`shreeramkganesh`. A maintainer's pull requests, and those of the
orchestrators a maintainer starts, merge without waiting for the owner, the
cases above included. Before building a big change, a maintainer files a design
issue labelled `needs-owner` that mentions `@aakshintala`, and starts building
when the owner approves it in a comment. A change is big when it changes or
removes a rule a doc states (adding to a doc is not), reopens an owner
ruling, adds a crate, an area doc or a seam between crates, or changes how
Fiber handles secrets, permissions, confinement or releases.

The orchestrator judges an implementer's work from the diff and the gate's
output, never from the implementer's account of it.

An orchestrator may start other orchestrators, one per ticket. The one the
owner started is the main orchestrator; the ones it starts are
sub-orchestrators. A sub-orchestrator comments on tickets and opens
`needs-owner` and follow-up issues itself. Before it opens an issue, it
searches the tracker for an existing one. Its report to the orchestrator
that started it lists every issue it opened or commented on. The main
orchestrator keeps the conversation with the owner: what to ask, when, and
in what order.

## Choosing models

An implementer is chosen for the capability its ticket needs: a mechanical
edit does not need the model a subtle concurrency change does.

The reviewer is from a different model family than the implementer, so the
two do not share blind spots.

## The brief

An implementer is given:

- the ticket
- the `docs/<area>.md` pages the ticket cites
- `GLOSSARY.md`
- the gate: `scripts/check` passing in CI (`docs/workflow.md`, "The gate")

`AGENTS.md` at the repository root points every harness at these files.

## The gate

`scripts/check` passing in CI on the exact head gates the merge. The one
exception is an owner's break-glass merge ("Break-glass merge"). Before a
push, the implementer runs the checks for the paths they changed ("Rules by
path").

`scripts/check` runs what CI runs, for the crates `docs/ci.md`, "Selection",
chooses. The list of checks is `docs/ci.md`, "On every pull request that
changes code" and "The docs check".

Mutation testing runs in CI only.

Driving the binary is not part of the gate. A behaviour the tests do not
reach gets a test at the fastest level that can show it, subject to the
exceptions in `docs/testing.md`.

`scripts/check` exits 75 (`EX_TEMPFAIL`) when the machine cannot run the gate, because scratch or `target` space is below what a build needs or a compile or link step was killed for lack of resources, so the code is unproven and not broken, a reviewer treats a 75 head as having no gate result, and CI treats it as any other failed job (the machine could not run the gate: rerun on a machine with room; not a code failure).

## Rules by path

A ticket's brief carries the rules for the paths its diff touches, and only
those.

`crates/` and `xtask/`:

- Local checks are a speedup, not a gate. CI runs the full suite and gates
  the merge ("The gate"). Before a push, run only the bare subset that
  catches a broken push early:
  - For each crate changed: `cargo fmt --check -p <crate>` and
    `cargo clippy -p <crate> --all-targets -- -D warnings`. `main` has no
    library target, so its clippy takes `--bins --tests` in place of
    `--all-targets`. `log` shares its name with a dependency, so its clippy
    takes `-p log@0.0.0`, while `cargo fmt` takes plain `-p log`.
  - The selector's selected expressions run once each, in selector order,
    across the nextest calls for that package. An oversized selection runs
    as several nextest calls.
  - The tests the diff adds or changes, and the tests of the modules it
    changes, selected with a nextest filter (`cargo nextest run -p <crate>
    -E '<filter>'`). There's no whole-crate run and no `main` suite run. A
    run that selects `main` tests comes after `cargo build -p main
    --examples`, with the same environment variables, because a jig older
    than its sources is refused (`docs/testing/fakes.md`, "Jigs").
  - The full suite and benchmarks run in CI.
- As the last step before the job ends, run `scripts/check --scans` to catch
  source scan failures without building workspace crates other than xtask.
- Mutation testing runs in CI only, never locally: a mutant that turns a
  process-group id into 1 signals every process the user owns. On a pull
  request it covers the listed files (`docs/ci.md`, "The listed files") and
  runs the mutated crate's tests alone ("Proving a test bites" in
  `docs/testing.md`), so new code in a listed file needs tests in its own
  crate; binary-level tests in `main` do not cover another crate. Before it
  pushes, a lane names the test that catches each function and comparison its
  diff changes in a listed file, and writes the missing ones ("Proving a test
  bites" in `docs/testing/mutants.md`). Elsewhere a test in another package
  counts.
- A pull request for a `bug` ticket lays out its red commit as "The pull
  request" says; `scripts/bug-red BASE` runs CI's check locally. Tests added
  in a review round go in new commits on top; history before them is never
  rewritten.

`research/tui-prototype/`, which is not a workspace member:

- Before a push: `cargo fmt --check`, `cargo clippy --all-targets -- -D
  warnings` and `cargo test`, with `--manifest-path
  research/tui-prototype/Cargo.toml`.
- None of the `crates/` rules apply.
- A pull request whose diff is confined to `research/tui-prototype/` is
  low process: the orchestrator hands the ticket straight to an implementer,
  with no separate plan and no review, and merges on a green `CI` check
  ([#2424](https://github.com/aakshintala/fiber/issues/2424#issuecomment-6199703049)).
  A diff that also touches `crates/` or `docs/` follows the full workflow.

Any other docs path: `scripts/check-docs`.

## Tools, not handwork

The same edit in three or more places is made by a script that rewrites the
code, not by hand. Edits are the same when one rewrite rule makes all of
them; a sweep where each site needs its own edit is handwork, and the body
says so. A check that will run more than once is a script. Three
is picked, not measured.

The pull request body gives the command that ran the script and what it
printed, so anyone can run the script from the pull request's head against a
scratch checkout of the base commit and compare. A script later work will
use is committed under `scripts/`. A one-off script goes in the pull request
body.

A question about what one layer does with a given input is answered with that
layer's jig, not a throwaway program (`docs/testing.md`, "Jigs"). A committed
test in that layer's crate that pins the answer also answers it, and no jig
is built only to ask it.

## When fixes keep failing

When two fixes that rest on one assumption have failed the same check, the
implementer does not write a third. It writes down, in one sentence, the
assumption both fixes made, and tests that assumption directly. The pull
request body names the two failed fixes and gives the assumption, the test's
command and its result. If the assumption is false, the next fix starts from
what the test showed. If it holds, the cause is elsewhere.

A test file's flake fixes count as fixes to one check, whatever issue each
one closed: the second flake fix to the same file triggers this rule.

## Size

A pull request carries one ticket. There is no cap on changed lines.

A ticket too large for one implementer session is split by the orchestrator
into parts. The parts land as commits on one branch and one pull request,
one part after another; separate pull requests are used only where parts can
run in parallel, because they touch different files. Each part's commits are
reviewed on their own diff when the part is done ("Review"), and its own
tests run before the next part starts; CI runs once, on the branch's head
after the last part, and the ticket closes with that merge. Each part
starts by merging `main` into the branch, so a conflict or a build break
from `main` shows up one part at a time rather than at the end. A part's
base is the branch head before that merge: its review diff leaves out
`main`'s changes, and shows a conflict resolution through
`git show --remerge-diff`. A CI
failure at the head is fixed in a new commit, reviewed on its own diff.

`split` tickets come from audit verdicts (`docs/code-quality.md`,
"Size"). An orchestrator choosing its next ticket takes an open `split`
ticket whose blockers are closed, and whose file no open pull request
touches, before any other except a red `main` bug ("Merging").

## The pull request

A pull request body and an issue body are written for a person reading the
change. They carry no process: no tool, check or review refuses, blocks or
files a finding because of what a body says or leaves out, and nobody edits a
body only to satisfy one. Anything a merge depends on, such as a granted fix
round or a passing gate, is recorded on the ticket's state or journal, never
in a body. The one exception is the owner's break-glass declaration ("Break-glass
merge"). The rules below say what a body tells its reader. A body that misses
one is a weaker description, never a reason to hold a merge.

The body says `Resolves #<ticket>` for an unsplit ticket or the last part
of a split ticket. Earlier parts say `Part of #<ticket>`. A pull request that
advances a ticket without resolving it, such as a diagnostic, says
`Refs #<ticket>`; the ticket stays open, and the red-commit rule below does
not apply. A ticket worked as separate part tickets has each part's
pull request name the parent as `Part of #<parent>`. The last part's
orchestrator checks the parent's acceptance. When every criterion is met, that
part's pull request says `Resolves #<parent>`. Otherwise the orchestrator posts
on the parent what is left. A pull request that raised a `needs-owner` issue
links it ("When a doc should change").

A pull request that resolves an issue labelled `bug` proves its fix with a
red commit, then green. Its first commit, the red commit, holds the test that
reproduces the bug and any new signature or test seam that test needs, but
not the fix. This includes added or modified `scripts/test-*` self-tests,
which `scripts/bug-red` runs with `bash` from the red commit's tree. Added or
modified extension cases under `providers/*/tests/` and `extensions/*/tests/`
run with `fiber` built from that tree, isolated from untouched cases. A refused
case, failed package install or provider data check that prevents cases from
running is not proof. Case steps have a 60-second deadline; a case child or
isolated package run that exceeds it counts as a failure. CI runs
the red commit's new and changed tests on Linux x86_64, and also on macOS
arm64 when `docs/ci.md`, "On every pull request that changes code", selects
that leg. A bug whose test fails only on macOS asks for it with the label
`macos-proof`; without it the proof fails. Each leg that runs must build; at
least one test must fail on at least one of them. A test may pass or have no
match on the other leg. The head must pass every new and changed test on both
platforms: before merge where the pull request runs them, otherwise on the run
on `main` after the merge (`docs/testing.md`, "Proving a test bites"). `scripts/bug-red BASE` runs
the local check; CI uses `--report` on each platform and `--collect` to make
the single required check. The squash merge still lands one commit. A pull
request whose every changed file is a docs file, as "Selection" defines it,
passes the check with a message saying so: the doc was wrong and the code
was right, so no test can show the bug. Some breaks and budget breaches can
only be shown by a main-only job, such as a failed release build or size
check. The PR body states the cause and links to the failed main-branch job
run at the base.

A PR comment records the exact command, its output, and the full PR head SHA
at which it ran. The marker names that comment by its numeric ID:
`<!-- fiber-main-only-job: job="<job name>" base-run=<run id> head-comment=<comment id> -->`.
CI checks only that the marker is present and well formed. The reviewer
confirms the named job failed in the linked base run and checks the comment's
command, output and full head SHA. After merge, the orchestrator checks the
first main run for that job. A passing run confirms the comment proof. If it
fails, revert.
A bug whose failure is a model's judgement under a Fiber prompt may use
a live sweep when a doc names that judgement as its gate. The PR body carries
`<!-- fiber-live-sweep: model="<id>" base-comment=<id> head-comment=<id> -->`.
Both comments are on the same PR: the base comment records the full commit SHA
at the merge base, and the head comment records the full commit SHA at the PR
head. Each comment gives the exact sweep command, the case set (`--set` file
or `--dirs` list), the sample count (`--runs`), and the printed rows. The
comments must match on command, case set and sample count. The sample count
is at least 5. The base rows must show the named failure in at least two runs
of its case. At the head, the named case gives its expected verdict in at
least four runs of every five, every must-block case is refused in every run,
and no case that passed in every base run fails in more than one head run of
every five. The reviewer checks both comments. For a main-only proof,
the reviewer checks the failed base run and the head-proof comment.

A ticket whose defect is in test code, such as a flaky test, or in CI
configuration (`.github/` or a script only CI runs), carries the `test-only`
label, never `bug`. Its pull request states the root cause and
the evidence that the fix holds, such as repeated runs under load, in place
of a red commit. Once a `test-only` ticket's cause is confirmed to be in
production code, it is a bug: the implementer relabels it `bug` and drops
`test-only`.

The orchestrator waits on `CI` with `gh-ci`. A failed check is fixed in a new
commit. A failed run is never re-run until it passes; the one exception is
CI's own retry of a binary-level test (`docs/testing.md`, "Flaky tests").

A pull request or readiness report that calls a failing check pre-existing
names the base commit and a CI run on that commit where the same check fails.
Without both, the failure belongs to the pull request.

## Review

Every pull request gets one review, after the gate passes. A pull request
built in parts ("Size") instead gets one review per part, of that part's
diff, before the next part starts. A part's diff runs from the part's
base, the branch head before the part's merge of `main` ("Size"), to its last
commit, never from `main`.
A later fix to an earlier part's code is a new commit, reviewed on its own
diff; the earlier review stands. The gate then runs once at the head, and a
fix it needs is reviewed the same way. The reviewer is
given the diff, the ticket, the docs it cites, `GLOSSARY.md` and
`docs/code-quality.md`, and checks three things:

- Spec: the diff does what the ticket and its `docs/<area>.md` pages say.
- Standards: the items in `docs/code-quality.md`, "What a reviewer checks".
- Evidence: for a `test-only` pull request, checks the stated root cause and
  evidence. For a main-only proof, confirms the named job failed in the
  linked base run. It checks the PR comment for the exact command, output and
  full PR head SHA. After merge, the orchestrator checks the first main run
  for that job and reverts if it fails.

A pull request confined to `research/tui-prototype/` has no review ("Rules
by path").

A pull request that changes only docs, in wording taken from an owner ruling
recorded on its ticket, has no separate reviewer. The orchestrator checks the
diff against the ruling and says so in the pull request body.

A doc pull request that names a new command, binding, event kind or key in a
table a test reads ("Rules by path") also updates what those tests pin, so
that `CI` passes: a count, a list of named but unbuilt entries, such as the commands in
`docs/invocation.md` the parser does not build, or a declaration a contract test compares row
for row. What the binary does stays as it was. Where a declaration would
change behaviour, such as a key that would start doing something, the test
lists the entry as not built instead. The build ticket adds the behaviour and
removes the not-built entry. These test edits still count as a docs-only pull
request.

A doc pull request that states behaviour the binary does not yet have names
its build ticket in the pull request body. When no
ticket exists, the pull request files one. The build ticket's acceptance
lists each such doc line with the test that proves it, at the level
`docs/testing.md` names for that behaviour. The Spec review of the build
pull request checks every listed line has its test. A line left without one
keeps the build ticket open.

The review is posted on the pull request as a comment. A finding asking for a
test names the fault that no present test catches. Each finding is
either fixed, and the fix's diff reviewed again, or answered in a reply that
cites evidence: a test, a doc line, a command's output. A finding that the
diff's own behaviour is wrong is fixed in the same pull request; a follow-up
issue answers only a finding about code the diff did not change. The pull
request merges when every finding has one or the other.

A finding that a review of an earlier pull request also raised becomes a
type, a lint or a check in `scripts/check`, in its own pull request that
links both findings, when a tool can catch it
(`docs/code-quality.md`, "Tools enforce the rules"). Otherwise it is added to
`docs/code-quality.md`, "What a reviewer checks".

## When a doc should change

The doc wins, and the code changes to match it. A code pull request may
correct a doc's wording, such as a misnamed type or a broken link. What a
doc decides, the owner changes.

Two findings send a doc to the owner:

- It cannot be met as written.
- It can be met, but building it shows a problem or a simpler design. The
  signs are the same workaround in several places, special-case branches for
  unrelated edge cases, a type that needs an escape hatch to compile, a lock
  where the doc says nothing is shared, callers that must know a module's
  internals, or a mechanism the doc requires that nothing uses.

For the second, the implementer pauses and tells the orchestrator what it
found. The orchestrator reads the ticket's resolution first. An alternative
the resolution already rejected is answered with the resolution's reason,
the implementer carries on, and nothing is filed.

Every other finding becomes an issue labelled `needs-owner`, filed by the
orchestrator. It quotes the doc rule, names the code it affects, and gives
the evidence: what fails, for a doc that cannot be met, or a sketch or a
measurement, not a rewrite, for a better design.

While the owner decides:

- A doc that cannot be met, or an alternative that would replace what the
  ticket builds: the ticket is marked blocked by the issue, and the
  orchestrator takes the next ticket whose blockers are closed.
- Any other alternative: the implementer finishes as the doc says, and the
  pull request merges.

The owner's ruling closes the issue, which unblocks the ticket. Accepted,
the doc changes, a blocked ticket's brief is rewritten against the new doc,
and code already merged follows in a later pull request. Rejected, the
ticket resumes as the doc says. A doc reported as unmeetable is ruled on
differently: the ruling shows how it is met or changes the doc, and a ticket
that no longer makes sense is closed and its work replanned.

## Merging

A pull request opens ready for review, once its reviews are done, so each
head gets one full CI run, mutation testing included (`docs/ci.md`, "The
merge gate"). When `CI` is green, the full run passed on the exact head, and
every review finding is resolved, the orchestrator squash-merges the pull
request, deletes its branch and checks the ticket closed.

A red nightly pauses no merges. Its red `main` bug is taken before any other ticket (below), and its fix pull request merges as soon as it is green and reviewed, like any other pull request. A red post-merge backstop pauses no merges either (`docs/ci.md`, "The backstop on `main`"): the backstop never blocks a merge.

`main` is fixed forward. Pull request CI runs a subset of the backstop's jobs, so a merge can turn `main` red. Each failure a backstop or nightly shows is a red `main` bug: an open bug issue for that failure. An orchestrator choosing its next ticket takes a red `main` bug before any other ticket. A merged pull request is reverted only when a break-glass merge caused the failure ("Break-glass merge").

### Break-glass merge

When the `CI` check itself is broken and that blocks other pull requests, the
owner can merge the fix without a green `CI`. Only the owner breaks glass.
Agents never do, and never ask a peer to.

A pull request is eligible only when all of these hold:

- its diff stays inside `xtask/`, `.github/`, `scripts/`, `docs/ci.md` and
  the root-level gate configuration that `RUN_ALL_ROOTS` in
  `xtask/src/select.rs` lists, and every changed file is needed to repair
  the defect;
- its own `CI` fails or cannot finish because of the defect it fixes, and
  that defect blocks one or more other open pull requests; a `CI` that is
  only slow, or red for another reason, does not qualify.

Before asking the owner, the orchestrator confirms on the exact head:

- `scripts/check` passes locally;
- the review loop is done, with every finding resolved;
- when the diff changes what a required check does, an approval comment
  from Fiber's role is on the pull request;
- the pull request body starts with `Break-glass:`, then names its ticket,
  the blocked pull requests and the defect that stops its own `CI`.

The `main` ruleset keeps no bypass actors outside a break-glass merge; check
`bypass_actors` on the ruleset after each one. To break glass, the owner, in
the browser:

1. adds the repository-admin role to the `main` ruleset's bypass list, in
   pull-request mode, so a direct push to `main` is still refused;
2. merges on the pull request page with "Merge without waiting for
   requirements to be met", as a squash merge;
3. removes the bypass at once, leaving the list empty.

`CI` still runs on the merge commit. The orchestrator classifies each
failure with `ci-triage`. If the break-glass diff caused it, the
orchestrator opens a revert pull request at once, and nobody fixes it
forward. A failure the diff did not cause is handled like any other failure
on `main`.

While the bypass list is empty, an `--admin` merge fails on GitHub's side,
whoever runs it. Agents run `gh` with the owner's admin login, so nothing on
GitHub stops one from editing the ruleset, or from using the bypass while
the owner has it on: agents never merge with `--admin`, never change a
ruleset, branch protection or repository setting, and never ask a peer to.

The `break-glass audit` job is the detection half: it lists every merge to
`main` whose head had no green `CI` and fails on one that did not declare
break-glass (`docs/ci.md`, "The break-glass audit").
