# A much smaller test set for the agent loop

**Of faults caught by the original set, the smaller set misses 92 of 164
breaking edits (56.1%), 35 in a dangerous part; and 17 of 20 past
bugs (85%), 9 in a dangerous part.**

The question: if `crates/loop` had about one line of test per line of product
code, which faults would the tests stop catching?

This directory holds the fixed candidate set, its measurement against 20 past
fixes, and the scripts. The set was fixed first so that no result could shape
it, and it did not change while measuring.

Base commit: `9584cbfc0e054c56d2a74dab78918cb037e532b4`. Nothing under
`crates/` changes: the set is `kept-tests.txt`, the list of kept tests, and
`cut.py`, which rebuilds the set from the base commit. The git tree hash of the
rebuilt `crates/loop` is `18844d949c96bcb2630ffe3a3a4bfef3a6dd750e`.

## Counts

| Lines, `crates/loop` | Base | Smaller set |
| --- | ---: | ---: |
| Product | 25,961 | 25,961 |
| Unit tests | 85,465 | 5,763 |
| Integration tests | 74,369 | 17,453 |
| Shared test helpers and jigs | 6,142 | 2,020 |
| All test code | 165,976 | 25,236 |
| Test lines per product line | 6.39 | 0.97 |

The base has 3,579 `#[test]` functions (2,369 under `src/`, 1,210 under
`tests/`). The smaller set has 255 (64 and 191), and all of them pass.

## Counting method

`count.py` counts both trees the same way. A line counts when it holds anything
but whitespace outside a comment, so blank lines, comment lines and doc comments
are left out. Test lines are:

- every `.rs` file under `tests/` and `examples/` (the jigs);
- under `src/`, every `tests.rs`, `*_tests.rs` and `test_world.rs`;
- in any other `src/` file, what `#[cfg(test)]` gates: inline test modules and
  the hooks tests use.

Product lines are the other lines under `src/`. Not counted on either side: data
files (test fixtures, `proptest-regressions`, `prompt/`), and helpers in other
crates such as `fakes-contract`.

## The keep-or-drop rule

It names no file of this crate, so it can be used on another one.

1. Set the cap first: test lines, helpers included, at most the product lines.
2. Drop tests of test tooling (jigs, evaluation harnesses) with their helpers.
3. Keep a test only when it shows something a user or a calling crate can see:
   a command's answer, what is written to the log, what a model or reviewer is
   sent, what runs or is refused, an exit status.
4. Spend the most on what is dangerous to get wrong: permissions and the command
   reviewer, saved sessions and resume, crashes and cancelling. There, keep one
   test for each distinct way of failing (deny, allow, ask, fail closed; each
   kind of interrupted log).
5. Elsewhere keep one main-path test for a feature, or none when the feature is
   minor and its failure would be seen at once and lose nothing.
6. Where two tests show the same behaviour, keep the one through the public API.
   Keep a unit test where no public-API test shows the behaviour, or where the
   rule is a security decision table.
7. Drop variants of one rule: boundary values, output shapes, wording of
   messages and prompts, internal bookkeeping, timing records.
8. If the count is over the cap, drop from step 5 first, starting with the files
   whose fixtures cost the most lines per test kept.
9. Fix the list before any mutant or past-bug result exists, and do not change it
   after.

## How this set was chosen

- Tests were judged from their names, their file and what that file covers, not
  by reading every body. A name that misdescribes its test would be misjudged.
- `kept-tests.txt` lists every kept test by file. Every other test is dropped.
- No test was merged or rewritten.
- The first list came to 1.10 lines per product line. Tests were then dropped
  under step 8 until it came to 0.99. No breaking edit or past bug had been run.
  `cut.py` then removed more unused helpers, which gives 0.97; the list of kept
  tests did not change.
- Some areas keep no integration test, among them notes, naming, warming, quota
  notices, server prompts, skills sent again, late extensions, reload, status
  and tool search. A few of these keep a unit test.

## Breaking edits

[Run 52027227484](https://github.com/aakshintala/fiber/actions/runs/52027227484),
on the last head of [PR 6765](https://github.com/aakshintala/fiber/pull/6765)
(`612337cae874c5a0f91d7da3b48feaaa0692e1ae`), finished with all 16 shards
passing. The fixed sample draws 200 edits from the original list; edits are
paired using `sample.json` IDs, not outcome ordering. All 200 have both
results and a match; no IDs are missing or unmatched. The paired edits and
outcomes are saved in [breaking.tsv](results/breaking.tsv). The raw sample,
draw, mutant lists, times and per-shard outcomes are kept on branch
`data/t-2281-run-52027227484` of `aakshintala/fiber`, commit `c8881435d1d2`,
under `research/loop-test-cut/results/breaking/`. Logs, diffs and
`smaller-loop.tar` were only in GitHub's artifacts, which expire.

| Paired outcome | Edits |
| --- | ---: |
| Caught by both | 72 |
| Original only | 92 |
| Smaller only | 0 |
| Neither | 0 |
| Original timed out, smaller caught | 1 |
| Did not build in either set | 35 |

The four comparable rows have 164 edits. The timeout is not treated as a
miss or a catch by the original. Marginal totals agree with the handoff:
original 164 caught, 0 missed, 1 timeout, 35 unviable; smaller 73 caught,
92 missed, 0 timeout, 35 unviable. The timeout's sample ID is 164.

The following lists every original-only edit, using original-tree file and
line. A dangerous part is permissions and command review, saved sessions and
resume (including rewind and compaction), or crashes and cancelling. This is
an area classification, not a claim that each edit causes serious harm.
Other edits are classified by whether their affected behavior is visible to a
person or a caller; internal bookkeeping is neither. Borderline edits are
judged by the behavior of the edited function, not its filename alone.

### Dangerous part (35)

| ID | Original edit, under `crates/loop/src/` |
| ---: | --- |
| 3 | `deliveries.rs:598:13: replace \|\| with && in read_external` |
| 6 | `reviewer/selection.rs:64:17: replace += with *= in dropped_oldest` |
| 7 | `compaction.rs:637:59: replace && with \|\| in Loop::run_person_compaction` |
| 12 | `rewind.rs:522:55: replace > with < in changes` |
| 17 | `compaction.rs:464:9: replace Loop::poll_background -> Result<(), Error> with Ok(())` |
| 30 | `compaction.rs:84:47: replace * with + in trigger_at` |
| 32 | `compaction/note.rs:705:10: delete ! in Loop::compaction_call_note` |
| 34 | `compaction/note.rs:689:25: replace == with != in Loop::compaction_call_note` |
| 41 | `calls.rs:343:9: replace Loop::write_taken_raw -> Result<(), Error> with Ok(())` |
| 43 | `deliveries.rs:154:22: replace && with \|\| in changed_by_of` |
| 46 | `step.rs:375:26: delete ! in Loop::record` |
| 47 | `rewind/summary.rs:73:33: replace == with != in Loop::summarise` |
| 48 | `compaction.rs:141:25: replace != with == in BackgroundCoverage::tail_for` |
| 53 | `reviewer/selection.rs:244:91: replace <= with > in Loop::reviewer_compaction` |
| 82 | `compaction.rs:555:13: replace \|\| with && in Loop::take_background_note` |
| 88 | `resume.rs:835:13: delete match arm Ok(Some(Event::SessionStarted(started))) in Loop::settle_worktree` |
| 91 | `rewind/command.rs:385:49: replace > with == in boundary` |
| 97 | `rewind.rs:261:40: replace \|\| with && in Loop::rewound_with_worktree` |
| 103 | `compaction/carry.rs:482:60: replace == with != in Carry::loaded` |
| 110 | `calls.rs:287:65: replace == with != in Loop::write_call_settle` |
| 111 | `reviewer/shown.rs:446:52: replace match guard previous.seq == key.seq with true in Reviewed::person_pairs` |
| 113 | `rewind/workspace.rs:181:5: replace is_same_folder -> bool with false` |
| 129 | `rewind/workspace.rs:156:37: replace \|\| with && in resolve` |
| 134 | `compaction.rs:821:9: replace Loop::refuse -> Option<String> with Some(String::new())` |
| 135 | `compaction.rs:508:9: replace Loop::invalidate_background_note with ()` |
| 142 | `cancel.rs:68:9: delete match arm 1 in decode_shutdown` |
| 143 | `inbox.rs:931:38: replace match guard self.compaction.carry.owned(&notice.completed.job_id.0) with true in Loop::admit_running` |
| 151 | `inbox.rs:770:9: replace Loop::record_extension_exec -> Result<(), Error> with Ok(())` |
| 159 | `rewind/command.rs:302:52: replace > with >= in point_for` |
| 161 | `history.rs:242:5: replace file_seen -> Option<(PathBuf, u64)> with Some((Default::default(), 0))` |
| 166 | `reviewer/shown.rs:122:9: replace PendingAsks::break_links with ()` |
| 167 | `asking.rs:260:9: replace Release::add_cancel with ()` |
| 183 | `history.rs:359:37: replace += with *= in fold_line` |
| 186 | `cancel.rs:214:9: replace TurnCancel::disarm -> bool with false` |
| 192 | `reviewer.rs:1264:64: replace && with \|\| in Loop::reviewer_deny` |

### Visible to a user (42)

| ID | Original edit, under `crates/loop/src/` |
| ---: | --- |
| 1 | `status.rs:606:31: replace && with \|\| in Fold::apply` |
| 2 | `notes.rs:30:9: replace Loop::take_notes -> Result<(), Error> with Ok(())` |
| 8 | `skills.rs:312:18: replace == with != in read_place` |
| 16 | `jobs.rs:751:5: replace pending_text -> String with "xyzzy".into()` |
| 21 | `status.rs:1445:5: replace driver_git -> Option<contract::events::PersonGit> with None` |
| 23 | `jobs.rs:213:9: replace Loop::notify_pending -> bool with true` |
| 31 | `skills.rs:591:5: replace entry -> String with String::new()` |
| 37 | `inbox.rs:356:9: replace Loop::ending -> Result<Option<TurnInput>, Error> with Ok(None)` |
| 42 | `skill_header.rs:241:25: replace \|\| with && in closed` |
| 45 | `inner_calls.rs:239:27: replace match guard uncapped.bound().end == 0 with false in uncap_head_only` |
| 50 | `skill_header.rs:500:78: replace == with != in FlowParser<'a>::plain_node` |
| 52 | `skill_set.rs:518:9: replace SkillSet::read_disabled -> Option<Result<Vec<String>, Notice>> with None` |
| 56 | `status.rs:417:33: replace == with != in Fold::apply` |
| 61 | `status.rs:439:31: delete ! in Fold::apply` |
| 63 | `interactions.rs:118:26: replace \|\| with && in Loop::interactions_unanswerable` |
| 65 | `skill_header.rs:353:42: replace == with != in without_comment` |
| 70 | `skill_header.rs:298:28: delete ! in plain` |
| 79 | `inbox/session_message.rs:200:9: replace Loop::holds_message -> bool with false` |
| 81 | `naming.rs:118:9: replace Loop::take_name -> Result<(), Error> with Ok(())` |
| 83 | `skill_header.rs:525:36: replace && with \|\| in FlowParser<'a>::quoted` |
| 96 | `status.rs:923:36: delete ! in call_step` |
| 98 | `conversation.rs:897:12: delete ! in result_of` |
| 108 | `inner_calls.rs:272:42: replace \|\| with && in crate::Loop::run_alone` |
| 116 | `turn.rs:606:39: replace != with == in Loop::invalidate_sandbox` |
| 119 | `quota_notice.rs:117:67: replace / with * in Fired::judge` |
| 122 | `inbox/queue.rs:43:58: replace > with < in Queue::pending` |
| 124 | `notes.rs:308:5: replace is_allowed_redirect -> bool with true` |
| 125 | `turn.rs:468:9: replace Loop::publish_completion_rows with ()` |
| 138 | `inbox.rs:270:21: replace > with < in Loop::wait_for_turn` |
| 145 | `skill_header.rs:303:62: replace \|\| with && in plain` |
| 147 | `skills.rs:458:5: replace split_command -> Option<(&str, &str)> with Some(("xyzzy", ""))` |
| 148 | `retry.rs:166:36: delete ! in crate::Loop::attempt` |
| 149 | `skill_header.rs:427:9: replace \|\| with && in is_number` |
| 155 | `schema.rs:463:42: replace != with == in single_type` |
| 160 | `prompt.rs:266:5: replace present -> Option<String> with None` |
| 165 | `turn.rs:492:9: replace Loop::publish_compaction_rows with ()` |
| 168 | `skills.rs:680:36: replace += with -= in size_notice` |
| 169 | `notes.rs:347:72: replace == with != in render_group` |
| 171 | `inbox.rs:1166:13: replace && with \|\| in drop_piece` |
| 177 | `skills.rs:419:5: replace ignored_entry_names -> Vec<std::ffi::OsString> with vec![]` |
| 179 | `conversation.rs:619:41: replace match guard !added.inherited with true in render` |
| 191 | `process.rs:145:50: replace != with == in Summary::observe` |

### Neither (15)

| ID | Original edit, under `crates/loop/src/` |
| ---: | --- |
| 26 | `notes.rs:232:5: replace tally_reason -> Option<&'static str> with Some("")` |
| 29 | `notes.rs:274:5: replace entry_subcommand -> Option<&str> with Some("")` |
| 38 | `changes.rs:335:9: replace State::extension_of -> Option<&str> with Some("xyzzy")` |
| 49 | `conversation.rs:619:41: replace match guard !added.inherited with false in render` |
| 62 | `caps.rs:96:9: replace <impl Tool for Capped>::guidelines -> Option<String> with Some(String::new())` |
| 66 | `hooks.rs:430:50: replace > with < in Loop::shape_spilled` |
| 72 | `hooks.rs:678:5: replace without_matches -> Option<Value> with Some(Default::default())` |
| 89 | `hooks.rs:685:5: replace kept_ranges -> Vec<[u64; 2]> with vec![[0; 2]]` |
| 114 | `warm.rs:125:5: replace lifetime_ms -> u64 with 0` |
| 117 | `changes.rs:353:9: replace State::track_added with ()` |
| 127 | `warm.rs:60:9: replace Warming::take_stopped -> Option<Instant> with None` |
| 130 | `warm.rs:178:54: replace >= with < in Loop::refresh` |
| 137 | `quota_notice.rs:32:9: replace Fired::fold with ()` |
| 156 | `usage.rs:538:9: replace Tripwire::claim -> bool with true` |
| 200 | `usage.rs:490:9: replace Tripwire::apply -> bool with true` |

## Past bugs

Each fix's product change under `crates/loop/src` was reversed alone on the
base commit, in both trees, with test files and test modules left as they are.
Both sets then ran only the tests of `crates/loop`: 3,578 original and 255
smaller tests. A fault counts as caught when a failing test fails again in a
second run of that test alone. No test failed once and then passed.

| Of 20 faults | Count |
| --- | ---: |
| Caught by both | 3 |
| Caught by the original set only | 17 |
| Caught by the smaller set only | 0 |
| Caught by neither | 0 |

The dangerous parts are permissions and the command reviewer, saved sessions
and resume, and crashes and cancelling. A fault is sorted by the part of Fiber
it is in, not by how much harm it would do: `2358cc25f`, for one, changes only
a notice.

| Caught by the original set only | Count |
| --- | ---: |
| Dangerous part | 9 |
| Visible to a user | 8 |
| Neither | 0 |

### User consequences of past bugs

These groups use the linked issue and PR for each fix, not the area-based
danger classification above. Real harm includes incorrect information or lost
context; stuck means progress is blocked or a request fails; minor means a
notice or presentation problem with a workaround. Where consequences overlap,
real harm takes precedence, then stuck, then minor. They describe the reported
fault, not every possible effect of reversing the fix. All 20 were caught by
the original set.

| User consequence | Fixes (commit prefix; * caught by both) | Smaller misses / original catches |
| --- | --- | ---: |
| Real harm (including untrue) | `05b03a286`, `0b2ed840a`, `53ca826c1`, `560e562de`, `5948f6e0a`, `7a5a97ca7`, `8bf7144b7`, `904536530`, `997a0759a`, `9b3142e63` *, `a5d5869d7`, `dfce9db9f` * | 10/12 (83.3%) |
| Stuck | `6d9b71f48`, `85844483b`, `8dbc73ba0` *, `ee713baf6` | 3/4 (75.0%) |
| Minor | `0678694ec`, `2358cc25f`, `7cbb32c3a`, `d2b18fd1d` | 4/4 (100.0%) |
| Nothing a user could notice | None | 0/0 (not defined) |

Issue and PR references for each fix are recorded in [the evidence index](results/README.md#past-bug-sources).

Line numbers are the base lines the reversal changes.

### Missed, dangerous part

| Fix | What the fault breaks | File and line on the base, under `crates/loop/src/` | Original tests failing |
| --- | --- | --- | ---: |
| `a5d5869d7` | Reviewer: an unreadable first stage goes to the second stage | `calls.rs`:1194, 1433-1435, 1437-1450; `reviewer.rs`:347, 425, 442, 580, 1089-1090 | 3 |
| `6d9b71f48` | Reviewer: prose verdicts on auto-only routes | `reviewer.rs`:952-955; `reviewer/answer.rs`:3-6, 14-16, 74-75, 78-80, 82, 141-144, 153-157 | 4 |
| `5948f6e0a` | Compaction: the note from a compact call is kept through compaction and resume | `caps.rs`:103-106; `compaction.rs`:52-59, 517, 553, 555, 559-564; `compaction/carry.rs`:515-518, 521-533; `compaction/note.rs`:9-10, 207-217, 505-511, 649-658, 670, 677-705, 709, 716, 719-741, 743-745 | 8 |
| `560e562de` | Reviewer: a failed review tells the agent the call was blocked | `reviewer.rs`:627, 673-678, 680, 715-717, 720, 1246, 1253, 1279, 1633-1648, 1652-1657 | 4 |
| `8bf7144b7` | Reviewer and resume: branches a delegate created are reported | `resume.rs`:806-809; `reviewer/shown.rs`:7, 390, 392, 394-402, 405-413 | 5 |
| `2358cc25f` | Reviewer: the notice names a reviewer model that fails to resolve | `reviewer.rs`:1363-1366, 1373-1375 | 2 |
| `53ca826c1` | Saved sessions: delivery artifacts are private files | `deliveries.rs`:195-196 | 1 |
| `904536530` | Resume keeps the session's thinking level | `history.rs`:545; `resume.rs`:93-96 | 6 |
| `7a5a97ca7` | Reviewer: a `|` in a branch name cannot spoof its upstream | `status.rs`:1475, 1484, 1511 | 1 |

### Missed, visible to a user

| Fix | What the fault breaks | File and line on the base, under `crates/loop/src/` | Original tests failing |
| --- | --- | --- | ---: |
| `0b2ed840a` | A malformed skill header is rejected with a notice | `skill_header.rs`:16, 23-24, 26, 28, 32-40, 129, 133, 136-151, 161, 180-181, 183-194, 290-329, 338-554 | 15 |
| `ee713baf6` | Reasoning is dropped when a reload changes the tools | `turn.rs`:615-620 | 1 |
| `997a0759a` | A large subdirectory instruction file is sent as a stub | `changes.rs`:95-97, 143, 168-169, 213-214, 373, 522-526, 547, 556-557, 565-582 | 1 |
| `7cbb32c3a` | An over-window request fails before it is sent | `compaction.rs`:736 | 3 |
| `85844483b` | A switch to the reviewer model is allowed | `switch.rs`:189 | 3 |
| `d2b18fd1d` | An overlapping skill is listed once, as personal | `skills.rs`:135-142 | 1 |
| `05b03a286` | Inner tool calls get the whole shell output | `inner_calls.rs`:234-236, 237, 486-488 | 2 |
| `0678694ec` | Waiting on a finished job returns its output tail | `kept.rs`:6, 54-56 | 1 |

### Caught by both

| Fix | What the fault breaks | File and line on the base, under `crates/loop/src/` | Failing: original | Failing: smaller |
| --- | --- | --- | ---: | ---: |
| `dfce9db9f` | A queued model switch applies when a resumed turn ends | `resume.rs`:1263-1265 | 14 | 1 |
| `8dbc73ba0` | Network timeouts and TLS failures are retried | `retry.rs`:84-85; `reviewer.rs`:233-243 | 13 | 3 |
| `9b3142e63` | The model is told to check a cut-off call's effects | `conversation.rs`:31 | 5 | 3 |

## Breaking-edit baseline cost

| Unedited set | Tests | Build | Run |
| --- | ---: | ---: | ---: |
| Original | 3,578 | 69 s | 23 s |
| Smaller | 255 | 34 s | 5 s |

These are single wall-clock observations from the measurement workflow after
preparing the process-extension fake, not fully cold builds. The test counts
are from the handoff; the saved time files verify the times, not the counts.
The separate past-bug timings below use a different measurement.

## Cost

| | Original | Smaller |
| --- | ---: | ---: |
| Tests | 3,578 | 255 |
| Build from an empty target directory | 53.4 s | 35.2 s |
| Test run on the unchanged base | 9.5 s | 1.2 s |
| Rebuild after a reversal, median of 20 (range) | 18.1 s (8.9–32.8) | 9.5 s (5.0–16.5) |
| Test run with a fault, median of 20 (range) | 15.6 s (9.3–25.0) | 1.6 s (1.2–2.8) |

These are wall-clock or test-runner times inside a build slot on a shared
machine with other work running. The first two rows of times are one
observation each. The slot's build settings may reuse compiled dependencies, so
"empty target directory" is not a fully cold build. Build time is that of
`cargo nextest run -p loop --no-run`; run time is what the test report states.

## Which fixes were measured

Commits that touch `crates/loop/src` were taken newest first until 20 fixes
were measured. `results/unbuildable.tsv` lists the 125 passed over, each with
its reason:

| Reason | Commits |
| --- | ---: |
| No product change under `crates/loop/src` | 39 |
| Not a fix: a feature, refactor, cleanup or test-only change | 37 |
| The reversal does not apply cleanly | 25 |
| A set no longer builds without it | 16 |
| A changed hunk mixes product and test lines | 4 |
| Changes which processes are killed or signalled | 4 |

## What this shows and does not show

- Most fixes came with their own tests, so the original set was expected to
  catch nearly all of them, and it caught all 20. The share missed says how
  often the smaller set kept a test for a recently fixed fault. It does not say
  how many faults of other kinds either set would catch.
- 16 commits were skipped because a set no longer builds without them, since
  later code or tests depend on them; 25 more do not come out cleanly and 4 mix
  product and test lines in one hunk. The sample leans to small,
  self-contained fixes.
- "Not a fix" was judged from each commit's subject and description, without
  reading the issue it closes. A commit that changes processes being killed or
  signalled was judged from its diff, and never taken out.
- 20 faults is a small sample, weighted to the reviewer, which changed most
  recently. 85% is not a precise rate.
- A reversal restores old code next to newer code. It may not be exactly the
  fault that was once there.
- A failing test is counted as caught without reading why it failed.
- Breaking edits are syntactic mutations, not a random sample of real bugs.
  Some may be equivalent or fail for reasons unrelated to a realistic fault;
  neither a surviving edit nor a failing test establishes user harm. The
  sample is finite, and timeouts and non-building edits cannot be scored.
- Build logs, debug logs, diffs and the smaller-loop archive (558 MB total)
  were only in GitHub's artifacts, which expire; see [results](results/README.md).


## Repeating it

Rebuild the set in a throwaway copy of the base, count it and run it (run from
the repository root):

```sh
base=9584cbfc0e054c56d2a74dab78918cb037e532b4
notes=$PWD/research/loop-test-cut
tree=$(mktemp -d)
git archive "$base" | tar -x -C "$tree"
git -C "$tree" init -q
git -C "$tree" add -A
git -C "$tree" commit -qm base
python3 -I "$notes/cut.py" "$tree" "$notes/kept-tests.txt"
python3 -I "$notes/count.py" "$tree/crates/loop"
(cd "$tree" && cargo nextest run -p loop)
```

`cut.py` removes the unlisted tests, then the helpers the compiler reports as
unused. It prints the tree hash of the rebuilt `crates/loop` and exits non-zero
when it is not the one above.

The cut tree still compiles with some unused-code warnings, such as unused
fields, variants, imports and macros. Clippy was not run on it: it is never
merged.

### Repeating the comparison

Run these from the repository root, each inside one build slot
(`yard slot run`). `measure.py` needs `TMPDIR` set, and makes its two copies
and two separate build directories there, so start with a `TMPDIR` that holds
no `loop-2253-*` directory. `setup` prints the smaller set's tree hash: compare
it with the one above. `fix` skips commits already listed in `results/`, so
move those tables aside first:

```sh
mkdir "$TMPDIR/loop-results-before"
mv research/loop-test-cut/results/*.tsv "$TMPDIR/loop-results-before/"
python3 -I research/loop-test-cut/measure.py setup
python3 -I research/loop-test-cut/measure.py baseline
python3 -I research/loop-test-cut/measure.py fix a5d5869d7 6d9b71f48 5948f6e0a 560e562de 8bf7144b7 2358cc25f \
    0b2ed840a ee713baf6 997a0759a dfce9db9f 7cbb32c3a 85844483b \
    53ca826c1 8dbc73ba0 904536530 7a5a97ca7 d2b18fd1d 05b03a286 \
    0678694ec 9b3142e63
```

`fix` takes `--stop-after <seconds>` to start no further fix after that time,
so a long run can be split across several slots. Never give it a commit that
changes which process or process group is signalled or killed.

### Repeating the breaking-edit run

Use `.github/workflows/loop-test-sample.yml` in CI with the checked-in request
(base `9584cbfc0e054c56d2a74dab78918cb037e532b4`, seed 2280, 200 edits).
The workflow lists both trees, draws once, checks the smaller tree hash, runs
both unedited sets and distributes the sample across 16 shards. It uses
cargo-mutants 27.1.0, nextest and a 120-second timeout per edit. A new run
is not the historical measurement reported here.
