# Splitting the composition package and its tests

## Pull-request summary

**Recommendation:** do not start steps 2 to 7 for build speed; the trial of
step 2 missed its bar. Step 1 is not expected to meet its bar either.

**First move:** select whole integration-test areas for changes confined to
`crates/main/tests/<area>/`, not individual test names. Keep the executable
unit tests, safety tests and timing tests. Source changes still select all of
`main`. Obtain a second role's agreement before implementing this narrower
check; this document changes no selection rule.

**Saving:** replaying 340 merged changes selects fewer tests for 18 changes.
Using the locally available historical test means, it removes 296.77 summed
test-minutes, or **52.37 test-seconds per merged change**. That is an estimate
of test work, not CI elapsed time or compilation time. In job time it is
**about 13 seconds per run of the tests**: in run 52153700810, 1,491 summed
test-seconds took 374 seconds of job time, about 4 to 1. It is less at that
run's 786 seconds for `main`, against 1,300 in the means used here. The first source split,
`terminal-extensions`, follows the pilot; source extraction alone is credited
with **zero additional test-time saving** until tests move or selection changes.

**Quiet time:** none for the selector pilot; reserve at most two hours for
the first package move. Only edits to its source and test files pause, not use
of the installed Fiber. All later moves have separate windows of at most
three hours, with the larger work split before moving it.

**The pilot is not expected to meet its bar.** The bar below is 0.5 minutes
(30 seconds) of job time; the arithmetic gives about 13. Adding the step 8b
replay gives about 66 summed seconds, or 17 seconds of job time, which also
misses it ([below](#replaying-step-8b)).

**Bar:** the pilot must save **0.5 summed gated-check job-minutes per merged
change**, including build and setup costs, over at least 30 merged changes,
with no unexplained omitted failure. Measure against the old selection on
the same heads. If it does not pay, restore the old selection and stop the
remaining extraction work pending review. Unknown paths run everything;
the backstop on `main` continues running every test.

## Status, evidence and limits

This is the design requested by t-2635, not a description of implemented
behaviour. That ticket specifically authorizes this design file; follow-up
plans and work tickets belong on GitHub Issues. Only this file changes.
Proposed replacements for architecture and CI wording appear below, not in
the owning documents. The owner has approved splitting the source; approval
of running fewer pre-merge tests is a separate decision.

Tree inspected: `1cf468573f125cc77de796f8d711fb06ca140412`, descended from the
ticket's `757446049` and `6c1fc5b77`. The current integration layout has one
binary per area, with modules declared in each area's `main.rs`. This design
uses that layout, not the unmerged layout of t-2321. Rebase the inventory if
that ticket merges first; do not resurrect its former small test binaries.

Evidence used:

- Product module declarations, references (including `super::`, child modules,
  parent-module imports and calls from `main.rs`), both executable roots,
  manifests, and integration target module lists at the inspected tree.
- `xtask/src/select.rs`, `select/test_filter.rs`, `select/compiled_in.rs`,
  `select/runtime_read.rs` and `docs/ci.md`. Current selection already keeps
  a test-only crate change from expanding through normal dependents, but
  still selects the whole owning crate. Splitting Cargo packages does not
  stop a normal dependency change from reaching `main`.
- The ticket's run 52153700810 figures: `main` 786 of 1,491 summed seconds,
  only about 40 seconds in its unit tests. Those are a different sample
  from the following local evidence; do not mix their weights.
- `research/test-value/README.md` and its CSVs. The underlying data commit
  `3408ae79503a6649292d8d613fa1281f9c01ee3d` is available in local git,
  including `test-seconds.csv` and `junit-failures.csv`. No CI download was
  needed. These means mix runners and dates and omit build/setup time.
- `research/crate-split/README.md`: useful structural evidence about Cargo
  boundaries, not a timing prediction for this source tree or Linux.

There is no GitHub sign-in here. Open-ticket lists, complete CI failure logs,
and run 52153700810 gives only its job time and summed time. The review
owner must fill the ticket lists below. Missing failure messages remain
unknown, not evidence that a failure was harmless or a flake. No app build,
test suite, mutation run or compilation benchmark was run for the design
itself; the later [trial](#trial-does-moving-code-out-of-main-make-builds-faster)
did time builds.

**Faster builds were trialled and the move in step 2 missed its bar**
([Trial](#trial-does-moving-code-out-of-main-make-builds-faster)). Steps 2 to
7 are not recommended.

## Trial: does moving code out of main make builds faster?

The move in step 2 was made on a trial branch, not merged, and compared with
its base on one Linux host, three interleaved pairs per case, running
`cargo nextest run --no-run --workspace`. Every timing and the method are in
[`research/main-split-trial/README.md`](../research/main-split-trial/README.md).

| One-line edit, or none | Base median | Trial median |
| --- | ---: | ---: |
| Source in the moved code | 7.3 s | 14.3 s (97% slower) |
| Unit test in the moved code | 5.9 s | 2.9 s (52% faster) |
| Source elsewhere in `crates/main/src` | 7.0 s | 6.3 s |
| Clean test build | 667 s | 767 s (15% slower, within the noise) |

**The bar is not met.** It asked for a median test build after an edit in the
moved code at least 20% faster, and a clean one no more than 5% slower. A
source edit got slower: once the code is a library that `main` depends on,
Cargo also rebuilds all 16 integration-test programs under `crates/main/tests/`,
which an edit inside the `fiber` binary does not. The clean pairs ranged from
18% faster to 23% slower, so they settle nothing.

For steps 2 to 7: each moves code into a library below `main`, so each would
add this rebuild to source edits in what it moves. Test-only edits do get
cheaper, by about 3 seconds here. Stop: do not do the split for build speed,
and try no further move under this trial.

On the unchanged tree, a one-line edit in `tui` rebuilds in about 23 seconds.
The 16 programs take about 19 summed seconds of that, but never compile alone:
moving them would have saved no elapsed time on that edit, on that host.

## Source: the end state

Keep the architecture's composition-root promise. Do not rename today's
31,000-line application package and call that a split. `main` retains only:
executable entry (including `picture::main(args)` image-child dispatch), allocator/profiler installation, process-wide crash setup,
concrete dependency construction, argv dispatch and final exit-code emission.
Session lifecycle, command behaviour, terminal setup and reload behaviour
have named owners outside it. Both `fiber` and `fiber-keeper` remain shipped
executables with unchanged names, flags and protocols.

The proposed new package names below are provisional names, not additional
user concepts. Each row owns the listed production files and their adjacent
unit tests and subdirectories recursively. A file is moved once, except the
explicitly divided `switch.rs`, `reload.rs` and executable-root functions.
Do not use `#[path]` to continue compiling the same feature in two crates.

| Owner | Today's source to move | Permitted workspace dependencies and boundary |
| --- | --- | --- |
| `invocation` (new) | `cli.rs`, `completion.rs`, `dynamic_complete.rs` | `contract`, `config`, `doors`, existing `cli`, `extensions` and `support` as required by completion discovery; Clap stays here. Owns parsing and static/dynamic completion together, returns a typed invocation. No session runtime or `main` dependency. Inject version/build text from the executable instead of deriving the application version from the new package version. |
| `keeper-runtime` (new) | `keeper.rs`, `keeper_child.rs`, `keeper_restore.rs` | `contract`, `support`, `jobs`, `log`, `tools`, `config`, `doors`, `loop`. Owns transport, child lifecycle and adoption. No session assembly or terminal dependency. `keeper_main.rs` becomes a thin caller of this library. |
| `terminal-extensions` (new) | `tui_extensions.rs`, `tui_vm_thread.rs`, `tui_vm_thread/` | `contract`, `support`, `extensions`, `tui`, plus data/config dependencies actually imported. Owns the extension callback worker and terminal adapter, not terminal startup. No `main`, runtime, routing or keeper dependency. |
| `application-settings` (new) | `settings.rs` except sandbox-toggle orchestration, `compaction.rs`, `prompt_files.rs`, `workspace_match.rs`; the pure `per_run` layer construction now in `parts.rs` | `contract`, `support`, `config`, `extensions`, `log`, `loop`, `tools` for the settings types it returns. Reads values and builds inputs; does not start processes, choose routes or run reloads. No `cli`, `tui`, services or runtime dependency. |
| existing `routing` | `switch/read.rs` and its tests (`Reads`, cancel guards and pending-read bookkeeping); `read_signals.rs` | Existing routing dependencies plus `support`, `rustix` and `signal-hook` for the read/guard mechanisms. Shared credential reads and cancellation are routing responsibilities, not session switching. The worktree timeout is supplied by the worktree caller, and Failure conversion is local: do not import `doors` or `worktree` just for today's helper/constant. No dependency on application settings, configuration host, session runtime or terminal. Keep live-session model state and `StartLock` in session-runtime. |
| `configuration-host` (new) | `configure.rs`, `configure/`, `model_list.rs`, `theme_setting.rs` | `contract`, `support`, `config`, existing `cli`, `routing`, `extensions`, `mcp`, `tools`, `hub`, `doors`, `log`, `application-settings`, and the repository-set interface described below. Implements the hub configuration seam; terminal-entry implements the TUI seam using this headless API. No `tui` dependency. Does not import live-session switching. Calls routing rather than building a provider independently. |
| `session-services` (new) | `builtin.rs`, `delegates.rs`, `mcp_servers.rs`, `mcp_servers/`, `session_extensions.rs`, `model_host.rs`; sandbox-toggle orchestration and its latch from `settings.rs`/`reload.rs` | `contract`, `support`, `config`, `routing`, `extensions`, `jobs`, `log`, `loop`, `mcp`, `tools`, `doors`, `worktree`, `keeper-runtime`, `application-settings`. Owns registration of assembled tools, extension hosts, delegate and MCP lifetimes, not session startup or reload publication. No configuration-host, terminal-entry, invocation or runtime dependency. |
| `session-runtime` (new) | `parts.rs` except pure per-run layers, `switch.rs`/`switch/` except routing reads, `reload.rs` except service latch, `session_command.rs`, `resume.rs`, `rewind.rs`, `continue_session.rs`, `shutdown.rs`, `late_emit.rs`, `reap.rs`, `startup_log.rs`, `placeholders.rs` | `contract`, `support`, `config`, `routing`, `extensions`, `provider`, `jobs`, `log`, `loop`, `mcp`, `tools`, `doors`, `worktree`, existing `cli`, `hub`, plus `application-settings`, `session-services`, `keeper-runtime`. Owns session assembly, switching, reload transactions, continuation, shutdown and event sequencing. No invocation, configuration-host, terminal-entry or `main` dependency. Provider construction still goes through routing. |
| `terminal-entry` (new) | `open.rs`, `launch.rs`; terminal construction, guards, feedback writer, hub connect/start/target, session list/archive/delete/prune adapters now in `main.rs` | `contract`, `support`, `config`, `doors`, `hub`, `tui`, existing `cli`, `log`, `application-settings`, `configuration-host`, `terminal-extensions`, `routing`. Talks to sessions through doors/hub, never by importing session-runtime. Receives executable path and launch services. |
| `hub-entry` (new) | `hub_command.rs`'s `serve`, hub settings/port construction and finish adapter | `contract`, `support`, `config`, `log`, `hub`, `doors`, existing `cli`, `application-settings`, `configuration-host`. Owns hub-process startup, not terminal launch or session assembly. Receives version/commit and executable path; no runtime or invocation dependency. |
| `command-adapters` (new) | `hub_command.rs`'s non-serve command adapters, `reviewer_evidence.rs`; MCP, setup, models/refresh, doctor and feedback entry adapters now in `main.rs` | `contract`, `support`, `config`, `doors`, `log`, existing `cli`, `hub`, `routing`, `mcp`, `tools` and `application-settings` for the moved command adapters. Do not add dependencies on invocation, configuration-host, hub-entry or runtime: accept command-specific inputs, not the parser's argument structs. Hub connection is an injected doors operation. |
| existing `extensions` | `case.rs`, `case/` | Keep extension-case parsing, input writing and verdict formatting with the existing extension test implementation. Inject script validation and the session-run operation; do not import session-runtime, provider or its signal guard here. Receive paths/clock and output handles, not `startup::Process` or invocation arguments. No dependency upward to application packages. |
| existing `cli` | No new source from main | Keep its current lower-layer dependencies unchanged; command-adapters, not cli, owns commands needing routing or settings. |
| existing `support` / `contract` | `clock.rs` uses the existing `support::clock::System`; `session_id.rs`'s validation goes in `contract` | Do not add a second system clock implementation. Session ID syntax validation fits contract's existing value validation role; both invocation and keeper use it. Error formatting/construction uses local helpers or existing Failure conversions, not callbacks to `main::failed`. |
| executable roots | `main.rs`, `keeper_main.rs`, `alloc_stats.rs` | Only composition and process-wide setup; depends on the above packages. Retain allocator selection here, never in a library. |

Extract `startup.rs`'s path reads and `Process` inputs into
`application-settings` (home/workspace error precedence stays there). Inject
its clock and executable path rather than letting libraries reach into the
root. Move generic failure conversions beside the owning boundary. This
accounts for remaining source not shown as its own package row.

The remaining functions in `main.rs` are not an exemption:

- `ask`, `run_turn`, `finish`, state-at-exit writing, headless protected-line
  formatting and drain-exit policy go to session-runtime. Expose an entry
  that accepts inputs and output writers and returns a typed outcome.
- `terminal`, its guards and feedback writer, `tui_exit`, `tui_failure` and
  the hub-client functions go to terminal-entry. Observable error text and
  status are preserved, not standardized as part of the move.
- `McpClient`, MCP argument conversion/layer choice, models/setup/refresh,
  doctor and feedback adapters go to command-adapters. Runtime-independent
  report formatting goes with the command that emits it.
- `print_help`, `usage` and parse-related errors go to invocation; the final
  printing of a parse error or process exit remains executable dispatch.
  `report_workspace_identity_failure` goes beside the operation that reports
  it. Do not silently broaden the repository's stdout/stderr lint allowances:
  prefer injected writers in the moved adapters.

### Breaking the loops, before moving their files

A crate graph must be a DAG. Making everything public does not break a loop.
Make these changes inside the existing package first, keeping all tests:

1. **Configuration reads versus switching.** Move `switch::Reads` from
   `switch/read.rs` into routing, including its in-flight-read/cancel
   handshake. Replace the dependency on `worktree::DELEGATE_WORKTREE_BOUND`
   with a timeout input at the worktree caller; use a local Failure
   conversion instead of `doors::failure`. Keep provider `StartLock` and
   Loader with the session's switching state. Both model
   lists and configure currently depend on it. `read_signals` consumes this
   routing handle. The local completion loop includes `dynamic_complete`,
   not just `cli` and `completion`. Keep that loop inside invocation.
2. **Settings versus reload.** `settings::sandbox_toggle` takes
   `reload::LatchHandle` today. Move the latch and toggle into the services
   sandbox adapter; application-settings returns only settings data/handles.
   Reload receives the latch as an owned collaborator. Preserve the single
   unavailability notice, ordering and reload atomicity.
3. **Parts/switch/reload versus service registration.** Service constructors
   take explicit state and callbacks: model-call access, runnable commands,
   delegate launcher, emit sink and reload request. Define each small port
   in its consuming service module. Implement ports in session-runtime;
   service code never imports `Parts`, `Switching` or a root function.
   `parts` is a constructor using services, never a dependency of services.
4. **Delegates versus switching/settings.** Pass a resolved delegate launch
   description and a routing factory into the delegate service. Do not give
   it the parent's mutable switching object. A callback captures the current
   runtime state where today's lookup happens; do not freeze a value that
   currently changes at reload. Keep credential errors and provider messages.
5. **MCP versus builtin/reload.** MCP returns registrations and prepared
   repository servers; builtin collects them. Install a late-registration
   sink at assembly instead of having MCP call builtin. A reload request
   uses the loop's existing preparation/publication seam; the runtime owns
   commit/rollback. No second lock or asynchronous publication is introduced.
6. **Configuration host versus session extensions.** The repository-set
   loader and `RepositoryScope` are independent of a running session. Extract
   that loader into existing extensions, with config/paths/clock/debug inputs.
   Represent skipped names/hashes using extensions' own data, not
   `loop::OfferKey`; callers convert, so the lower package gains no loop
   dependency. Both configure hooks and session-services call it. Services keep Current,
   live delivery and loop wiring. Extract `mcp_servers::strings`' declaration
   formatting alongside the MCP declaration value API (existing mcp), so
   configure does not acquire the live MCP host dependency.
7. **Resume/session command/open.** Resume and rewind return a session result
   or attachment description; the terminal-entry caller attaches through
   doors. The internal session command accepts runtime inputs, not CLI
   parser structs. Continue and rewind remain runtime operations sharing one
   startup path. The root chooses the door once; libraries do not dispatch
   back through it.
8. **Root aliases.** Current `crate::Here`, `credential`, `scripted`,
   `connect`, `parts_with_session`, `choose_reviewer`, `reviewer_model`,
   `failed` and `fail` sometimes resolve through imports/functions in
   `main.rs`. Replace them with the defining package API or a local boundary
   conversion. Audit `super::*`, nested quota modules and closures too, not
   merely a `crate::` grep. Keep the quota loader with switching initially.

9. **Placeholder lookup.** Move `placeholders.rs` and its tests with
   session-runtime in step 6c, not with settings in step 4b. Its direct `cli`
   and `hub` dependencies preserve the hub-marker snapshot versus live hub
   lookup distinction. Neither application-settings nor existing cli gains
   an upward dependency; command-adapters owns commands that need settings.
10. **Headless configuration.** Before step 5b, split the `tui::Configure`
   implementation and TUI-specific value conversions out of `configure/` into
   terminal-entry (temporarily keep that adapter in main until step 7a).
   configuration-host retains `hub::Configure` and headless operations with
   terminal-independent inputs/results. hub-entry therefore reaches no TUI
   dependency through configuration-host. Keep both adapters' existing tests
   and verify the normal dependency closure before each move.
11. **Hub and extension-case entry back edges.** Hub `serve` constructs a
   configuration-host seam today. Put that part in hub-entry, not existing
   cli: configuration-host already depends on cli. Non-serve hub commands
   go to command-adapters with an injected connector; root dispatch supplies it.
   Extension-case `run` currently calls `shutdown::install` and
   `session_command::new_session`. Its case API must accept a session-run
   closure and a script-validation closure. The runtime implements signal
   and session ownership behind that closure; root composition supplies
   both. Extensions never acquires a runtime/settings dependency.

Use the existing loop and doors contracts wherever they already express the
operation. A new port must describe a real consumer operation, not be an
all-purpose AppContext trait or service locator. Retain today's thread,
lock, cancellation and drop ordering. The final extraction can leave
switch/reload/runtime mutually referring to modules *inside session-runtime*;
those are one coherent session lifecycle, not a cross-package cycle.

Unit tests follow their feature and continue to reach it through its public
interface. Assembly tests in `test_support.rs` are split into feature-local
fixtures; only truly shared generic fixtures go to existing fakes. Never
create a dev-dependency back to `main`. Cross-feature unit tests such as
`live_tests`, `scripted_session_tests`, reviewer, read-signals entry, metadata,
feedback writer, timing, exit state and terminal silent-exit tests follow the
entry/API they exercise. During the move retain them in `main` until their
new public interface is available; no temporary deletion is allowed.

## Tests: classify the whole current tree

Classes:

- **L — lower-layer:** can run against a smaller package's public API without
  executing Fiber. A migration must preserve the same inputs, fault injection
  and asserted outcomes; a replacement that only checks a helper is not equal.
- **P — program:** retain a real executable/PTY/hub test. Selection can later
  depend on the named package families below, not all workspace packages.
- **A — always core:** run for every non-doc code change, even when only one
  area of test files changes. Also run when a compiled-in document selects
  the application. Pure docs retain today's docs-only route.

The following is an exhaustive area disposition, not a claim that an entire
screen suite can be replaced with in-memory drawing tests. Read each target's
module declarations and each test's setup, actual launch site and assertions;
searching only for `CARGO_BIN_EXE` misses launches through `support::Setup`,
`pty::Run`, extension_harness and hub_start. Those helpers were included in
the inspection. A body with process signals, executable discovery, real shell
completion, PTY transport, installed paths or process cleanup stays P.

For naming package families in the table:

- **Core:** `contract`, `support`, `config`, `log`, `loop`,
  application-settings, session-runtime and executable composition (`main`).
  Any Core production change selects all program areas initially.
- **Terminal:** `tui`, `picture`, terminal-entry, terminal-extensions, doors.
- **Models:** `provider`, `routing`, installed `providers/` packages.
- **Services:** session-services, extensions, mcp, tools, jobs, worktree,
  keeper-runtime, installed `extensions/` packages.
- **Commands:** invocation, existing cli, command-adapters, configuration-host, hub, hub-entry.

These are conservative semantic input sets, not just direct Rust imports.
Every row also includes the dependencies of its named packages, its own test
sources, compiled-in inputs and the shared fixtures it reads. Common config,
log or event changes therefore fan out widely on purpose. A package not yet
assigned, or a dependency whose consumption is not explained, selects all.

| Current area (all children unless stated) | Disposition and named inputs for P | Lower-layer work and coverage that must remain |
| --- | --- | --- |
| `commands/` | P: Core, Commands, Terminal, Models, Services. Many command tests attach or start a session. | Move parser/argument examples only to invocation if they exercise no real shell/process boundary. Keep actual commands, startup failure/exit, stdout errors, changed-files editor, setup/import and remote operations as P. `install_script`, `release_install`, `release_pack`, `release_notes`, `update` remain installed/release command tests; scripts/manifests/release workflow changes still run everything. |
| `delegation/` | P: Core, Models, Services, doors, hub, invocation, cli. | Keep ask, worktree, provider-message/final-message, supervision and tool-mode paths through actual child processes. New service port tests may move non-process cases, but do not replace parent/child lifetime and routed-message assertions with mock callbacks. |
| `extension_host/` | P: Core, Services, Commands, Models, Terminal. | Registration/preparation cases may become L through session-services or configuration-host once the same event/hook path is callable. Keep real process extensions, repository approval/load, extension case driver, shutdown, terminal callbacks and reload/resume wiring. No blanket move of this directory. |
| `hub_daemon/` | P: Core, hub, doors, cli, invocation, configuration-host, Models, Services, terminal-entry, tui. | Keep socket ownership, env, pairing/remote terminal, restart/feed, cross-version stop, keeper and shutdown tests through the real hub/keeper executables. Pure protocol tests already have lower owners; don't downgrade these process proofs. |
| `providers/` | P: Core, Models, Services, Commands, Terminal. | Request construction/parser tests can be L in provider/routing; installed provider scripts still run via extensions. Retain login/credential signal and timeout, picker keys/names, model switch, hub-env and real binary request assembly as P. Preserve live tests' current opt-in/ignored status; narrowing must not enable paid network calls. |
| `screens/` | P: Core, Terminal, Models, Services, Commands. | Keep all present screen bodies as P unless a separately demonstrated equivalent lower seam exists. They prove attachment, input delivery, event ordering, terminal restoration and actual drawing together. Screens are not merely snapshots. |
| `screen_looks/` | P: Core, Terminal, Services, Models, Commands. | The capture/frame-pairing driver self-tests in `look.rs` (for example `the_completed_frame_before_the_finished_title_is_paired_backward` and `no_completed_frame_by_the_deadline_names_the_last_frame`) are L candidates in shared test-driver support. They feed an attached synthetic PTY, not Fiber. Preserve publication/deadline behaviour, including the timeout diagnostic. Actual `one_turn`/`started_run` look, swapped view and interaction tests stay P; no coverage credit for replacing them with a widget snapshot. |
| `session_turns/` | P: Core, Services, Models, hub, doors, invocation, cli, terminal-entry, tui. | Keep internal command, continuation, search/list/message, reload, resume, rewind, keeper loss, stop/retry and descendant ownership paths. Move a case to session-runtime only if it observes the same durable log through that public entry and contains no executable/signal/attachment assertion. |
| `tool_calls/` | P: Core, Services, Models, Commands, Terminal. | Individual result formatting or request conversion cases may become L in tools/mcp/services, but approval, sandbox, MCP login/elicit/remote/view, watchers, output tails and cancellation retain their actual process/reviewer/client paths. Security assertions are not cosmetic. |
| `timings/` | A, unchanged target including all 12 module files | Diagnostic event/timing presence is functional coverage, not a wall-time assertion. Preserve feature combinations, startup, log, job, MCP, tool, worktree and TUI paths; keep feature-off behaviour. No savings assumed here. |
| `hub_service.rs` | P: cli, hub, doors, invocation, application-settings, support, main | Real executable/platform service installation path. Preserve platform guards and manager fixtures. Not a reason to run model/renderer tests. |
| `loop_job_cancel.rs` | A | End-to-end cancellation/cleanup safety. Keep the program path, not merely loop unit tests. |
| `reviewer_disabled.rs` | A | Assembled binary event stream and ordering; retain even for another area's test-only edit. |
| `state_permissions.rs` | A | Startup tightens state permissions and reports notices through the real hub. Keep the startup and process-group proof. |
| `main_journeys.rs`, `main_journeys/` | Existing separately scheduled program journeys; full existing schedule, no new pre-merge saving | The target declares `test = false`. Preserve the explicit journey invocation and reporting; a nextest filter is not a substitute. Never count this as ordinary tests removed by selection. |
| `look_diff.rs` | L tool entry, preserve current script-only/ignored invocation | It compares supplied captures through vt100; it need not launch Fiber. Move the comparator/entry with a test-driver library only after `scripts/look-diff` is updated atomically. Do not start running its ignored entry in ordinary nextest. |
| `leak_probe.rs` | Script-only program probe, unchanged | Intentionally leaks for the leak-scan self-test. Keep its explicit ignored-only invocation and bounded cleanup. Do not run on every ordinary code change or treat it as missing coverage. |
| `support/`, `extension_harness/` | Inputs, not independently runnable areas | All importing targets run after a shared helper change. Extract the generic PTY/capture driver to fakes (or a dedicated test-driver crate if fakes' boundaries reject it), retaining per-test process identity, watchdog and cleanup. No product dependency on it. |
| `completion/` | Inputs to commands completion tests | Bash/fish/zsh drivers must still execute their real shells against installed completion output. Follow the owning commands target, not a fake test target named `completion`. |
| `fixtures/`, `install_fixture/`, `release_pack_fixture/` | Inputs to every target that includes/reads them | Copy or compile in through declared readers, retain fixture executable modes and shell behaviour. A changed unindexed fixture selects all. No independent area test filter. |

Both executable unit targets are A during the pilot. After extraction, keep
an explicit composition smoke set in `main`: parse/dispatch help and errors,
a fake-provider ask through the executable with persisted result, hub/session
start and attach, keeper executable discovery and shutdown. Select existing
cases that already prove these paths; add only a missing public-path proof.
Do not invent a second end-to-end copy of a case already retained as A.
The unit-target part of A shrinks only as its existing tests move, not by
skipping them. Pin the final smoke identities in the follow-up review.

### How a lower-layer move preserves coverage

Before moving a case, record old binary/test identity, inputs, observable
assertions, process/fault dependencies, and new identity. Run both temporarily
against the same fault (or the original bug's breaking edit). The new test
must fail with the fix removed. Assert persisted events, output, refusal or
cleanup through the public entry, not that an internal callback ran. Move the
case only then, delete the old identity in the same patch and retain a real
program smoke test if it alone checks executable wiring. If equivalence is
uncertain, leave it P. Mutation coverage in a listed file stays in the
owning crate, as required by `docs/testing/mutants.md`. Preserve platform
coverage, fault hooks, ignored tests and separately scheduled probes.

### Test-only changes

The first selection change recognizes only the nine P directories named in
the replay below. A diff confined to one area's files runs **that whole area
plus A**, not that file alone and not individual functions. A diff across two
areas runs their union plus A. A source edit mixed in selects the old wider
set. This is deliberately smaller in scope than a general semantic selector.

Area `main.rs`, snapshots and private area fixtures belong to that area only
when no other area includes them. An include/read edge from another target
adds that target. Shared support, extension_harness, cross-area imports,
root integration files, manifests, generated files, renames with unresolved
old owners and unknown paths fall back to all of `main` (or all workspace
tests for globally unknown paths). Resolve both old and new paths for moves
and deletions. A zero-match filter fails closed. Compiler-discovered targets
must all have an assignment; no silent default exclusion.

After extraction, changes confined to a package's tests can run that package
and declared fixture consumers, under today's test-only crate rule. Remaining
program tests can still run by area plus A. A shared test-driver edit selects
all its consumers. This does not change bug-red, mutation, stress, live-test,
platform, journey, release, or backstop scheduling.

## Savings: local replay, not a claimed CI speedup

### Population and method

Replay **all 340 first-parent merged changes** whose commit subjects end in
`(#number)` returned by:

```sh
git log --first-parent --format='%H %s' \
  --since=2026-12-13T00:00:00Z 1cf468573f125cc77de796f8d711fb06ca140412
```

Newest: `1cf468573f125cc77de796f8d711fb06ca140412` (#6889).
Oldest returned: `717ebc3eb7b0960c515a500d4da30095edb3b11e` (#6073).
Git's date traversal, including commit timestamp ordering, defines this
population; it is not the ticket's 259-package-change population. Include
docs and infrastructure changes in the denominator rather than selecting
only changes that benefit. Use each commit's first parent diff, not its
possibly unrelated branch tip. Hold the inspected tree's area layout and
workspace graph fixed: this is a counterfactual replay of today's proposal
on historical paths, not a claim the proposed boundaries existed then.

The baseline model reads workspace path dependencies from manifests, follows
normal dependencies transitively and dev-only dependencies one hop; test-only
crate paths do not expand normally. Manifests, scripts, workflows, lockfile,
toolchain/gate config, unknown paths and first-party packages select main.
Plain docs do not. A conservative literal include scan marks compiled-in
inputs; any such changed input selects main. This approximation selects main
for 299 changes. It deliberately does not replace xtask's compiler-aware
mapping or claim its 299 is an exact reproduction of historical CI.

The *narrowed subset* is exact and does not depend on that approximation:
each of its 18 diffs contains only plain docs and files below the nine
current main integration areas. The present crate rule necessarily selects
main for each. Everything else retains baseline selection. That makes the
estimated reduction independent of uncertain dependency fan-out elsewhere.

For each selected target, sum its historical per-test means from
`test-seconds.csv` at data commit `3408ae79503a6649292d8d613fa1281f9c01ee3d`.
Add neither maxima nor rerun counts. Main's total is **1,299.839 seconds**.
Retained A weighs **86.141 seconds**, including both executable unit sets,
timings and the three root safety targets. All remaining ordinary root
coverage stays selected as before; targets absent from the timing data are
not assigned a made-up cost.

| Area | Historical summed seconds | Narrowed changes selecting it |
| --- | ---: | ---: |
| commands | 128.967 | 1 |
| delegation | 108.030 | 2 |
| extension_host | 125.934 | 1 |
| hub_daemon | 124.944 | 2 |
| providers | 97.322 | 2 |
| screen_looks | 155.880 | 1 |
| screens | 316.858 | 9 |
| session_turns | 97.266 | 0 |
| tool_calls | 58.497 | 2 |

Counts overlap for two multi-area changes. Narrowed commit/area pairs,
retained here so the replay can be audited without a scratch artifact:

```text
34d2a56530 hub_daemon
8c2718613c providers
33c6ec7b6a screens
cdb1c91a4c screens
014dffa074 screen_looks
1c17367bed screens
9555271f29 screens
0838115655 tool_calls
14856a1041 delegation,extension_host
9c6e667104 screens
7142a975f0 commands
203fd72044 screens
dc76dcf3fc hub_daemon,tool_calls
a727221c33 delegation
ad20fb20e1 screens
fa5517816f screens
8bdc6caab8 screens
e66666e111 providers
```

For each of these commits:

```text
saved = 1299.839 - 86.141 - sum(seconds of selected areas)
```

The 18 savings sum to **17,806.475 seconds = 296.775 test-minutes**.
Across 340 merges that is **52.372 test-seconds = 0.873 summed test-minutes
per merge**. The modeled selected-main baseline is 388,651.861 seconds;
the reduction is 4.58% of that modeled main work, not of elapsed checks.
Using the ticket's single-run weights instead would be a different estimate;
we do not present the two as confirmation of one timing measurement.

### Job time beside summed test time

Summed test time adds every test's duration; tests run side by side, so job
time is shorter. Run 52153700810 gives the ratio used here: 1,491 summed
seconds in 374 seconds of job time, about 4 to 1. It is one run, so each job
time below is an estimate.

| Saving, per merged change | Summed test seconds | Job seconds |
| --- | ---: | ---: |
| Step 1 | 52 | about 13 |
| Steps 1 and 8b | 66 | about 17 |
| Bar | not comparable | 30 |

### Replaying step 8b

Replaying the named-package table of [the area
dispositions](#tests-classify-the-whole-current-tree) over the same 340
changes adds **about 77 summed test-minutes** to step 1's 297, taking the
total to about 66 summed seconds, or 17 seconds of job time, per merged
change. Assumption: today's crates stand in for the packages not yet split
out, and any change to `crates/main/src` runs everything. The savings come
from 43 changes. The script is in
[`research/main-split-trial/README.md`](../research/main-split-trial/README.md).

### Failure replay changed the proposal

The local JUnit extract contains 108 failure/rerun records, 72 in main,
across 11 main failure SHAs. Two records match merged-population SHAs exactly.
For available branch SHAs, compare the branch to its merge base with the
inspected main; for an ancestor of main use its own parent diff. Nine SHAs
are available locally, two are not. Only one of the available failure
records has a diff eligible for the proposed area-only rule.

An initially considered rule, “only the changed integration area”, **would
miss** the recorded failure at `de005c822c4fb22d9c077c724f248d5199b52b55`:

```text
main::bin/fiber
read_signals::tests::a_reap_between_the_mark_and_the_advance_leaves_no_park_to_advance
```

That commit changes only `tests/screens/journeys.rs`. It does not establish
that the change caused the failure, nor whether it is random. It does show
coverage the naive narrower check would have lost. Therefore both executable
unit targets remain A. With the revised rule, **zero known available failure
records are omitted; one eligible record is retained by A**. The other
available failure diffs fall back to the old broad selection.

Unavailable commits: `56b48a76f0becf7d17e6dfe05b8af731a87940f1` and
`9758785b6a619463089d2da71e034bdafd1ccec7`. The local extract is sampled,
messages are missing, and failures across unrelated branches do not prove
absence of risk. Do not describe this as “all historical failures caught”.
At review, fiber should replay the same classifier against complete
new-break/JUnit data and classify any omission before agreeing to build it.
No GitHub logs or artifacts were fetched in this job.

### Reproduction recipe

The calculation needs Python's standard library and local git, no compiler.
The following reproduces the narrowed population and weighted saving (the
approximate 299-change baseline count is not needed for this calculation):

```python
import csv, io, re, subprocess
from collections import Counter

def git(*args):
    return subprocess.check_output(["git", *args], text=True)

head = "1cf468573f125cc77de796f8d711fb06ca140412"
data = "3408ae79503a6649292d8d613fa1281f9c01ee3d"
areas = set("commands delegation extension_host hub_daemon providers "
            "screen_looks screens session_turns tool_calls".split())
weights = Counter()
for row in csv.DictReader(io.StringIO(git("show", data + ":test-seconds.csv"))):
    binary = row["binary"]
    if binary == "main" or binary.startswith("main::"):
        weights[binary.split("::", 1)[-1]] += float(row["mean_seconds"])
mandatory = {"bin/fiber", "bin/fiber-keeper", "timings",
             "reviewer_disabled", "loop_job_cancel", "state_permissions"}

def selected(paths):
    result = set()
    for path in paths:
        if path.endswith(".md") or path.startswith(("docs/", "research/")):
            continue  # Check compiled-in readers before using this on new heads.
        match = re.match(r"crates/main/tests/([^/]+)/", path)
        if not match or match[1] not in areas:
            return None
        result.add(match[1])
    return result or None

population = []
for line in git("log", "--first-parent", "--format=%H %s",
                "--since=2026-12-13T00:00:00Z", head).splitlines():
    sha, title = line.split(" ", 1)
    if re.search(r"\(#\d+\)$", title):
        population.append(sha)
savings = []
for sha in population:
    paths = git("diff-tree", "--no-commit-id", "--name-only", "-r",
                sha + "^", sha).splitlines()
    chosen = selected(paths)
    if chosen:
        value = sum(weights.values()) - sum(weights[a] for a in chosen | mandatory)
        savings.append(value)
        print(sha[:10], ",".join(sorted(chosen)), round(value, 3))
print(len(population), len(savings), round(sum(savings), 3))
# 340 18 17806.475
```

The actual local replay also scanned literal `include_str!`/`include_bytes!`
inputs before permitting doc exclusions; none changes the 18 pairs above.
Production selection must use the existing compiler-derived input mapping,
not this abbreviated Python regex. For failure reproduction, read
`junit-failures.csv` at the same data commit, restrict binary to `main::`,
resolve each SHA locally, obtain the diff as described above, and compare its
binary to `selected(paths) | mandatory`; unavailable SHAs are reported,
never silently counted as passes.

## Order, per-step saving and stop points

All steps preserve the old broad fallback and a green main between patches.
An extraction patch itself changes manifests and therefore runs everything.
No patch temporarily disables tests. A source move without a test move does
not earn a fictional share of main's integration-test cost.

| Step | Deliverable and completion criterion | Incremental test saving in the 340-change replay | Compilation saving / reason to do it |
| --- | --- | --- | --- |
| 0 | Shadow plan output only: area identities, fixture consumers and A are compared to the existing selected tests; complete failure replay, second-role agreement. | 0 | No saving; detects mapping errors without weakening the check. |
| 1 (first build) | Test-only nine-area selection plus A; pilot and rollback switch. Source changes unchanged. **Not expected to meet its bar: about 13 job-seconds against 30.** | 296.775 summed test-minutes total; 0.873 per merged change, about 13 seconds of job time. | Usually none: Cargo may still compile all main integration targets unless build enumeration is narrowed as well. Record this, do not claim skipped execution saves linking. |
| 2 | First source split: terminal-extensions and adjacent tests. **Not recommended: [trialled](#trial-does-moving-code-out-of-main-make-builds-faster), bar missed.** | 0 additional credited. Later unit-test-only edits can avoid main; no per-feature timing estimate available. | Measured: a unit-test edit builds 52% faster, a source edit 97% slower, because main's integration tests are rebuilt too. |
| 3a / 3b | keeper-runtime including adoption, then invocation including dynamic completion. Shared ID validation first, version input explicit. Each is independently revertible. | 0 additional credited for each; existing main program coverage remains. | Stops keeper source being compiled independently through both executable module roots; argv tests no longer compile session logic. Thin roots may still relink. |
| 4a / 4b | Extract routing reads, then application-settings and the sandbox latch seam. Keep these as two patches; no all-feature facade. | 0 additional credited for each. | Settings/credential tests gain smaller targets; shared routing changes still fan out widely, intentionally. This stage enables configuration-host without importing the runtime knot. |
| 5a / 5b | Extract repository-set loader and MCP declaration formatting; move configuration-host and its tests next. | 0 additional credited for each. | Configure/model-list tests need no session assembly/keeper binary. Snapshot and fault-input paths stay valid. |
| 6a / 6b / 6c | Prepare service consumer ports in place (delegate launch, MCP late registration, model host); move session-services; move session-runtime. | 0 additional credited for each until cases demonstrably move lower. | The runtime depends on services, never vice versa. Tool/delegate/MCP adapter tests can compile without terminal/argv/root; runtime tests compile no terminal UI. |
| 7a / 7b / 7c | Move terminal-entry; move command-adapters/hub-entry adapters; move extension-case adapters and remove feature functions from executable roots. | 0 additional credited for each. | Command/terminal setup tests get dedicated targets. Main is finally just composition; roots remain cheap but real binary links are unavoidable. |
| 8a | Move only proven lower-layer cases: synthetic PTY driver self-tests first, then public-entry cases one area per patch. Keep wiring proofs. | Not measured. Upper bound for the entire current screen_looks target is 155.880 seconds per selected run, **not** the saving from its small movable subset. | Can avoid building Fiber for driver tests; remaining program cases still build it. Re-time each moved identity, don't divide by source lines. |
| 8b | Enable named-package selection of P areas, one reviewed row at a time, only with complete dependency/input mapping and paired failure replay. | Replayed at about 77 summed test-minutes, to about 17 job-seconds per merged change with step 1 ([assumption](#replaying-step-8b)); not measured in CI. Conservative table has wide overlaps; many Core changes will still run everything. | Build selected test targets rather than an unrestricted main no-run build; measure binary link counts. Do not infer test scope from the executable's Cargo dependency closure alone. |

The trial does not support steps 2–7 as a way to faster builds; the
compilation column above is the design's expectation, not a measurement, except
for step 2. Steps 2–7 are the whole source split, not an optional single new library
leaving the rest in main. They deliberately claim compilation isolation,
not unmeasured execution savings. There are also **7** historical diffs confined
to main's source unit-test files and plain docs in this population. Count
recursively below `crates/main/src/`: a unit-test file ends in `_tests.rs`
or `/tests.rs`; a plain doc starts with `docs/` or ends in `.md`. Among the
340 first-parent merged changes from the replay above, 53 touch at least one
such unit-test file: **7** contain only these files and plain docs, and
**46** also touch other files. The 53 is not a test-only count. Their future
saving depends on which feature tests move and on retained composition
smokes; this is an opportunity to measure, not another 7 full suites
credited as saved. Test-only extraction benefits do not remove main for
production changes to a package main normally depends on.

After step 2, stop and review if three paired measurements show no smaller
incremental test build or if API glue exceeds the moved logic. Prefer the
existing package when its ownership fits (routing, extensions, cli), not a
new crate for every file. If a step exceeds its quiet window, merge the
behaviour-preserving seam first and reschedule just the mechanical move.
Do not keep half-moved files or disabled old tests on main.

### Measuring the bar and compilation

Before building step 1, shadow both selectors on at least 30 consecutive
merged heads, including docs, scripts and no-benefit changes. For each head,
record old/new target and test identities, selected platforms/features,
runner class, summed test seconds, nextest job elapsed, build/link elapsed,
setup and cache state. The control is the old selection on the **same head**,
not last week's unrelated CI run. During the pilot execute the broader plan
as non-gating shadow work while the existing backstop remains gating as
specified today. Charge routine selector/build/setup overhead to the new
plan. Exclude extra experimental control work from the production saving,
but report it separately.

Primary bar: arithmetic mean, over all 30 or more merged heads, of
`sum(old gated job elapsed minutes) - sum(new gated job elapsed minutes)`
for the jobs affected by selection, with other gated jobs unchanged. Must be
at least **0.5 minutes per merged change**, and no unexplained omitted
failure. Also publish median merge-check critical-path duration and queue
wait separately: summed work is not latency, nor free runner minutes money
saved. The replay's 0.873 *test-work* minutes does not prove this bar is met.
If it fails, revert step 1's filter and pause the rest; keep the design and
measurements, not an unproven narrower gate.

For source moves measure base/head at recorded SHAs, same runner/cache state
and command, at least three interleaved pairs as `docs/performance.md`
requires. Measure a representative public unit-test-only edit, a feature
source edit, and a clean build separately. Use `cargo ... --timings` for
compile-only timing and nextest with the same package/test inputs for total
time; record rustc invocations, library compilation and executable/test
linking. Use the host's build slot for those later measurements. Test-only
edits must not unnecessarily compile main; production edits can legitimately
relink both shipped executables. No clean-build speedup, memory saving or
specific compile seconds has been measured here. Inspect release profile
package overrides when moving code out of main so a package split does not
silently change shipped optimization, size budgets or allocator behaviour.

## Quiet periods and coordination

“Quiet” means no concurrent edits/merges to the named move surface, not
stopping sessions or taking the installed binary down. Develop semantic
seams before reserving a window. Windows below are engineering estimates,
not measured implementation durations. A three-hour move that is not ready
is aborted/rescheduled, never extended into a multi-day freeze.

**For every row, open-ticket list: to be filled by fiber at review.** There
is no authenticated issue inventory in this job. Fiber should list the
actual open ticket IDs whose diff touches these files, mark which must merge
first, and reserve the window only then. Unrelated tickets can wait or merge
normally; do not freeze the whole project on a guess. t-2321 is a known
same-test-layout coordination item: merge it first if review has committed
to it; otherwise it waits through step 1's small window and rebases onto the
new map. Always use the actual main layout at the start of each move.

| Step | Move surface to compare with open ticket diffs | Merge-first / can-wait rule; maximum quiet window |
| --- | --- | --- |
| 0–1 | `xtask/src/select*`, test index/compiled-input mapping, selector tests, `scripts/check`, check-selection script tests, `.github/workflows/ci.yml`, `.config/nextest.toml`; owning CI doc in the follow-up | No quiet period: add the map without moving test bodies. Same-selector semantic fixes merge first; test-content fixes need no pause. Open-ticket list to be filled by fiber at review. |
| 2 | `crates/main/src/tui_extensions*`, `tui_vm_thread*` including child modules; new package manifest/lib; main module imports; workspace manifest/lock and profile overrides | Merge fixes changing callback/cancel ownership first. Other terminal features can wait for a mechanical two-hour move. Open-ticket list to be filled by fiber at review. |
| 3a | `keeper*`, keeper_restore tests, `session_id*`, both executable roots, contract ID validation, new keeper manifest, main manifest, packaging/discovery fixtures | Merge protocol/adoption/cleanup fixes first; unrelated UI work can wait or merge outside this surface. Two hours. Open-ticket list to be filled by fiber at review. |
| 3b | `cli*`, `completion*`, `dynamic_complete*` in main src, invocation manifest/lib, both roots' ID imports, commands completion fixture readers | Merge flag/completion grammar changes first. Pure command implementation changes can wait or merge elsewhere. Two hours. Open-ticket list to be filled by fiber at review. |
| 4a | routing source/manifests, `switch` reads and tests, `read_signals*`, configure/model_list callers | Cancellation/start-race fixes first. No quiet period for preparatory ports; at most two hours for relocation. Open-ticket list to be filled by fiber at review. |
| 4b | `settings*`, `compaction*`, `prompt_files*`, `workspace_match*`, `startup*`, per_run in parts, reload latch, new settings manifest | Schema/default/reload atomicity fixes first. No quiet period for data/port preparation; two hours for the file move. Open-ticket list to be filled by fiber at review. |
| 5a | extensions repository loader API, `session_extensions*`, MCP declaration helpers and tests, configure hooks/tools callers | Repository approval and declaration correctness fixes first. No quiet period for extraction behind compatible APIs. Open-ticket list to be filled by fiber at review. |
| 5b | `configure*` recursively, `model_list*`, `theme_setting*`, terminal/hub callers, configuration-host manifest and tests | Configuration write/login/logout fixes first; unrelated screen work waits only on changed callers. Two hours. Open-ticket list to be filled by fiber at review. |
| 6a | `builtin*`, `delegates*`, `mcp_servers*`, `model_host*`, `settings` toggle, `parts*`, `switch*`, `reload*` | Cleanup, refusal, credential and reload correctness fixes first. No quiet period: small compatible port changes, one service per patch. Open-ticket list to be filled by fiber at review. |
| 6b | Those service files, `session_extensions*`, service manifest, their unit fixtures and runtime callers | Same merge-first rule; reserve up to three hours only after 6a is green. Runtime feature work waits/rebases rather than lengthening this move. Open-ticket list to be filled by fiber at review. |
| 6c | `parts*`, `placeholders*`, `switch/`, `switch.rs`, `reload*`, `session_command*`, `resume*`, `rewind*`, `continue_session*`, `shutdown*`, `late_emit*`, `reap*`, `startup_log*`, moved headless functions from main | Session/reload/shutdown bugs merge first. Prepare interfaces without quiet, move files in at most three hours. Open-ticket list to be filled by fiber at review. |
| 7a | `open*`, `launch*`, terminal/hub-client functions and feedback writer in main, terminal-entry manifest/tests | Terminal restoration/startup bugs first. At most two hours for move. Open-ticket list to be filled by fiber at review. |
| 7b | `hub_command*`, `reviewer_evidence*`, command adapters in main, hub-entry manifest, command-adapters manifest, existing cli callers/tests | Command correctness fixes first; invocation grammar work waits for caller rebase. At most two hours. Open-ticket list to be filled by fiber at review. |
| 7c | `case/`, `case.rs`, existing extensions entry/tests, final executable roots/manifests | Extension-case correctness fixes first. At most two hours; no whole-project freeze. Open-ticket list to be filled by fiber at review. |
| 8a | One test area at a time, `support/pty*`, capture helpers, fakes/test-driver manifest and callers, scripts/look-diff for its entry | Test flake repairs first; t-2321 must be settled before renaming targets. At most two hours per area move. No quiet for new parallel lower-layer proofs before deletion. Open-ticket list to be filled by fiber at review. |
| 8b | selector/mapping/tests/workflow surface from step 1, new package/fixture reader assignments | No quiet period and no source move. Competing selector changes merge first; same second-role agreement needed for every narrowed row. Open-ticket list to be filled by fiber at review. |

Every new-package move also touches root `Cargo.toml`, `Cargo.lock`, the
source/destination manifests, relevant release-profile overrides, compiled-in
input readers, module declarations and architecture ownership text. Avoid
holding those global files quiet throughout the project: update them only in
the individual mechanical-move window. Keep a rename/identity map so open
bug-red and flake tickets can rebase without losing their regression test.

## Proposed owning-document wording (text only)

Apply only in the follow-up that implements the corresponding boundary;
none of these edits is made by this design pull request.

### `docs/architecture.md`

Retain the main row's promise, elaborated as:

> `main`: The executable composition roots for `fiber` and `fiber-keeper`.
> Installs process-wide crash/allocator facilities, parses argv through
> invocation, constructs concrete dependencies once, dispatches to a door,
> and emits the final exit status. Holds no feature logic. Session assembly
> and lifecycle belong to session-runtime; terminal launch belongs to
> terminal-entry. Libraries never depend on main.

Add rows matching the ownership table: invocation owns grammar/completion;
keeper-runtime owns keeper transport/adoption; terminal-extensions owns the
callback worker; application-settings owns application input conversion;
configuration-host implements configuration seams; session-services owns
session tool/extension/delegate/MCP adapters; session-runtime owns assembly,
switch/reload and lifecycle; terminal-entry owns terminal launch and hub-client attachment; hub-entry owns
hub-process startup with its configuration seam. Extend routing with shared credential-read cancellation, extensions
with repository-set preparation and extension-case entry. command-adapters
owns the moved command adapters above existing cli. Retain existing cli's
lower-layer promise: invocation -> cli never reaches loop or provider.
The application
settings and services ports must not give contract application behaviour.

Proposed replacement/addition in **The call rules**, applied per extraction:

> Existing lower-layer call rules remain unchanged except that routing's
> consumers are no longer limited to main. routing may be used by
> configuration-host, session-services, session-runtime, terminal-entry,
> command-adapters and main. Its credential-read ownership and dependencies
> are as in the Source table. routing remains the provider-construction
> owner; session-runtime may hold provider and extensions types together
> without constructing providers independently.
> Each new application crate's permitted direct workspace dependencies are
> exactly those in the Source table (support is universally permitted).
> In particular keeper-runtime may depend on config, doors and loop:
> keeper_restore::take currently consumes loop::Resumed, and keeper child
> binding and path discovery use doors/config. This is not session assembly.
> invocation may depend on extensions for package-name completion.
> configuration-host may depend on doors and log for remote socket
> classification, diagnostics, session lookup and lock labels; it may not
> depend on tui. session-runtime may depend on cli for project selection and
> fix formatting and hub for append_exited and the placeholder marker.
> application-settings may not depend on cli or hub; placeholders belong to
> session-runtime. cli gains no upward dependencies. command-adapters may
> depend on routing, mcp, tools and application-settings; invocation never
> depends on command-adapters. Only main depends on picture.

The follow-up must encode each table row as the quoted crate-edge allow-list
format used by the owning document and update the xtask rule in the same
patch. These are explicit new application-layer grants, not a relaxation of
existing cli, hub, tui, loop or other lower-layer rules.

### `docs/ci.md`

For step 2, replace the terminal dependency-isolation bullet with:

> Only `tui`, `terminal-extensions`, `terminal-entry` and `main` may have
> `ratatui` or `crossterm` in their normal dependency tree
> (`cargo xtask tui-isolation`). The two terminal adapter crates are the
> only new exceptions. configuration-host and hub-entry remain excluded.

Update `xtask`'s TUI isolation member list in step 2 alongside that wording;
add terminal-entry when step 7a lands. Run `cargo xtask tui-isolation` after
steps 2, 5b, 7a and 7b, including checking that configuration-host and
hub-entry have no transitive TUI dependency. Step 5b must first leave the TUI
adapter in main and move only the headless implementation. Do not add either
headless crate to the allow-list. `cargo xtask image-isolation` remains
unchanged: only picture and main may contain the image dependency tree;
image dispatch remains in main, never session-runtime. Run it after step 6c.
Run `cargo xtask crate-edges` for every source extraction with the corresponding
architecture allow-list update; do not disable it to permit a move.

Proposed addition to Selection for step 1:

> A diff confined to explicitly indexed integration-test areas in main runs
> the union of those whole areas and the always-core set. Both executable
> unit targets, timings, reviewer_disabled, loop_job_cancel and
> state_permissions remain in that set. Shared helpers select every reader.
> A production change, unresolved reader, unknown/deleted owner or unassigned
> executable test target falls back to the existing wider selection. Global
> unknown paths still run every workspace test. A selected filter with no
> tests fails the check. This does not alter other checks' selection.

Only after steps 8a/8b and a second role's agreement, add:

> Program test areas have explicit named production-package and input
> dependencies, including runtime packages/assets and transitive readers,
> in addition to Cargo dependencies. Changes select the union of those
> readers plus the always-core set. Lower-layer tests run in their owning
> package. A test-only change selects its whole area or owning package and
> its fixture consumers. Unassigned or unknown paths select everything.
> Adding a test target without an assignment fails selection closed.

Retain without qualification:

> The backstop on main runs every test, on its existing platform and feature
> matrix, regardless of the pull-request selection. Explicit journeys,
> ignored/script probes, live tests and release checks keep their separately
> specified schedules. A selection failure fails CI, never skips a check.

## Decision requested at review

Stop the source split as a way to faster builds: its first step missed the
trial's bar. Step 1 is not expected to meet its 0.5-minute bar, with or without
step 8b, so do not build it on this arithmetic. The paragraph below is what the
design asks of review if either is taken up anyway.

Approve the ownership/DAG and the bounded pilot, not an immediate general
semantic test selector. Fiber must supply open-ticket coordination lists,
complete failure replay where available, and obtain the second role's
agreement before any narrower pre-merge check is built. The 0.5-minute bar
is a chosen investment threshold, not a historical measurement. If it passes,
finish the source split in the small moves above; retain broad program
coverage until each further narrowing earns its own evidence.
