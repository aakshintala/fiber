# Open flaky tests: causes and evidence

Research for t-2506 / [#6815](https://github.com/aakshintala/fiber/issues/6815),
read on 27 December 2026 at commit
`bfd6f8def85d39c3c17df254278ebd93a8d8285f`.
Code line ranges below belong to that commit, not to the sighting commit.
Test names are the durable way to find them after lines move.

## Result

**There is not evidence for one common cause of the remaining open flakes.**
Most records end at a hang guard, without the state needed to distinguish a
product hang, an inherited output descriptor, a missed observation or scheduling
delay. Grouping those as “load” or “macOS” would turn a symptom into a cause.

There are useful shared repairs in the history: wait for the actual attachment
before releasing a turn; retain the observation boundary from before the event;
order a fake-clock advance against the code that reads its deadline; give
separate operations separate deadlines. Some open file-level issues still carry
sightings of these repaired faults alongside different, unresolved faults.
Those issues must not be closed wholesale on the historical repair.

The useful consolidation now is **one evidence capture per unresolved incident**:

- t-2206 and t-2331 are the Databricks failure and its diagnostic, not two flakes.
- t-2237 and internal t-2273 are the keeper-group failure and its diagnostic.
- t-2272 and t-2332 are the keeper-connection failure and its diagnostic.
- t-1644 and t-2238 exercise the same `reopened_history` helper, but a shared
  current cause is **unknown**. Investigate the helper together; do not mark
  either a duplicate or fixed yet.
- t-2177 concerns the evidence tools, not another application flake.

These are research recommendations, not changes to ticket state or a new
backlog. Nothing was closed, relabelled, built or tested for this report.

## Census and limits

Two independent inventories were read:

1. `yard ticket list`: 130 open tickets for `aakshintala/fiber`, screened by
   title, then the relevant tickets read with `yard ticket show`.
2. The public, unauthenticated GitHub REST listing
   `GET /repos/aakshintala/fiber/issues?state=open&per_page=100&page=1` and
   `page=2`: 136 entries, of which 129 were issues and seven were pull requests.
   The second page had fewer than 100 entries. All issue titles and bodies were
   screened, including bodies mentioning flakes without a flake title. Relevant
   issue bodies and comment pages were retrieved; their failure excerpts, cause
   reports and corrective triage were inspected. The internal capture
   ticket t-2273 has no separate GitHub issue; it refers to #6650.

The inventory below covers 14 open flake-cause tickets, the intermittent script
self-test ticket, three dedicated capture tickets and the test-tools ticket:
19 tickets in all. The three adjacent records discussed under “Not additional
flake causes” were checked separately. Generic test consolidation, performance
and coverage tickets which merely mention preserving flake names or tracking
flakes are not additional failure reports. This report's own ticket is excluded.

No `gh`, authenticated log request, artifact download, build, test or load
experiment was used. Public issue comments and ticket bodies preserve failure
excerpts and prior measurements; those are **reported observations**, not new
measurements. Complete failed-attempt logs are not locally supplied. Where a
missing log or stack would decide a cause, its run and required capture are
named below. `research/ci-probe-logs/README.md` describes retired September–October
probe workflows, not the December test runs needed here.

Historical issues #3201, #3093, #3436, #5690, #5868, #6189 and #6416 were also read
to check duplicate and fixed claims. A closed issue or a passing rerun by itself
is not proof of a repair. Git history and the present code were compared where
a repair is identified below. No assumption is made that a file-level issue's
different tests share a cause merely because the reporter uses one title.

## Groups and proposed repairs

| Group | Members | What is actually established | One proposed repair or next decisive action |
|---|---|---|---|
| Observation ordered after its event | Historical parts of t-1614 / #4318: #5868 and #6189 | An offset read after readiness can miss the attached title; readiness alone also does not prove attachment before a best-effort attention broadcast. Repairs are present. | Keep the existing pre-event `Mark` and wait for the attached title before releasing the held response. Do not apply that explanation to the missing-session or JSON failures without evidence. |
| Fake-clock/deadline ordering | Historical unit-test part of t-1632 / #5668; candidate family for t-1629 / #5364 | The renderer's budget-read race is documented and repaired. The delegate capture supports a clock-progress problem but lost the events needed to identify it. | Use a causal signal at the relevant clock/deadline boundary, not a larger wall guard. For the delegate, first consume a post-#6018 timeline; no runner fix is justified yet. |
| Separate waits spending one bound | Historical watcher and reopened-history repairs | The old timing patterns were removed. Later failures prevent treating these as a current shared cause. | Retain separate deadlines minted at the start of distinct operations; no new timeout change is proposed. |
| Missing process/connection state at expiry | t-1611, t-2023, t-2206 + t-2331, t-2272 + t-2332, t-2237 + t-2273 | Common **diagnostic deficiency**, not a proved common hang. These waits do not all reach the same phase. | Use the existing or already-ticketed pre-kill child/thread/descriptor/group capture once per incident. A product repair must follow the captured stuck operation or holder. |
| Reopened-history observation | t-1644 / #6044 and t-2238 / #6651 | Both call exactly the same helper; the new failure is after the old deadline repair. | Diagnose that helper as one unit from the macOS stack and wire/page-zero signals. A shared fix is conditional on the stack showing the same lost transition. |
| Remaining distinct failures | t-1608, unresolved parts of t-1614 and t-1632, t-2212, t-2274, t-2465 | No common cause proved. | Keep separate causal investigations described below. There is no defensible one-fix-for-all proposal. |
| Temporary Git repository copied during possible maintenance | t-2484 / #6801 | Copy errors are recorded; automatic-maintenance causation is still a hypothesis at the read commit. | If the commit trace confirms maintenance, disable automatic maintenance in the scratch repository before committing/copying. Do not alter production Git settings. |
| Evidence-tool faults | t-2177 / #6618 | Independently actionable source-level concerns, not proof of any listed timeout's cause. | Repair the loaded-run selector and bounded sampler plumbing under this existing ticket; validate its individual claims before using it as flake evidence. |

For an unknown cause, a conditional repair and the evidence that selects it are
stated rather than inventing a root cause. In particular, there is no basis for
merging all macOS failures, all keeper failures, or all 40-second timeouts.

## Per-ticket evidence

### t-1608 / [#2879](https://github.com/aakshintala/fiber/issues/2879): session commands

This file-level issue contains at least three different failure shapes:

- `a_closing_session_says_so_to_a_client_that_subscribes_mid_close`: run
  39396479402, macOS, `answer("c_close")` received `[]` for 40 seconds.
  Its sibling `close_now_after_close_stops_the_job_it_was_waiting_for`, formerly
  #3201, failed at the same step in run 39889158376. Current
  `crates/main/tests/session_turns/session_command.rs:2997–3070` still shows both
  send/answer paths. **Cause unknown**: the excerpts do not establish whether
  the command was read or an answer was lost. The issue's
  [duplicate ruling](https://github.com/aakshintala/fiber/issues/2879#issuecomment-6390516845)
  explicitly folds #3201 into #2879; it does not prove the cause.
- `a_session_that_never_got_a_prompt_leaves_nothing_behind`: run 46819519802,
  [comment 7336567382](https://github.com/aakshintala/fiber/issues/2879#issuecomment-7336567382),
  “the session left a process in its group behind.” Current lines 1308–1340
  wait for the session to exit and check its output. **Cause unknown**: needs
  the remaining group's pid, parent, state and command before cleanup, not
  a theory about the `c_close` answer.
- `a_resumed_session_raises_its_request_again_and_a_reply_runs_the_call`: run
  48973320232, [comment 7652192280](https://github.com/aakshintala/fiber/issues/2879#issuecomment-7652192280),
  `NotConnected`, OS error 57. Current test starts at line 1623 and half-closes
  its writer after sending `close` at lines 1705–1713. **Cause unknown**: needs
  the sighting's exact socket operation and peer lifetime, session/hub diagnostic
  logs and subscription answer. It is not the original empty-answer observation.

The earlier closure cites #3689 (`ee8c6e0d7`, relay command-progress state
machine). Its presence does not explain the later group and connection failures.
For the close failure, capture the received events, session stderr/log tail and
command admission; repair the proven loss of admission/answer if seen. Do not
merge the reload startup hang into this issue on the phrase “got []” alone.

### t-1611 / [#3508](https://github.com/aakshintala/fiber/issues/3508): watcher exit

Test `a_parked_mid_session_offer_prints_nothing_and_drains_nothing` originally
failed waiting for `fiber ask` to exit in runs 40509259781 and 40539044579.
The later macOS run 50642225715 recorded two held HTTP requests, three model
requests, three `run` marker lines, and a session log ending at `turn_completed`
without `fiber_exited`.

**Cause unknown.**
[RULING-3508-1](https://github.com/aakshintala/fiber/issues/3508#issuecomment-7978218789)
corrects an earlier lead: all three marker writes are expected, not duplicates.
[RULING-3508-2](https://github.com/aakshintala/fiber/issues/3508#issuecomment-7980943747)
separates the real exit-drain defect #6416 from this sighting: that drain starts
only after `fiber_exited`, which this failure never reached.

Code evidence: `crates/main/tests/tool_calls/watchers.rs:447–678` holds and
releases the fake responses, keeps the HTTP server alive through completion,
and samples process/thread state on timeout before killing. Its expected final
marker is exactly `run\nrun\nrun\n`. `crates/main/src/main.rs:1121–1135` orders
quiesce, identity finish, state write and watcher-subscription drop before the
exit append. PR #6415 (`083811565`) supplied diagnostics, not a fix.

The next decisive evidence is the pre-kill process and per-thread waits on a
commit with #6415. It distinguishes a live child stuck in one of those exit
steps from a dead child whose descendant retains stdout. Repair that operation
or descriptor lifetime only once identified. The former shell-poll/bound repair
and the later #6416 fix do not justify closing this issue.

### t-1614 / [#4318](https://github.com/aakshintala/fiber/issues/4318): terminal file

Keep the issue's distinct observations separate:

| Test | Observation | Cause and decisive evidence |
|---|---|---|
| `journey_quit_resume_answer_again` | Runs 42248489828 and 42576230672 wait 40 s for the session list, which says “No sessions yet.” | **Unknown.** Current `crates/main/tests/screens/terminal.rs:1632–1700` closes the first session, then resumes and uses `wait_screen_reporting(... resume_list_state)`. Need that report's recent-session names, directories, hub log and socket state: whether the row was written and whether the feed delivered it. |
| `a_streaming_ask_shows_its_raw_arguments_until_requested` | Run 43748474387, [comment 6899882633](https://github.com/aakshintala/fiber/issues/4318#issuecomment-6899882633): provider configuration JSON at line 1, column 1 in a temporary `.fake-…new/providers/fake.json` is rejected. | **Unknown.** This is setup/parsing, not a missing title. Read test at lines 574–609. Need the rejected bytes and the writer/install ordering at the failure, before teardown. |
| `resume_with_a_credential_switches_an_exited_session_to_the_asked_label` | Run 46064554847, tested `e3a5afcbea9b98076b0772dd7946410aa9e27b5e`, finished-title timeout with an empty home screen. | **Unknown.** Lines 2102–2154 now catch completion failures and report resume state. Need the subscribe result, second provider request, session exit events and hub log to distinguish a refused open, a resumed process exiting, or a terminal returning home. The [diagnosis](https://github.com/aakshintala/fiber/issues/4318#issuecomment-7442805785) expressly does not choose among them. |
| `resume_with_a_credential_second_turn_outlives_a_stale_completed_paint` | Run 47883276091 missed attached title; later sightings missed finished title/completed frame, including runs 50476389621, 50635937438 and 51016362935 preserved in #6189. | Two historical ordering faults have repairs, below. The [split ruling](https://github.com/aakshintala/fiber/issues/4318#issuecomment-7702735433) routes this test to #6189; its sightings are not proof of the missing-list cause. |

The proposed fix for the last row's established cause is already present:
`terminal.rs:2351–2361` waits for the second terminal's attached title **before**
releasing turn one. The first three rows still need their different captures.
A screenshot at the deadline cannot identify their common cause.

### t-1629 / [#5364](https://github.com/aakshintala/fiber/issues/5364): delegate report

Tests: `a_stop_reaches_a_live_grandchild_without_sigkill`, and the earlier named
`a_stop_on_a_term_trap_cancels_with_normal_leader_exit` (current related test is
`a_stop_on_a_term_trap_cancels_without_sigkill`). Both report “the runner did not
report”; the second has no grandchild, ruling out a grandchild-only explanation.

Run 47775840308, attempt 1, macOS job 146486340133: after 10.101 s,
`runner_started=true`, nine watch calls, fake time `1412.336782083`, next park
`1412.786782083`. The buffer retained `RunnerStarted` plus 255 zero-wakes and
lost its middle. The [saved analysis](https://github.com/aakshintala/fiber/issues/5364#issuecomment-7626722225)
supports H2 (fake-clock progress) over pure H3 (starvation), but admits that
`WatchResult`, `Halt`, `ReportSent` and child-exit facts are missing.

**Exact cause unknown.** Current `crates/jobs/src/delegate/run_tests.rs:989–1053`
refuses to advance at/past the horizon, and lines 3499–3576 drive the grandchild
case with `Some(kill_at)`. That is evidence of the potential progress boundary,
not evidence of what the missing runner events were. `run.rs:356–404` already
coalesces repeated zero-wakes (#6018, `f979aebea`); do not plan that change again.
Need a recurrence containing that commit with the intact timeline and TERM/exit
facts. Select a clock-driver or runner repair from the stuck transition then;
do not assume the renderer's separately repaired race is this cause.

### t-1632 / [#5668](https://github.com/aakshintala/fiber/issues/5668): extension notices and renderer

This issue is also a file-key collection, not one established cause:

| Test | Evidence | Assessment |
|---|---|---|
| Unit `tui_extensions::tests::hanging_renderer_misses_its_deadline` | Run 47653081535 failed, 47653082541 passed on the same `e8edd5fd…` head; recurrence in 47775840308. “hanging renderer did not answer inside two declared deadlines.” | Historical fake-clock/budget-read race, described and repaired below; not the cause of every screen notice failure. |
| `timeout_compaction_never_reuses_the_disabled_winners_cached_row` | Runs 47657764018 through 47700073893; timeout waiting for surviving B plus notice. #5690 preserves failing screens with two `BETA-REPLACEMENT` rows but no failure/abandonment notice. | Established historical missing-notice path, repaired by #5693. The whole file is not thereby fixed. |
| `renderer_timeout_switches_off_with_one_extension_notice` | Run 47721064742, screen wait expired. | In the timeout-notice family; **the particular sighting's cause is unknown** without its full screen/event capture. Do not infer it merely from its neighbour. |
| `reload_rebuilds_a_timed_out_vm_from_changed_source` | Runs 47724534977, 47729310124, 47741634236, wait at old line 390. | **Unknown** for these individual captures; need which phase and whether the timeout notice, reload or new renderer was missing. |
| `abandoned_session_command_notice_is_visible` | Runs 49209911988 and 51448598558; command pane remains, no `extension_abandoned` notice after 40 s. [NO-REPRO report](https://github.com/aakshintala/fiber/issues/5668#issuecomment-7750970936) records 30 Linux passes, not a macOS explanation. | **Unknown**, and the current unresolved part. Needs command admission/completion, abandonment event, terminal delivery and redraw state to decide where the notice disappears. |

Code read: `crates/main/src/tui_extensions_tests.rs:631–738` holds the builtin,
advances 50 ms, releases it, and waits for a result. The worker wait in
`crates/main/src/tui_vm_thread.rs:425–444` converts its one fake-clock budget
read into a wall-clock channel wait. Before #5776 there was no release handshake
ordering those operations. The [cause report](https://github.com/aakshintala/fiber/issues/5668#issuecomment-7483336743)
explains the two interleavings; `9bb1db3d6` installs the handshake.

The screen tests are in `crates/main/tests/extension_host/tui_extensions.rs`:
lines 279–303 require both replacement rows and notice, 306–331 run `/spin`
through a non-returning finalizer, 388 onward check renderer timeout, 435 onward
check reload. A session command and a TUI renderer execute in different paths.
Proposed repair for the remaining command case: repair the first missing link
from command admission through notice drawing, once captured; neither a fake
clock handshake nor a larger screen wait is justified by the present evidence.

### t-1644 / [#6044](https://github.com/aakshintala/fiber/issues/6044) and t-2238 / [#6651](https://github.com/aakshintala/fiber/issues/6651): reopened history

Tests `a_stashed_session_left_and_page_up_cannot_clear_a_pending_reopen` and
`a_reopen_ends_the_history_wait_at_the_opening_window` call
`reopened_history(true)` and `reopened_history(false)` respectively
(`crates/tui/src/event_loop/attach_tests.rs:2481–2489`). The shared helper stages
a late empty history answer, a reopen, replay draining and PageDown keys;
lines 2389–2477 show its wire-read, page-zero and subsequent-history waits.

#6651 records macOS run 51908816855 at `77449f68ec12`, old line 2443:
“waited until the deadline for page 0 before the keys.” Its job log contains a
stack sample, but that sample is not supplied in the ticket. #6044 has no
failing run in its body; its later triage records a December 12 filing.

**Both current causes unknown; shared helper is proved, shared cause is not.**
The [latest corrective triage](https://github.com/aakshintala/fiber/issues/6044#issuecomment-7750620166)
rejects the plan's assertion that November's #4508 fixed the December failure.
Fifty Linux passes do not explain macOS. #5907 changes a different test area.

Need the macOS stack from run 51908816855 and, for #6044, a failing run/commit
with its exact wait. Preserve the last wire handout count, initial and later
history requests, whether the loop consumed the queued PageDown, and the
`install_page_zero` observation. Repair a shared lost transition only if those
captures show it. Do not propose another independent-deadline repair: the
helper already has them.

### t-2023 / [#6571](https://github.com/aakshintala/fiber/issues/6571): reload

Test `reload_replaces_restarts_starts_and_drops_mcp_servers`, in
`crates/main/tests/session_turns/reload.rs:1171–1290`, starts several MCP servers,
kills one, changes the configuration, sends reload and waits for its preamble.
Run 51248649166 timed out waiting for `fiber_started`, with an empty session
log; run 51340973665 timed out waiting for the reload preamble, with only startup
`session_status`. These are different phases. The nearby `SendError` is reported
as secondary, after its session is gone.

**Cause unknown.** #3093 closed when diagnostic #6555 merged as
`9e9591660c73cdf381eb15af2c134038aea0b8b0`, not when a cause was fixed. #6571
explicitly continues it. Need the stuck Fiber child's stack on a commit containing
that diagnostic; a stack of only the test's receiver is insufficient. Repair
what the child's stack proves. Thirty Linux passes neither settle the macOS
hang nor make this a duplicate of #2879.

### t-2206 / [#6634](https://github.com/aakshintala/fiber/issues/6634) and t-2331 / [#6706](https://github.com/aakshintala/fiber/issues/6706): Databricks package

Test `databricks::first_party_databricks_package_cases_succeed` hit the 40 s
`run_to_exit` guard in local macOS checks at `68d45955451e` and
`e2b583b2d59a`; [comment 8083540672](https://github.com/aakshintala/fiber/issues/6634#issuecomment-8083540672)
records the two sightings. t-2331 names additional local check jobs 33156,
33291, 33445, 33578, 33635, 33433 and 34021. The diagnostic ticket says all
45 cases run inside one wait; reported passing durations are 7 s alone and
9–15 s in suite runs. An instrumented pass in t-2206 was 9.71 s, not a failure
capture.

**Cause unknown.** `crates/main/tests/providers/databricks.rs:1776–1797` only
starts `fiber extension test providers/databricks` and asserts its exit.
`crates/main/tests/support/mod.rs:2682–2729` waits on `wait_with_output` and
checks its group; that result does not identify a stalled case or descriptor.

t-2331 is the existing evidence work: timestamp case output and capture child,
descendants, threads/waits and Linux pressure before kill. It is not a second
root-cause ticket. Need its first failure capture; repair a particular case,
child wait or pipe holder only if identified. A long collection under one bound
is not proof that increasing the bound fixes the defect.

### t-2212 / [#6292](https://github.com/aakshintala/fiber/issues/6292): stopped terminal

Tests `fiber_stop_during_an_active_turn_waits_for_a_prompt` and
`fiber_stop_with_an_open_approval_waits_for_a_prompt` have missed the final stop
banner or failed “the hub stays stopped.” Runs 50470143050 and 50503826770 show
the latter; 50697571756 shows the active-turn banner miss. The reopened body
records another active-turn failure at `a0fe4223cb797c13dcdaf2537e866f0a5eabfe95`,
which contains old repair `9c6e6671`: the turn was interrupted, the draft
remained, and leak scan found a hub.

**Cause unknown.** A leaked hub might be the old hub or a replacement, requiring
different repairs. Thirty passes without added load did not establish the old
fix; the [reopening](https://github.com/aakshintala/fiber/issues/6292#issuecomment-8084139202)
says so. Current `crates/main/tests/screens/stopped_terminal.rs:300–390` waits for
the stopped banner and then checks socket disappearance, before the explicit
resume. Diagnostic commit `d788bb913` (#6810), immediately below the read commit,
adds hub-start attribution and stopped-terminal reporting; it does not claim a
causal fix.

Need that diagnostic's first failing capture: pid and starter of the leaked hub,
the terminal's stop/EOF/reconnect observations and their ordering. If the terminal
autostarts a replacement without a prompt, repair that transition; if the old
hub never exits, repair its shutdown. Do not choose between them from leak scan.

### t-2237 / [#6650](https://github.com/aakshintala/fiber/issues/6650) and internal t-2273: keeper group

Test `keeper_child::tests::keeper_without_a_session_directory_leaves_adopted_jobs_running`
failed on Linux arm64 in run 51908816855, job 160490943108, at `77449f68ec12`:
“the test reaps its shell job.” Current
`crates/main/src/keeper_child_tests.rs:2094–2123` deliberately leaves an adopted
job alive but expects the separate in-flight call group to empty;
`assert_test_group_empty` at lines 1495–1500 gives that group 10 s.

**Cause unknown.** Group existence alone does not tell a live process from an
unreaped zombie. t-2273 records 30 isolated and 330 module iterations on Linux
x86_64 without reproducing it, not an arm64 explanation. It is the capture
work for this same failure, not a duplicate cause ticket. Its requested pid,
parent pid, state and command for each remaining member, before cleanup, is the
missing evidence. Repair either the live-process stop/reap path or zombie
ownership once that record chooses it; do not conflate this intentionally live
adopted job with the group the assertion actually checks.

### t-2272 / [#6667](https://github.com/aakshintala/fiber/issues/6667) and t-2332 / [#6707](https://github.com/aakshintala/fiber/issues/6707): keeper connection

Test `keeper::tests::dropping_the_host_sends_no_shutdown_to_a_retained_keeper`
failed in a macOS local check at `f80a27730f0f`: connection still open after
10 s. t-2332 reports 22 loaded passes without reproduction.

**Cause unknown.** `crates/main/src/keeper_tests.rs:1009–1018` retains the keeper,
drops the host and reads to EOF without a shutdown message. `rest_of` at
235–247 clones the read endpoint and waits for `read_to_string` on a thread.
`crates/main/src/keeper.rs:959–981` deliberately suppresses shutdown on a kept
attachment. Neither fact identifies the unexpected holder of the other end.

t-2332 captures the same incident: macOS socket endpoint holders (`lsof -U`),
host references and thread stacks before cleanup. Need the actual holder to
choose a reference/close-lifetime fix versus descriptor inheritance. The
source-audit issue #6567 is a plausible mechanism, **not evidence that it
caused this occurrence**.

### t-2274 / [#6671](https://github.com/aakshintala/fiber/issues/6671): grouped-notice journey

Test `lived_home_twenty_five_shadowed_notices_show_once_per_run`, release binary,
Linux x86_64, run 51941688741 at `d6c6f0bbad6f`: waited 40 s for “the focus
moved”; 36 other journeys passed.

**Cause unknown.** `crates/main/tests/main_journeys.rs:3442–3508` invokes
`focus_notice`; `crates/main/tests/support/pty.rs:538–568` sends a focus key and
then compares reversed cells across frames. At lines 564–567 the baseline is
read from the prior local `grid` after the write, and the predicate asks for a
changed inverse-cell set. That describes the observation, not proof of a lost
key, wrong baseline, vanished notice or missing redraw.

Need this run's screen/journey capture and input/frame marks through the failed
focus step, including which control held focus and whether the notice remained.
Repair the proven focus/observation edge. Do not change the keyboard walk to
blind retries or enlarge the guard.

### t-2465 / [#6785](https://github.com/aakshintala/fiber/issues/6785): SIGTERM during MCP startup

Test `shutdown::sigterm_while_an_mcp_server_starts_sends_it_sigterm` failed in a
local check at `3bc11ea6ccf4510954caf612c041c7e3ada024b9` for t-2284 and passed
on retry. The ticket supplies **no panic or failed assertion**.

**Cause unknown**, including which wait or assertion failed. Current
`crates/main/tests/hub_daemon/shutdown.rs:816–909` arms the shell trap, waits
for readiness and the FIFO writer, sends TERM, checks exit 143, no event/session
output, no model request and the `term` marker. Its comment discusses an old
foreground-read signal window; that is not a capture of this sighting.

Need t-2284's failed local-check output for this commit: the panic, stderr,
leftover-log dump, group state and marker. `yard events t-2465` identifies
historical jobs 34138 and 35364 as the missing failure output; its prior diagnosis
could not access them. Distinguish a missing TERM trap from a startup/exit/cleanup
failure before proposing any fixture or product fix.

### t-2484 / [#6801](https://github.com/aakshintala/fiber/issues/6801): lockfile self-test

`scripts/test-session-search-lockfile` intermittently failed copying `.git/objects`
on macOS: “unable to copy extended attributes … No such file or directory,”
then `scripts/check: FAIL (exit 1)`. Local check jobs: 35520, 35366, 35396,
35439 and 35464. These are script failures, not Rust assertion failures.

**Cause unknown at the read commit; maintenance is the documented hypothesis.**
`scripts/test-session-search-lockfile:34–46` initializes and commits the whole
scratch tree, then copies it with `cp -R`, with no local automatic-maintenance
disable. Loose objects disappearing during that copy fit maintenance, but the
errors alone do not name the remover. Need the commit's maintenance trace and
copy error together. If confirmed, disable `gc.auto` and `maintenance.auto` for
that temporary repository before its commit. Public PR #6809 claims that repair
on another branch; it is not in the code read here and is not treated as a
merged fix.

### t-2177 / [#6618](https://github.com/aakshintala/fiber/issues/6618): evidence tools

Not a new intermittent Fiber failure. The ticket lists five source-audit findings:
ambiguous `-p log`, ignored `hub_service` not selected/setup, ptrace setup failing
without Yama, gdb self-sampling blocked by its output pipe, and Harbor adapter
calls missing `logs_dir`. Its contract explicitly requires proving each before
changing it.

The read code still passes an unqualified package through
`xtask/src/loaded_runs.rs:69–78,170–175,210–220`, with no `--run-ignored` in that
nextest call. `crates/support/src/deadline.rs:257–292` attaches gdb and asks for
all thread stacks; this is evidence-tool plumbing, not a stack of an affected
Fiber process. The other findings are ticket claims requiring their own
platform/adapter checks; they are not established causes of any flake above.

Use this existing ticket for those individual repairs, not a broad “flakes are
the sampler” conclusion. No listed flake can be called fixed merely because
the loaded-run or diagnostic command becomes usable.

## Fixed, duplicate and falsely fixed records

| Record | Proof read | What may be concluded |
|---|---|---|
| #3201 | Closed issue plus #2879 comment 6390516845; both fail `answer("c_close")` with `[]`, both use `job_session`. | Explicit tracker duplicate of #2879. The underlying cause remains unproved by those excerpts. |
| #3093 → #6571 | #3093's diagnostic-only body; commit `9e9591660`; #6571 explicitly continues the unknown hang. | Administrative closure, not a flake fix. Keep the current cause open. |
| Renderer unit part of #5668 | Cause comment 7483336743; `git show 9bb1db3d6 -- crates/main/src/tui_extensions_tests.rs`; current builtin release handshake. | That specific fake-clock ordering gap is repaired by #5776. No inference about later session-command notices. |
| Renderer notice defect #5690 | Preserved failing replacement-without-notice screens; `af3d703a4` (#5693) changes `Composite::failure` to queue `extension_failed` on `TuiTimeout`. | An identified missing-notice path has a product repair. It is distinct from the unit wait and `/spin` command path. |
| Attach boundary #5868 | Closed issue's offset analysis; `5d5ec8f46` (#5872); current test keeps the `ready()` mark instead of reading a later output length. | Observation-boundary repair is present. It does not prove a missing session row was repaired. |
| Finished attention #6189, split from #4318 | Closed #6189 preserves the three later failures and explains the best-effort broadcast; `33c6ec7b6a6c0c1a349ec807dfe6a0e66522dc7d` (#6559) adds the attached-title wait before release. | Specific attachment-before-event repair is present. Later sighting dates must be compared with this fix, not only #6191. No new loaded-run claim is made here. |
| Reopened-history old deadline pattern | `3f24114605ea3161ac3c91d96d8b113c25b3f987` (#4508) adds drain observation and a fresh later-history deadline; current helper retains both. | Historical pattern repaired, **not** proof #6044/#6651 are fixed. Corrective triage 7750620166 rejects that conclusion. |
| #3436 | Closed issue's original `set_read_timeout` error 22 in `the_raise_is_written_after_the_frame_draws`. | Same file family, different test/operation from reopened history. Not duplicate proof for either open reopen ticket. |
| Delegate timeline #6018 | `f979aebea`; `run.rs:356–404`; `zero_wake_storm_coalesces_and_keeps_surrounding_events` at `run_tests.rs:864` onward. | Capture-loss repair is present; the underlying runner-report timeout remains unknown. |
| Watcher drain #6416 | Closed issue locates unbounded idle drain after exit; `55c2f7724` (#6429) is the abandonment repair. RULING-3508-2 excludes it for the no-`fiber_exited` sighting. | Separate repaired product defect, not closure proof for #3508. |
| Stopped terminal old repair | #6292 reopening explicitly names a failure on a descendant of `9c6e6671`; current diagnostic #6810 adds attribution. | The old repair is insufficient. New diagnostics are not a fix. |

The renderer handshake and reopened-history repairs were checked with
`git merge-base --is-ancestor <fix> HEAD`; both returned success. Other named
repairs were read in local history and compared with their current call sites.
No clean run from another platform is substituted for the missing causal proof.

## Not additional flake causes

- t-2019 / [#6567](https://github.com/aakshintala/fiber/issues/6567) is a source-audited
  macOS close-on-exec gap, explicitly with no sighting. `support::spawn` serializes
  `Command::spawn`, but `crates/main/src/keeper.rs:327` creates a socket pair
  outside it. This warrants its own repair and makes descriptor-holder capture
  useful; it does not establish the cause of #6667, #3508 or a startup hang.
- t-2254 / [#6658](https://github.com/aakshintala/fiber/issues/6658) is a model-catalog
  update broken by withdrawal of SubQ Savant, with a named missing-model unwrap
  in run 51887994130. That is input drift, not a retry-passing concurrency flake.
- t-1610 / [#3210](https://github.com/aakshintala/fiber/issues/3210) only names a
  backstop failure at `93235d1eaa55638535ddde0d66a5d92238af310f`, run 39897155306.
  No test, retry pass or panic is supplied. There is no evidence to count it as
  an additional flaky test or assign a cause. Its failed-test block would be
  needed to reclassify it.

## Review checks for this report

This is a read-only research result, not a performance or flake experiment.
No tests were added, changed, skipped or deleted. The ticket forbids builds and
tests; `scripts/check-docs` invokes Cargo, so it was not run either. Review can
compare the census counts, ticket/issue pairs and linked captures, then use
`git diff --no-index --check /dev/null research/open-flaky-tests/README.md`
for the new, untracked report and verify that only this report is added.
Unknown causes and missing logs are intentional findings, not assertions that
the corresponding tests are sound.
