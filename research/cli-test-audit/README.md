# CLI duplicate-test audit, t-2408

## Scope and counting

This is an audit result, not a backlog or a new specification. The scope is all
Rust sources under `crates/cli`, including integration tests, inline tests,
`prune.rs`, and `prune/`. Other packages are unchanged.

The comparison starts at `419713b07`, before the ticket's first table deletion.
Tests are source `#[test]` and `#[tokio::test]` declarations, including
platform-gated declarations. Lines include blanks and comments. Entire external
test modules, integration tests, and `test_support.rs` count as test lines;
inline `#[cfg(test)] mod` bodies count as test lines rather than product lines.
Test-module declarations in product files count as product lines. The shared
area contains lib, error, debug_writer, build, and project-identity tests.
`login/host` belongs to login (its tests live in `login_tests.rs`);
`prune/hub` and `prune/prune_tests.rs` belong to the prune entry area.

**Before: 1,467 tests, 49,772 test lines, 19,089 product lines.**
**After: 1,460 tests, 49,664 test lines, 19,089 product lines.**
Seven declarations and 108 lines were removed, including the earlier table
change. These inclusive counts replace the earlier filename-only count, which
missed inline tests and included the product file `extension_test.rs` as tests.
Source counts need not equal the number runnable on Linux because of cfg gates.

The audit used the test inventory, public entry points, module APIs, and
comparison of structurally similar bodies, checking whether changed inputs
select a different branch or merely repeat it. Similar scaffolding alone is not
a duplicate: different command arms, platform managers, store scopes, and
failure stages can regress independently. Contract sources are
`docs/invocation.md`, `docs/configuration.md`, the corresponding area docs, and
the CLI's public command/function interfaces. Retained regression tests were
not removed merely to meet a line target. Security-boundary and process-cleanup
coverage stays at its existing level.

## Area results

Each row lists the promise being protected and, where test lines exceed product
lines, what the excess catches. An unchanged count means reviewed and retained,
not excluded from scope. Counts are declarations, not table-driven case counts.

| Area | Product lines | Tests before → after | Test lines before → after | Promises and reason for retained excess |
| --- | ---: | ---: | ---: | --- |
| approve | 158 | 13 → 13 | 560 → 560 | Approval requires affirmative consent; no-TTY, EOF, refusal, idempotence, partial failures and dependency-install failures exercise separate outcomes. |
| config | 421 | 73 → 72 | 1835 → 1824 | Scoped get/set, defaults and model validation. Extra cases cover exact/suffix/bare/ambiguous references, uncached notices, extension regions, placeholders, project scope, and refusal without writes. Exact-model acceptance is now proved by the silent-write test. |
| doctor/files | 520 | 25 → 25 | 688 → 688 | Bounded diagnostic reads and newest-error selection. Extra tests catch size changes after open, UTF-8 truncation, timestamp ties, and FIFO/link/directory substitutions; these are distinct filesystem hazards. |
| doctor/report | 502 | 35 → 35 | 1154 → 1154 | Ready/blocked findings, human/structured output and exit status. Extra cases distinguish missing credentials from missing/invalid hosts, group notices, and represent known/unknown hub and login-shell state. |
| doctor/startup | 803 | 56 → 56 | 1770 → 1770 | Offline readiness without model calls. Extra cases cover environment/file/command credentials, disabled and malformed extensions, required MCP server shapes, provider/init scripts, reviewer findings, fixes and socket-path limits. |
| extension | 1015 | 85 → 85 | 3561 → 3561 | Install/list/reinstall/update/remove, personal/repository scope and approval. Extra tests catch rollback, damaged copies, scoped ownership, repository approval content, dependency plans, and each public command's exit mapping. Similar command fixtures dispatch different command arms. |
| extension_test | 765 | 30 → 30 | 1451 → 1451 | Discover and run extension cases with a bounded fake hub and meaningful verdicts. Extra cases cover version requirements, malformed/absent verdicts, credential declarations, process descendants, cancellation and reaping; integration tests retain real-program wiring. |
| feedback | 629 | 58 → 58 | 1730 → 1730 | Compose bounded, private reports and links. Extra tests protect redaction, section priority/order, title/URL budgets and exact cap edges, crash markers, ties and window selection; description and crash first-line extraction are separate inputs/functions. |
| hub_env | 307 | 11 → 11 | 432 → 432 | Report login-shell environment without hanging. Extra tests distinguish refusal, EOF, partial reads, blocked writes and the shared deadline. |
| hub_list | 193 | 13 → 13 | 633 → 633 | Manage remote hub entries, defaults and tokens transactionally. Extra tests catch lock/rename rollback, unsafe addresses, no-connect behavior for local entries, and command/TTY boundaries. |
| hub_pair | 124 | 11 → 10 | 240 → 233 | Pairing prints a code off-terminal and a usable URL/QR in-terminal. Extra cases cover address parsing, QR limits, invalid/missing codes and rejection. The redundant no-port invocation is removed. |
| hub_refresh | 57 | 7 → 7 | 233 → 233 | Refresh the correct environment source before status. Extra tests distinguish missing/unknown source, rejected/closed replies, request ordering and public exit mapping. |
| hub_service | 705 | 65 → 65 | 1905 → 1905 | Install/uninstall/restart platform services, with bounded manager calls. Extra cases exercise systemd and launchd state transitions, rollback, repeat runs, linger and stop ordering; process signaling/reaping tests are retained. |
| hub_status | 672 | 50 → 50 | 1698 → 1698 | Inspect without starting a hub and report trustworthy local/remote state. Extra cases cover stale metadata, listening vs configured port, malformed replies, deadlines, blocking-mode restoration, device files, service state and text/JSON. Private parser errors and public forwarded error codes assert different boundaries. |
| hub_token | 79 | 9 → 9 | 185 → 185 | List/revoke tokens without exposing values. Extra cases distinguish empty/populated listings, optional UTC times, malformed/refused answers and both public command exit paths. |
| hub_unit | 202 | 13 → 13 | 314 → 314 | Generate unambiguous, escaped platform units in the right directory. Extra tests cover injective home encoding, name limits, XDG fallbacks, invalid paths and systemd/XML escaping. |
| import | 76 | 3 → 3 | 119 → 119 | Import reports missing, relative and absolute home paths through the public wrapper; each changes path resolution or the failure outcome. |
| login, including login/host | 1311 | 105 → 105 | 3008 → 3008 | Select providers, hosts and secrets; persist only successful login state. Extra cases cover piped/terminal flows, environment overrides, labels, storage rollback, malformed/blank secrets, reviewer setup and cancellation races. Host selection is tested here, not omitted because its own file has no tests. |
| login/browser | 222 | 23 → 23 | 1205 → 1205 | Browser sign-in has bounded callbacks and cleanup. Extra cases cover callback parsing, refusal, timeout, cancellation and process/resource cleanup; retain these safety regressions. |
| login/reviewer | 712 | 70 → 70 | 2836 → 2836 | Discover reviewer models and complete a nonblocking prompt. Extra tests protect independently shipped first-party manifests, cache/discovery/endpoints, secret redaction, network failures and partial/would-block reads and writes at separate prompt stages. |
| mcp | 751 | 52 → 52 | 2067 → 2067 | Add/list/remove declarations in the selected layer without leaking/deleting secrets. Extra tests protect atomic writes, locks, repository approval snapshot races, safe URLs, effective sources and each command's failure/exit mapping. |
| mcp_login | 278 | 19 → 19 | 723 → 723 | Authenticate only the approved effective server URL. Extra tests cover hooks changing approval snapshots, shared OAuth keys, debug-writer selection, malformed URLs and public wrapper errors. |
| model_lists | 420 | 43 → 42 | 1991 → 1971 | Merge configured/cached/discovered models and mark role defaults. Extra tests cover cache age/force/no-VM paths, invalid/placeholder endpoints, repository/hub credentials and role object/foreign references. The identical cached replacement test is removed. |
| models | 523 | 53 → 52 | 2411 → 2378 | List/filter models in text/JSON with default marks and refresh fallback. Extra tests cover child/cache failures, age edges, notices, dynamic discovery, endpoint and credential scopes. Shared table tests now own Unicode padding; one text-table path remains here. |
| release | 89 | 7 → 7 | 249 → 249 | Resolve a release and verify checksums before installation. Extra cases catch version/commit/request ordering and release failures, plus debug/info diagnostics selection. |
| sessions | 527 | 55 → 55 | 1818 → 1818 | Resolve/export/delete/archive sessions with safe targets and exact expected sets. Extra cases cover ID/prefix/latest resolution, relative output paths, held-set validation, dry-run answer shapes and forwarded/rejection fallback codes. Different commands retain their own dispatch path. |
| sessions_list | 410 | 34 → 34 | 1055 → 1055 | Correct live/archive/project requests and readable text/JSON rows. Extra cases cover multiline/control text, latest selection, malformed activity/IDs and scope boundaries; JSON preserves data that text sanitizes. |
| sessions_search | 205 | 12 → 12 | 831 → 831 | Search the requested scope and format bounded matches. Extra cases cover text/JSON, problem caps, control normalization, malformed replies and closed standard output. |
| setup | 1172 | 59 → 59 | 2491 → 2491 | Guide initial configuration or run it headlessly, stopping on failure. Extra tests cover distinct terminal/headless orchestration, picker grouping/filtering, receipts, supported shells/completions and ordering regressions; step failure and outer-run short-circuit test different callers. |
| shared | 1278 | 141 → 141 | 1814 → 1814 | Stable CLI error classification/context, debug selection, project identity and entry plumbing. Most excess is error enum arms and optional branches: identical assertion scaffolding does not make different error-code mappings interchangeable. Three identity cases distinguish Git, non-Git and misleading .git names. Includes shared test support. |
| stop | 409 | 31 → 31 | 1227 → 1227 | Stop local/remote hubs with bounded closure and correct service ordering. Extra cases distinguish answer/rejection/EOF/deadline precedence, keeper plural branches and installed-service state. All signaling/process-selection and cleanup tests remain. |
| table | 40 | 8 → 7 | 104 → 98 | Shared character-counted alignment, two-space separators and no trailing spaces. See the explicit retained-fault accounting below. |
| update | 344 | 38 → 38 | 1321 → 1321 | Select/install stable or nightly updates safely. Extra cases cover archive vs Git, already-newest repairs, version/date ordering, unsupported platforms, refusal, two-binary rename failure and restart warnings; comparison boundaries take distinct branches. |
| prune entry, hub and identity | 1264 | 51 → 50 | 2466 → 2448 | Preview/confirm/apply the exact scoped plan, report freed space and preserve refusals. Extra tests cover remote expected-set validation, held/cascade changes, diagnostics, partial failure and stdout errors, plus colliding project identities. One duplicate dry-run test is removed with proof below. |
| prune/ignored | 149 | 12 → 11 | 187 → 174 | Group ignored paths, count bytes/unreadable entries and never follow links. Extra cases distinguish directory vs file links, inaccessible entries and grouping. The direct sized helper test duplicates the retained summary path, proved below. |
| prune/pinned | 656 | 44 → 44 | 1527 → 1527 | Remove only owned, unused pinned copies after revalidation. Extra cases protect colliding/deleted identities, ambiguous ownership, worktree matches, approvals/locks and new-record races. Similar identity fixtures exercise different ownership facts; no deletions. |
| prune/sessions | 487 | 25 → 25 | 951 → 951 | Select old scoped sessions and descendants, then safely revalidate. Extra cases protect age equality, graph cycles, live/locked descendants, identity collisions and cascade changes. No deletions. |
| prune/worktrees | 614 | 28 → 28 | 982 → 982 | Remove only eligible unused worktrees with explicit force rules. Extra cases protect dirty/unique/shared trees, lock gaps, running users, ignored-file summaries, revalidation and partial failures. Dry run still rejects live users independently of normal removal. No deletions. |

## Removed coverage and retained witnesses

| Removed test | Retained test(s) | Why the same fault remains caught |
| --- | --- | --- |
| table: `a_wider_later_cell_widens_its_whole_column` | `columns_pad_to_their_widest_cell_two_spaces_apart_with_no_trailing_space` | Its later first-column value is wider too, and the exact output checks alignment of every row. |
| hub_pair: `pair_works_with_no_port_configured` | `pair_off_a_terminal_prints_the_code_alone` | Same accepted reply, absent port and nonterminal invocation; the retained test additionally checks the full request. |
| config: `an_exact_model_match_is_accepted` | `set_of_a_configured_model_is_silent` | Same exact model reference and saved JSON, plus no notice. A second unrelated model in the deleted fixture did not choose another resolution branch. |
| model_lists: `a_provider_with_a_data_file_is_not_listed_twice` | `a_cached_list_replaces_the_data_files_models` | Identical setup, cached value and assertion; only the temporary directory label differed. |
| models: `padding_counts_characters_not_bytes` | table: `cjk_and_emoji_names_align_by_character_count`; models: `the_text_table_marks_exactly_the_default_row` | Models imports shared `table::pad`; the lower-level test catches byte-count padding and the retained higher-level output checks table/default wiring. |

The removed config and models tests originated with their features (#821 and
#779), not as bug-fix regressions. The table's wide-column bug-fix tests remain.
No test was ignored or changed to assert less. No helper became unused.

## Why table still has 98 test lines for 40 product lines

The remaining seven tests catch seven independently useful faults:

- Widest-cell alignment, exact two-space separation and trailing-space trimming
  (including a wider later cell, replacing the deleted test).
- The width cap accepts 65,534 and 65,535 characters without alteration.
- Above-cap input is truncated to 65,535 rather than panicking or overflowing.
- A long but valid 4,096-character cell is not accidentally truncated.
- CJK and emoji count as characters, not UTF-8 bytes.
- Tabs, newlines and ANSI bytes are preserved and counted as ordinary characters,
  rather than silently stripped or interpreted as terminal display width.
- Empty input formats without phantom cells or separators.

The large-width checks retain the wide-column panic regression (#6132).
Diagnostic helpers report lengths rather than dumping 65K-character strings on
failure. The excess buys boundary/regression coverage, not another ordinary
alignment example. Unicode alignment is no longer repeated in models tests.

## Strict prune deletion proof

Only the two rows below delete strict-area tests. Each hand-break changed one
safe product line, ran only the named retained test with nextest, observed a
failure, then restored the line. No process signal, PID, or process-group code
was touched. These are mutation observations, not failing checks on the final
branch.

| Deleted test | Retained test and exact nextest filter | Temporary break | Observed failure |
| --- | --- | --- | --- |
| `prune::tests::dry_run_with_no_terminal_is_fine` | `test(=prune::tests::dry_run_reads_nothing_and_never_connects)` | `prune.rs:300`: remove `!args.dry_run &&` from the local no-terminal guard | Exactly one test ran and failed at the result unwrap with `NobodyToAsk`; a dry run incorrectly required a terminal. |
| `prune::ignored::tests::sized_counts_bytes_and_unreadable_exactly` | `test(=prune::ignored::tests::an_unreadable_directory_is_skipped_and_counted)` | `prune/ignored.rs:138`: change unreadable increment from 1 to 0 | Exactly one test ran and failed: unreadable count was 0, expected 1. The retained test also checks the five readable bytes and target grouping. |

The command for each row was `cargo nextest run -p cli -E '<filter>'`, inside a
build slot. Both returned nextest failure status 100. Product files were restored
before final validation. All other strict-area tests remain; retaining a test
requires no hand-break.

## Final validation

After restoring both hand-breaks, the following slot-run command passed all
219 tests in the seven changed test files (including the earlier table change):

```sh
cargo nextest run -p cli -E 'test(/^config::tests::/) | test(/^hub_pair::tests::/) | test(/^model_lists::tests::/) | test(/^models::tests::/) | test(/^prune::tests::/) | test(/^prune::ignored::tests::/) | test(/^table::tests::/)'
```

The file totals were config 49, hub_pair 10, model_lists 42, models 52,
prune entry 48, prune/ignored 11, and table 7. No whole-package test run was used.
No product source changes remain.

## Timing availability

The before CI run is 51983347338. Its junit artifact and the pull request's after
artifact were not downloaded: this job has no GitHub authentication. CI timing
comparison is unavailable, not inferred from local filtered runs. Missing CI
times do not block hand-off under the ticket's amendment.
