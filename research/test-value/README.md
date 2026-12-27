# What Fiber's tests catch, miss and cost

**The available evidence cannot answer which tests have caught faults, which
bugs escaped, or what each test costs in CI.** The checkout contains an archive
of retired probe logs, but no ordinary CI JUnit history or issue/PR history.
The probe-log search found **no identifiable failed Fiber test** in that
archive (measured, with the search limits below). This is not a count of
failures in Fiber CI. No deletion is recommended by this report.

A test that never failed in CI is not shown to be useless: failures while code
is being written are not recorded in CI. Even a complete CI history would
not measure those catches.

## Evidence and coverage

The source snapshot is commit `9e710e9fb329289412f9c60828bda1995094b547`
(measured, dated 2026-12-27). The only locally available CI history located is
[`research/ci-probe-logs/runs.zip`](../ci-probe-logs/README.md): 42 retired
probe workflow runs, 2026-09-22 through 2026-10-08 (measured from that
archive's index). These are selected probes, not a representative or complete
CI history. No API pages or artifacts were fetched: this job has no GitHub
sign-in and artifact downloads were unavailable. No cache of API responses was
created. Ordinary CI job logs and JUnit artifacts, flake issues, and closed
bug issues linked to merged pull requests are missing. Their retention and
actual coverage dates are unknown.

## What tests caught

A case-insensitive search of nested `.txt` logs for a line containing both
`test` or `nextest` and `FAIL`, `FAILED`, or `failure` found 3 candidate lines
(measured). All 3 say `test result: ok` and `0 failed`, so none identifies a
failed Fiber test. The raw candidates and their archive paths and line numbers
are in `probe-failure-candidates.csv`; reproduce with
`python3 research/test-value/probe_failures.py`. This lexical search can miss
failures reported in another format or split across lines; it is not an
exhaustive classification of every log. There is therefore no defensible list
by package, no count of current tests ever failing, and no count of those never
on a flake issue. The requested random sample of 60 failures could not be
formed; no seed or classification is claimed.

For a limited local baseline, `current-rust-attributes.csv` lists literal
`#[test]` attribute locations in workspace Rust source (measured source
locations, not measured runnable tests). Reproduce it with
`python3 research/test-value/inventory.py`. The total is **32,932 locations**
(measured); it is not today's number of tests. Conditional compilation,
ignored tests, generated or parameterized tests, doctests, script and provider
cases, comments or string contents and repeated compilation into different
binaries all prevent a reliable mapping to runnable tests. Counts by manifest
package are below; they do not imply those tests ran in the probe history.

| Package | Literal attribute locations (measured) |
|---|---:|
| bench | 316 |
| cli | 1,460 |
| config | 864 |
| contract | 445 |
| diag | 74 |
| doors | 781 |
| extensions | 2,995 |
| fakes | 521 |
| fakes-contract | 93 |
| hub | 1,332 |
| jobs | 429 |
| log | 627 |
| loop | 3,586 |
| main | 3,820 |
| mcp | 555 |
| net | 95 |
| picture | 78 |
| provider | 695 |
| routing | 50 |
| support | 422 |
| tools | 2,226 |
| tui | 9,638 |
| worktree | 109 |
| xtask | 1,721 |

## What tests missed

No closed-issue and merged-PR population was available. Consequently there is
no defensible random sample of 60 product bugs, seed, harm classification, or
cheapest-test classification; flake issues cannot be filtered without that
population. Commit messages alone cannot establish the population, merge
status, user harm, or the cheapest test that would have caught each bug.

## What tests cost

No recent JUnit artifacts were available, so per-package seconds per test and
the slowest 100 tests are unknown. Probe log elapsed times are not a substitute
for per-test JUnit durations or recent CI results. Local timings would measure a
different workload and cannot establish CI costs.

## Reproducing and completing the study

Run the two scripts above from the repository root; run their small fixture
checks with `python3 research/test-value/test_inventory.py` and
`python3 research/test-value/test_probe_failures.py`. For the requested full
study, obtain retained CI JUnit artifacts and job logs, and cached, paginated
GitHub issue and merged-PR data, with dates and provenance. Enumerate current
runnable tests using the same targets, features and platforms as the CI being
compared. Record sampling frames and seeds before sampling; inspect each chosen
failure and bug, retain uncertain classifications, and report coverage and
missing data alongside counts. Compare matching package, binary and test
identities rather than source attribute locations. Respect API pagination and
rate limits and cache fetched responses when access is available.
