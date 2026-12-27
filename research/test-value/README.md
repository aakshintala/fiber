# What Fiber's tests caught, missed and cost

**Caught:** the supplied histories contain **69 failing binary/test identities**
(measured), not 69 proven product faults. An estimated **67 current test names**
match them; **43** of those have no matching flake-issue title (estimated).
In a seeded sample of **60 failure records** (measured sample size), the
estimated verdicts are **29 out-of-date tests, 31 unknown, zero confirmed real
faults and zero confirmed random failures**. Unknown does not mean harmless.

**Missed:** in a seeded sample of **60 closed bug issues with merged fixes**
(measured sample size), the estimated cheapest catching layers are **28 inside
a crate, 17 across crates, 5 through the binary and 10 none**. The last group
needs documentation review, generator checks, a release build or performance
measurement rather than an ordinary functional test. This is not evidence that
all these bugs escaped every test: some issues themselves report a CI catch.

**Cost:** the timing extract has **32,979 binary/test identities** (measured).
Adding their measured means gives **2,393.152 test-seconds**, not elapsed suite
time. The main package contributes **1,299.839 test-seconds** (measured), more
than any other package. The slowest measured per-test mean is **90.386 seconds**.
These observations recommend no deletion.

## Limits first

The history is a sample covering different dates per source, not a complete
record of Fiber's testing. A test that never failed in CI is not shown to be
useless: failures while code is being written are not recorded. Passing tests
also deter regressions and make changes possible without ever turning CI red.

All fetched evidence is cited at data branch commit
`3408ae79503a6649292d8d613fa1281f9c01ee3d`; none is copied here. Its README and
fetch.py describe sampling and extraction. CI job logs and general issue bodies
and comments were not fetched. The separate bug-issues.jsonl does contain the
bug titles and bodies. Artifact lines are truncated; new-break files over
4,000 bytes retain only FAIL lines (measured extractor threshold).

Classifications are **estimated editorial judgments**, not measured causes or
claims that a proposed test has been implemented and demonstrated red. In
particular, "wrong but noticed at once" is the ticket's category for visible
incorrect behavior; it does not establish how quickly the actual person noticed.
For issues with several harms the sample records the most consequential one
supported by the body. Security misrepresentation is not treated as cosmetic.
"None" means no suitable ordinary functional test, not no useful check.

## What tests caught

[Failed tests](failed-tests.csv) lists every extracted failing identity, by
binary (whose prefix is the package), with first/last observation, source,
record count, current name match and flake issue numbers. The union includes
JUnit failure/error/rerun tags, flaky-test entries, and new-break head failures.
It excludes collection-complete markers and base-executed entries: running a
test on the base does not show that it failed there. There are **171 records**
in this union (measured), with overlap across sources; they are not independent
faults. By package the measured distinct identity counts are:

| Package | Failing identities (measured) |
| --- | ---: |
| main | 55 |
| loop | 8 |
| xtask | 3 |
| contract | 1 |
| extensions | 1 |
| tui | 1 |

### Dates and selection

Every date and artifact count in this table is measured from the cited data.
Dates describe extracted rows, including collection markers where present,
not continuous coverage between the endpoints. UTC throughout.

| Source | Fetched / available artifacts | Extracted-row dates |
| --- | --- | --- |
| JUnit runs | 300 / 533 | 2026-12-20 through 2026-12-27 |
| JUnit failure records | same JUnit selection | 2026-12-21 through 2026-12-27 |
| macOS flaky-test artifacts | 200 / 2,967 | 2026-10-16 through 2026-12-26 |
| ARM Linux flaky-test artifacts | 200 / 2,099 | 2026-10-12 through 2026-12-27 |
| new-break artifacts | 150 / 417 | 2026-12-21 through 2026-12-27 |

The JUnit artifacts are the newest **30** plus a random selection to reach
**300**; the other artifact samples are random (measured selection settings).
Available retention starts earlier than some fetched rows: see coverage.csv
in the data commit. Runs include feature/fix branches, not just main.

### Today's tests

[Current packages](current-packages.csv) counts **32,933 literal Rust test
attributes** (measured source count, **estimated test census**) at worktree base
`c61b65b1a`. It includes crates and xtask. It does not build or enumerate a test
harness: cfg-disabled tests may count, while macro-generated/parameterized or
nonliteral attributes and non-Rust tests can be absent. Do not compare it as an
exact executable denominator with the historical timing count.

Within a package, matching uses the function name following a literal test
attribute and the final component of the historical test name. This matches
**68 historical binary/test identities to 67 distinct current names**
(estimated); an integration-binary rename creates a duplicate historical name.
The unmatched historical name is `the_item_views_top_row_closes_them`.
Of the matched names, **43** have no flake issue whose title contains that
name (estimated). Across all historical identities **26** match a flake title
(measured string matches). These are **name-only** matches against issues.csv,
not proof that a test was never on a flake issue: renamed tests, body-only
mentions, generic titles and same-name functions can defeat the match. Flaky
artifact membership is separate from being named on a flake issue.

### Failure sample

[Failure sample](failure-sample.csv) samples **60 of 108 JUnit records** without
replacement using Python `random.Random(2455).sample` (measured sample sizes;
seed is a chosen reproducibility parameter). This preserves the earlier partial
report's draw. Repeated identities and reruns are intentionally possible; the
sample is of records, not incidents or distinct tests.

Each row retains run, branch, SHA and an evidence note. The estimated
**29 out-of-date / 31 unknown** split uses the merge explanation of
`cd4978589` (#6449): it explicitly says full CI found existing assertions for
the old second-stage request and explains the reviewer, sweep and replay test
updates. That is evidence for outdated expectations on those branch runs,
not evidence of random behavior. The sampled flaky/new-break entries and
issue titles provide no causal messages for the remaining JUnit records.
JUnit omitted the messages, and a retry or a flake issue alone cannot prove
randomness. No unsupported real-fault or random verdict is assigned.

## What tests missed

[Bug sample](bug-sample.csv) has the title, harm, cheapest layer and a short
reason for each issue, all judgments estimated from its title and body.
Shuffle bug-issues.jsonl in its original order with `random.Random(2455)`;
skip flaky-test issues and take the next eligible record until the sample is
full. The reproducible screen checks flake/flaky/flaking in titles or "flaky
test" in title/body; review of the accepted sample found no additional
flaky-test issue to exclude. It skips #3119, #2122, #2395, #1565, #3338 and
#6517 before completing the draw (measured skipped list).

The source pool has **602** records (measured). It is not a pure census of
production escapes: it includes documentation drift, CI tooling, release-only
compile errors, performance breaches and tests needing updated fixtures.
These remain in the sample rather than silently redrawing to make the product
look better. #3961 explicitly describes a production picker hang originally
filed as a flake; it stays. #6046 is deterministic fixture/version drift,
not a random flaky test; it stays with no ordinary product test proposed.
#2122 is mixed: its listing failure was ruled a test wait problem, although it
also asks for start-error handling. Excluding it as a flaky-test issue can
therefore omit a product sub-fix. #4971's lost-state harm assumes the hook
transaction contract applies to the production handler; its body leaves that
contract open. #5507's short body points elsewhere, so its hang/layer estimate
rests chiefly on the title's cancellation-and-drain description.

| Harm | Estimated issues in the sample |
| --- | ---: |
| Wrong but noticed at once | 41 |
| Crash or hang | 11 |
| Permission or secret exposed | 5 |
| Lost data | 3 |
| Cosmetic | 0 |

The layer estimate asks for the cheapest public interface capable of exposing
the described fault, not the test demanded by an old acceptance criterion.
"Inside a crate" may use temporary files, child processes or a local server;
it does not mean pure arithmetic. "Across crates" uses their connected public
interfaces without launching Fiber. "The binary" is reserved for invocation,
terminal lifecycle or installed-environment behavior. Reviewer prompt/model
behavior needs an assembled-input model evaluation, included under across
crates, not a claim that a deterministic string assertion proves model safety.

These estimates suggest that neither deleting all integration tests nor
routing every bug through the binary follows from the evidence. They do not
estimate future incidence, monetary loss, or overall suite effectiveness.

## What each costs

[Package timings](package-seconds.csv) gives the unweighted mean of per-test
means and sum of those means by package (all seconds measured, rounded to
milliseconds from already rounded inputs). [Slowest 100](slowest-100.csv)
ranks measured means and keeps per-test run counts and maxima. The source uses
the newest JUnit artifacts with over **1,000 testcases** among the newest
**30** (measured extractor thresholds), not the whole random JUnit sample.

Means mix environments, configurations, contention and differing run counts.
Summed means neither model parallel scheduling nor include compilation, linking,
setup, infrastructure waits or developer time maintaining tests. A slow test
may protect expensive lost work; a fast test may duplicate another. No causal
cost/value ranking or deletion recommendation can be inferred here.

## Reproduce and check

Extract the cited data commit outside the worktree with `git archive` and
`tar`, then run `python3 research/test-value/derive.py <data-directory>`.
An optional second argument chooses an existing output directory for bytewise
comparison. No network, sign-in or build is needed. `inventory.py` can emit the
full attribute inventory to scratch; that full listing is deliberately not
tracked. Judgment inputs are saved in derive.py, not inferred by keywords.

Run `python3 research/test-value/test_derive.py` and
`python3 research/test-value/test_inventory.py`. The small fixtures protect
against reporting base execution as a failure, counting completion markers,
losing flake-title matches and averaging timings incorrectly. They do not
validate the editorial judgments. The superseded probe-log search and its
fixture were removed; that test exercised a source this report no longer uses.
