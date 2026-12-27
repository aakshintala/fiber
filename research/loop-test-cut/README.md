# A much smaller test set for the agent loop

**The smaller set misses 17 of the 20 past faults the original tests catch
(85%). 9 of the 17 are in a dangerous part. Breaking edits are not measured
yet.**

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
- Breaking edits (`cargo mutants`) are not measured. They run in CI only
  (`docs/workflow.md`, "The gate"), in follow-up tickets.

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
