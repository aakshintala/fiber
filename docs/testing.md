# Testing

How Fiber is tested: what a test asserts, at which level, and against what.
This is what is true now, not a plan. It is settled by
[Testing posture: what a test asserts, and against what](https://github.com/aakshintala/fiber/issues/63);
that ticket's resolution holds the rationale and the rejected alternatives.

Vocabulary is `GLOSSARY.md`. The event stream is `docs/events.md`; the crates
are `docs/architecture.md`. Which CI jobs run on which runners is
`docs/ci.md`. Latency, memory and
storage budgets are
`docs/performance.md`. No
test asserts a performance timing or sleeps to get a correct result. A wait's
deadline ("Waits and timeouts") is a hang guard, not a timing assertion.

Parts. Read the part a job needs:

- `docs/testing/screens.md`: testing a terminal UI screen.
- `docs/testing/fakes.md`: model calls, fakes, testing an extension, jigs, and live calls and evals.
- `docs/testing/running.md`: running the suite, and working a flaky test.
- `docs/testing/mutants.md`: proving a test bites.
- `docs/testing/journeys.md`: what people do in Fiber, and how bad each failure is,
  which decides how thoroughly it is tested.

## Work counts

A test of how much work something does counts the work, such as scans or
opens.

## What a test is for

A test checks what a user means to happen: behaviour a user would notice, or a
rule whose failure does real harm. It never checks only how the code is
arranged, such as which function calls which, where a value sits inside the
code, or the order of steps no consumer sees. Users include people at the
terminal, and scripts and agents that run `fiber ask`. A test that pins only
the arrangement breaks on every refactor and shows nothing about Fiber. A
failing test of that kind is deleted, not repaired.

How much to test follows the harm a failure does:

- **Real harm** gets a test for every odd case. Real harm is lost work, leaked
  secrets, a refused command running, wasted money, work quietly stopping, and
  anything that tells a person or a program something untrue.
- **Something a user needs no longer works** gets one start-to-finish test, at
  the fastest level that runs the whole path.
- **Annoying, or looks slightly off,** gets no test.

One test covers a family of mistakes where it can: a table of inputs that all
fail the same way, not one test per example.

Where the mutation check (`docs/testing/mutants.md`, "Proving a test bites"),
a review rule (`docs/workflow.md`, "Review"), the red-commit rule for a bug
fix (`docs/testing/mutants.md`, "Proving a test bites") or the security-boundary
rule ("Levels") still demands a test this section would skip, that rule wins.
The pull request lists each such conflict for Fiber's role to settle.

## Levels

Tests sit at three levels. Each behaviour is tested at the fastest level that
can show it, as "What a test is for" requires. A second test needs a fault
only it can catch. The mutation check's same-crate requirement remains as
described in `docs/testing/mutants.md`, and security boundaries retain the
binary-level rule below.

- **Inside a crate.** A test beside the code goes through the crate's own
  interface where that can show the behaviour. A private call is allowed where
  real harm has many cases, or a race needs a pause point; the test's comment
  says which.
- **Across crates.** The loop runs with test tools and a test provider plugged
  into its seams, exactly as an extension would plug in. These tests prove turn
  and step behaviour without a binary or a network.
- **The binary.** A test starts the built `fiber`: a hub in the test's own
  `FIBER_HOME`, driven with the terminal's client code, or `fiber ask`. A
  test of one session may connect to that session's socket directly. It reads
  what a consumer reads: the JSON lines and the session directory left
  behind. Driving a session by hand is the `connect` jig ("Jigs").

A higher-level test is warranted when it catches a fault, such as broken
wiring, that no present test catches. When a change makes an older test
redundant, leave it in place and say so in the pull request: deleting existing
tests waits until start-to-finish tests have caught past bugs put back.

CI wiring has no Rust test of its own: a workflow step, or a script only CI
runs, is proven by the pull request's own CI run exercising it, and the pull
request links the job log that shows it working. A step written once as a
YAML anchor is proven by any job that runs it. A job that can run only from
`main`, because its environment allows only `main` or because a schedule is
its only trigger, is proven by its first run after merge: the ticket links
that run's log, and a failure there is a new ticket. Wiring is the commands a
step runs in order, a retry or a cache check included. Logic that wiring
calls, anything that parses, computes or decides from data a test could
supply, lives in `xtask` or a crate, and is tested there like any other code.

The one exception is logic the gate must run before a build, or after a build has died: it stays in a script, because a check of whether the machine can build cannot need a build. A Rust test in `xtask` runs that script on supplied inputs, such as a fixed `df` output or a recorded build log, and asserts its exit code and output.

A binary-level test needs no test-only switch in the shipped binary. It sets
`FIBER_HOME` to its own temporary directory, which holds an ordinary provider
definition whose base URL points at a local fake server, or it names the
built-in `scripted` provider ("Testing an extension").

A test inside a crate or across crates unwinds on a panic, because Cargo
builds the test harness without `panic = "abort"` (`docs/ci.md`). A test of
what a panic leaves (`docs/code-quality.md`, "Panics") panics in a child
process that aborts, such as the `fiber` binary or the test binary re-run with
the real panic hook, never in the test's own process.

Fiber's own tests are Rust, run by cargo. Two exceptions. The first is an
extension's tests, Fiber's first-party extensions included: they are cases run
by `fiber extension test` ("Testing an extension"). The second is a shell
script under `scripts/`: it is tested by its own `scripts/test-<name>`
self-test, listed in `scripts/test-script-selftests`, which `scripts/check`
runs when a change can affect it (`docs/ci.md`, "Script self-tests"). A
self-test runs at the same time as the others, so it uses its own scratch
directory and port, and changes nothing in the checkout. Behaviour a case cannot observe, such as
a file an extension writes, is tested at binary level in `crates/main/tests`.

## What a test asserts

A test asserts the behaviour under test as a consumer can observe it, as
`docs/events.md` rules: "the lines and the file left behind".

Each promise a `docs/<area>.md` page makes gets a test where "What a test is
for" calls for one, at the level "Levels" names for it. A security boundary, such
as the credential deny or a permission denial, is tested at binary level: the
call is refused, it never starts, and no protected bytes reach the output or
an artifact.

Tests read a repository file only by compiling it in. The exception is a
first-party package under `providers/` or `extensions/`: a test may read one
at run time through a path joined onto `CARGO_MANIFEST_DIR`, and its crate
must be on the selector's list of package readers (`docs/ci.md`,
"Selection"). The gate fails on any other run-time read.

### Event streams

An event-stream test asserts two things:

- the event kinds as a set with counts, so a duplicated or missing event fails
- the fields under test, on the lines under test

An order is asserted only where a doc promises it, through the helper that
takes the promising doc line, so the order and its reason sit together. A
test may build the expected kinds from named segments held in `fakes`. A
documented variable-progress kind, such as `job_delta`
(`docs/events.md`, "Jobs"), may be excluded from the multiset only when its
count is not under test.

A line the contract writes on its own trigger, with no position relative to
the session's other lines, is set aside from the ordered list rather than
placed in it: `clients`, written when a connection attaches; `session_status`
and the hub's `attention`, written when the session's summary changes;
`date_changed`, written when the local date changes. Where its count is
fixed, such as one `clients` line per attach, the test asserts
the count, so a duplicate or a missing line still fails. Otherwise the test
asserts it only when it is the line under test.

A test asserts an order or a count only where a doc promises it. For each
pair of lines whose order the test pins, and each count it asserts, such as
the number of turns, the review finds the `docs/<area>.md` line that promises
it. Where the doc leaves the order open, the test asserts the lines as a set;
that is the default helper. For example, a job notice waiting in
the inbox joins the running turn at its next step (`docs/loop.md`, "One
step"), so the number of turns is open unless the test holds the turn.

It ignores fields it is not testing, as a conforming consumer must: adding a
field is a compatible change (`docs/events.md`, "Versioning"), so a test that
failed on one would be stricter than the contract.

The central invariant, durable output equals the log byte for byte, is
asserted as plain equality between the two.

A test asserts at least one positive fact. A check that only says something
did not happen passes when the feature never ran.

A test on a large value, such as a page or a payload of more than a few KiB,
compares its length and its content without printing it whole on failure: an
`assert_eq!` that fails on a 2 MiB string writes megabytes to the CI log and
can time the job out. Report the length and the first differing offset.

### Values that change every run

Binary-level tests replace `ts`, ids and durations with placeholders before
comparing. Behaviour that depends on time, such as a monitor's deadline or a
retry's backoff, is tested at crate level under an injected clock. No test
sleeps on the wall clock (`docs/tools.md`, "Background jobs"), except `main`'s
test of the real clock's own `sleep`: it sleeps 1 ms and asserts the clock
advanced at least that much. The rule binds a test's own waits. A binary-level
test moves the program's clock past a limit Fiber keeps itself, using
`MovedClock` on the debug build (`docs/testing/fakes.md`, "Fakes"). A new test
does not sit out such a limit unless real time is its subject. This includes
Fiber's bounded retry, such as `doors::hub::connect` retrying the hub's socket.
Only child processes receive the clock switch: the test's own `Deadline`
stays on real time.

A timeout the kernel keeps for each socket call, such as a connect or read
timeout, reads no clock in Fiber. It is tested by injecting a short limit
and waiting for the call's result with a deadline, and one test pins the
production values. Deadlines Fiber keeps itself stay on the injected clock.

### Screens

In `docs/testing/screens.md`.

### Invariants

The `log` and `loop` crates carry property tests: generated sequences, shrunk
to a minimal failing case and replayable by seed, checked against each crate's
stated invariants rather than a fixed expected output. For example:

- `log`: durable output equals the log; a session killed at each fsync
  boundary, or after a half-written line, reopens intact, and a tool call whose
  fate is unknown is never run again
- `loop`: no turn is lost; a cancelled call ends in one completion with status
  `cancelled`, and nothing from it follows: no delta after that completion, no
  `control` acted on, nothing after `turn_completed`; results return in request
  order

`web_fetch`'s HTML converter carries property tests too. Generated pages mix
nesting, broken markup, entities, scripts and huge attributes, and each is
checked against the converter's promises (`docs/tools.md`, "HTML to
markdown"): no visible text lost outside the dropped elements, no panic, and
output in proportion to the input. It is also checked against about ten real
pages under open licences, saved with their expected markdown. CI never
writes the expected markdown: a changed conversion fails and shows the
difference, and an accepted change appears in the pull request.

Races are forced, not waited for. Tests use barriers to put competing events in
each order that matters, such as a cancel arriving before, during and after a
tool result.

## Model calls

In `docs/testing/fakes.md`.

## Fakes

In `docs/testing/fakes.md`.

## Testing an extension

In `docs/testing/fakes.md`.

## Jigs

In `docs/testing/fakes.md`.

## Live calls and evals

In `docs/testing/fakes.md`.

## Proving a test bites

In `docs/testing/mutants.md`.

## Running tests

In `docs/testing/running.md`.

## Waits and timeouts


A test waits for the signal that proves the operation it needs: a socket
accepting a connection, an MCP server's tools listed, an artifact finished and
its completion event logged. A file existing is not that proof. A test never
waits for a generic sign that things have settled, because "the screen stopped
changing" is not "the server is listening".

A test waits for a line written after the moment it means, never one the fold replayed: a wait for a live event starts after the subscription's `last_seq` (`docs/invocation.md`, "What each command does"), and an answer is matched by its `command_id`.

Every wait has a deadline on the wall clock, also in a test that drives a fake
clock: fake time passes only when the test advances it. On expiry the test
fails with an assertion naming what it waited for. Calling code that blocks is a wait too, so the test runs
it on a thread and receives its result with a deadline. A fake's own sleep or poll
loop is a wait too, with a deadline on the wall clock. A fake that holds until
the test releases it blocks on a channel whose sender the test owns, and needs
no deadline of its own: the test sends to release it, and the test ending or
panicking drops the sender, which releases it too. That holds only when the
sender drops before anything joins the holder: inside a `thread::scope` the
test creates the sender in the scope's closure or moves it in, as
`a_writer_never_exposes_a_file_wider_than_0600`
(`crates/config/src/credential_file_tests.rs`) does, and a fake that joins its
thread on drop owns the release sender itself or drops it first. The test's own deadline on
the fake's signal names the failure. A wait that contains another wait gets at least twice
the inner wait's budget, so the inner one expires first and the failure names the step that
stalled. A wait that bounds a whole subsystem operation, or that contains another
floor-bound wait, reads `fakes::WHOLE_SUBSYSTEM_WITHIN`, twice the floor; a thread start,
a socket or a TLS handshake reads the floor. nextest's per-test timeout is the outermost case: at least twice the test's longest
single deadline plus its normal run time, so a hang reports its wait, not a harness kill.

A wait that takes several lines has one deadline for the whole wait, never one
per line, and needs no clock: a scoped thread reads the lines and sends them
over a channel, and the test takes them with one receive through `fakes::Deadline`, as `until` in
`crates/doors/tests/support/mod.rs` does. A binary-level test that must hand product
code a `contract::clock::Clock` uses `fakes::clock::SystemClock`, the process clock, or `StretchedClock`
in `crates/main/tests/support/mod.rs`, which runs it slower so a product deadline spans the test's own. The one exception is a frozen
`fakes::clock::FakeClock`, never advanced: a test whose assertion reads state that a
product timer would clear, such as a notice that clears after 10 s, freezes the clock so
the timer cannot fire during the test. The test's own `fakes::Deadline` still bounds every
wait, and a test that needs the timer to fire advances the clock under the rules below.

A test receives from a channel through a `Deadline`, never with a raw `recv_timeout`: `fakes::Deadline` re-exports `support::deadline::Deadline`, which tests in `support` and `contract` use directly. `recv` takes what remains of the deadline, and `recv_or_fail` fails naming what the test waited for, at the caller's line, as does any helper that fails a test on a receive. A wait's deadline is made once, before its first receive. A loop that takes the parts of one wait, consecutive receives that drain one stream, and a helper that receives on its caller's behalf all take that one deadline, never a fresh one per receive. Receives separated by an action whose answer the next one awaits are separate waits. Each such wait gets its own bound, made when it starts; one slow step does not use up a later step's time. The test's overall budget is only the guard against a hang under nextest's kill. A poll pause inside a loop is not a deadline. `clippy.toml` disallows `std::sync::mpsc::Receiver::recv_timeout`; product code whose receive is bounded by an injected clock's wait, or is a poll pause, turns the lint off for that statement with its reason (`docs/code-quality.md`, "Lints").

A test advances a fake clock only after a signal that the code under test is
waiting on that clock (past its own clock check); a parked caller alone is not
that signal. For the real program under `MovedClock`, mark a named limit before
triggering the action, wait for its new clock record, then move. The record is
written inside the wait, after the program's clock check and its done check,
while holding the mutex a clock wake needs. A computed deadline is not that
signal. Moves wake subscribed waiters; kernel timeouts and time spent in other
programs stay real.
A test advances a fake clock to a named park only through
`fakes::clock::FakeClock::advance_when_parked`, naming the expected instant;
a poll driver that is the clock's only mover uses
`fakes::clock::FakeClock::try_advance_when_parked` instead. Raw
`FakeClock::advance` and `advance_marked` calls are banned outside
`crates/fakes` by `clippy.toml` `disallowed-methods`; the clock's own
`support::clock` implementation and self-tests are exempt, as are
`CaseClock` calls in `extensions::case`. Each kept raw site carries
its own
allowance with its reason, never a file-wide one: no code under test waits on
the clock (comment 6179406086), a panic-handler release that re-raises the
original payload (comment 6203478697), a poll-pause jump over a run proven
parked at its poll (comment 6260728504), a late wake past a park proven at its
exact instant just before (comment 6261259790), or a shared test-support stall
driver whose callers own the bounds (comment 6263191610).
A park count names every thread that can park on that clock at that point. A
test whose code under test starts other threads on the same clock, such as an
extension host's Lua threads, waits for the named park, not for a count.
A test creates every watcher, log watch or registration before it starts the
thread whose event it waits for. That second rule is a review rule: no helper
can see an event nobody watched, so the review traces each changed test's
registration to before its emitter's start.

Starting threads in order does not order their requests. A test that needs
calls to reach a fake in a set order has the fake acknowledge each call it
holds, and sends the next only after that acknowledgement. The MCP fixture
(`crates/fakes/mcp-fixture/server.sh`) writes a line to a `held-<tool>` FIFO
once it holds a call, and answers when the test writes to `release-<tool>`.

A test that proves a wait has not answered yet holds the awaited condition
false with a real signal, such as a child blocked reading a stdin pipe the test
holds open. It receives on the wait's result channel with a bounded receive (`recv` on its own short `Deadline::after`) that must time out, a bound of several of the wait's own probe
intervals, then releases the signal and requires the answer within the wait's
deadline. This is a receive with a bound, not a sleep: the test never sleeps to
get a correct result.
`group_empties_keeps_waiting_while_the_group_lives_and_returns_once_it_empties`
(`crates/fakes/src/process_group_tests.rs`) holds a `sh -c "read line"` group
alive this way, then drops its stdin.

A test helper that waits for a socket to go and then for a process to exit checks the socket with a paced predicate that starts no process. It then lists processes at most once to find the pid it waits on. It never starts a process per socket-poll pass. A test may pin this contract: no listing while the socket exists, and at most one listing once it is gone.

A test that reproduces a race forces the bad interleaving with a pause point:
a committed, test-only seam where the code under test waits until the test
releases it. The race then happens on every run, so the red commit fails every
time ("Proving a test bites"). A child process the test starts, which the code
under test waits on and which blocks on a FIFO or pipe the test holds, is such
a seam and needs no change to the code under test. The test keeps its end open
until the child has read the release: closing the last writer before the
child opens the FIFO discards the line, and the child never returns.

A test that needs an inbox command admitted mid-turn holds the turn where the loop reads its inbox, on a pending approval, and waits for that command's own line (`docs/loop.md`, "One step"). A held provider stream is not such a point: the loop reads nothing while it streams. A `steer` and a `steer_drop` are the exception: the thread reading the connection takes them at any point in the turn, so a held provider stream keeps a `steer` queued and its `steering_queue` still follows the send.

A test does not execute a file it wrote in the same run. On macOS, the first
run of a newly written executable can stall for seconds under load. The test
runs the script through its interpreter (`/bin/sh <path>`, `/bin/bash <path>`)
or uses a checked-in fixture. A test whose subject is direct execution, such as
a `PATH` lookup or the shebang line, keeps the executable file and passes 30
separate runs under load (`docs/testing/running.md`, "Flaky tests").

## Flaky tests

In `docs/testing/running.md`.

## What a change ships with

- **Any change:** the mutation check passes, and each behaviour is tested as
  "What a test is for" and "Levels" require.
- **A bug fix:** a test that reproduces the report at the level it was
  observed and fails on the code before the fix, which CI checks. A bug seen on screen gets a
  screen test; a bug in the JSON lines gets a binary-level test. A race
  the binary cannot be made to lose on every run, because its pause point
  sits inside a crate and the shipped binary takes no test-only switch, is
  reproduced at crate level through that pause point ("Waits and timeouts").
- **A change to behaviour an existing test pins:** the assertion for the new
  behaviour, at the same level as the one it replaces. Deleting the old
  assertion alone leaves the new behaviour unpinned there.
- **A new event kind:** a binary-level test in which a consumer sees it.
- **A new member of a closed set a person sees,** such as a view or a notice code: a screen or binary-level test in which the person-facing consumer shows it.
- **A breaking log format change:** its migration and the migration's test
  (`docs/events.md`, "Versioning").
- **A grown tool definition:** a raised size budget in the same pull request
  (`docs/tools.md`, "Size budget in CI").

## Journeys

A journey is a screen test that walks one path a person walks, from start to
finish, through the release binary, and asserts what the screen shows at every
step. Journeys live in their own test binary and run after merge (`docs/ci.md`,
"The journey suite"), not in the gate. A bug a person finds gets a journey,
unless its fix PR names the journey that already covers the path. A provider
bug a person finds adds its recorded gateway transcript, and its journey
replays that transcript.

The gate runs the screen journeys in `crates/main/tests/screens/terminal.rs`,
`crates/main/tests/screens/journeys.rs` and `crates/main/tests/screens/inline_images.rs`; the
main journeys in `crates/main/tests/main_journeys.rs` run on `main`. To run
them on a developer machine, see `docs/testing/running.md`, "Journey suite".
