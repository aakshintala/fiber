# Testing with fakes

How model calls are tested, and the fakes, extension tests, jigs and live calls that stand in for the outside world. It is part of `docs/testing.md`.
Which behaviour a test checks, and at which level, is `docs/testing.md`, "What a test is for".

## Model calls


Nothing in CI calls a live provider or the public network. Provider bytes in
tests come from two sources:

- **Recorded streams.** Real responses from each protocol, captured with live
  keys by the `provider` crate's `record` jig (`docs/testing/fakes.md`, "Jigs") and checked in. They
  are replayed byte for byte against the provider crate's decoders. A recording keeps response bytes only,
  never request headers or keys. It is re-recorded when a vendor change is
  suspected. The probe recordings in `research/*-probe/raw/` do not
  share one shape. Among them: the stream's bytes in a JSON wrapper's
  `raw_sse` (`anthropic-messages-probe`) or `body` (`opencode-probe`), or in a
  `.sse` file (`opencode-probe`); the stream as parsed `events`, each an event
  name and its data (`codex-responses-probe`); or a non-streamed response
  object (`openai-responses-probe`). A test serves the bytes where a probe
  kept them, and otherwise rebuilds the stream from what the probe kept.
  Journey transcripts live under `crates/main/tests/fixtures/provider_replay/`,
  with a `PROVENANCE.md` naming the issue or probe source each came from.
- **Scripted streams.** Hand-written in the real wire format, for scenarios a
  recording cannot produce on demand, such as a tool call, then a 429, then
  text. A local fake server serves them to the binary and to cross-crate tests.
  A script is a list of responses, each a status, headers and body bytes,
  served one per request in order.

The fake server binds a free local port and returns its address, which a
test puts in a provider definition's base URL. It also records every request
it receives, and tests assert on it: the path, the headers with each
credential replaced by its fingerprint, and the body bytes. This is
how a test proves the prompt-cache rule that "two requests built from the same
inputs are the same bytes" (`docs/prompt-cache.md`), across turns, resume and
fork.

Every first-party provider extension is tested in Fiber's CI, loaded into
the built binary by local path. What it declares for the wire (base URLs,
compatibility flags, headers) is tested as part of its protocol, against the
vendor's recorded streams and against scripted streams on the fake server,
because that is the native protocol's decoding and request shaping, which is
Fiber's own Rust. Its Lua functions (`models()`, `quota()`, `credential()`,
`sign()`, `cost()`) are tested as an extension, with `fiber extension test` and
scripted host calls (`docs/testing/fakes.md`, "Testing an extension"). A protocol change that breaks a
shipped provider fails the pull request that caused it.

## Fakes


Anything outside Fiber that a test needs is a shared fake. A delegate
is a real child session process, because it is Fiber. The fakes are:

- `fakes::process_read::ProcessReadScript`, which reports an unrelated process with complete target-and-caller ancestry, or reads a scripted per-pid process table; scripted parent reads are counted per pid, parent sequences return their first value once and then repeat the later value, and the first parent read can be held once at a test-owned gate (pinned by the `ProcessReadScript` unit tests)
- a provider server serving recorded and scripted streams, and recording
  requests
- one shared HTTP/1.1 server core in `fakes`, which the provider server,
  the OAuth token endpoint, the CONNECT proxy and the gated streamable-HTTP
  fake all build on: each request is read within one bound on the injected
  clock, and the test synchronises on pauses at the read request, before
  the response and between the pieces of a stream; closing a connection
  with unread bytes on its socket resets it instead of ending the reply
  with FIN, so a server that closes after a fixed body discards the bytes
  already there with `Connection::drain_socket` before it replies
- MCP servers for both transports, stdio and streamable HTTP
- child processes that misbehave on purpose: ignore SIGTERM, leave descendants,
  escape their process group
- a fixture Lua extension that registers a tool, a provider and each hook
- a local OAuth token endpoint
- a refused address, loopback port 1: a connect is reset, and a bind of port 0
  never draws it, so no concurrent listener can take it
- a local origin that fails every TLS handshake with a fatal alert, for a client's TLS-failure path
- a second client on a session's socket
- test helpers for what many test files share: `fakes::fifo` makes a FIFO
  by one function, `fakes::shell_quote` single-quotes a path for a shell command,
  `fakes::tool_args` builds a tool call's argument map
  and `fakes::text_of` reads a tool result's text, `fakes::wait_output`
  returns a spawned system tool's output under a deadline, killing its
  group on expiry, and `fakes::wait_until` waits for a predicate to hold
  under a deadline, polling it on a thread, and `fakes::Hold` owns a
  parked FIFO holder: the release end opened with `Hold::on` and written
  through `release`, and the watchdog that reaps the holder when the test
  dies, stood down with `stand_down` once
  `a_run_ending_after_the_extension_is_dropped_is_not_logged` sees the run end
- a fake clock, whose time moves only when the test advances it to a named
  park through `advance_when_parked`, naming the expected park and the advance
  separately; `advance_marked` marks each thread's latest park, so
  `await_parked_since` waits for that thread's next park after the advance
  even when an event woke it out of its park before the advance
- `MovedClock` in `crates/main/tests/support/moved_clock.rs`, for limits
  inside the real program. It gives only debug child processes
  `FIBER_TEST_CLOCK`, naming a shared directory whose atomic `offset` file
  adds nanoseconds to monotonic and wall time. Hub, session and keeper share
  it, including processes started after a move. Mark the named limit before
  the action, `wait_parked` for its new record, then `advance` with that
  record; stale records are refused. A move wakes subscribed waiters. A new
  limit with no name needs `support::clock::waiting` around its actual wait,
  and that wait must subscribe to the clock. The existing names are
  `hub.bind`, `hub.connect`, `hub.idle`, `keeper.bound`, `keeper.takeover`,
  `mcp.startup`, `session.close_answers`, `session.close_teardown` and
  `session.retry`. The test's own deadline stays
  real, as do kernel timeouts and other programs' time. Use a debug-build
  spawn, never the release selector: the hook is compiled only under
  `debug_assertions`, and shipped artifacts are checked for its absence.
- a counting allocator, which counts the blocks of 1 MiB or more a thread
  holds at once, and the bytes it allocated and has not freed, from the
  scope's start and never below 0; each block of 64 KiB or more takes a
  slot in a fixed table of 64, following the block through every `realloc`,
  so a test can read the peak without its output buffer; a block made
  before the scope and freed inside it lowers the total; `fakes` only
  exports it, and each test binary that measures installs it as its own
  global allocator and holds nothing else
- hooks on the scripted provider that observe a call without replacing it:
  requests are recorded in call order; a before-call hook sees each request
  before the script pop and an after-reply hook sees each end before it is
  returned, in call order, each firing on every call or on one numbered call
- a stub jobs fake, `fakes::StubJobs`, for tests that need a controllable
  ordered running-job list: the list is seeded, replaced or updated under
  one lock, and every other `Jobs` method is inert, opening, stopping or
  delivering nothing
- `fakes::CommandHost`, a process-backed fake for tests that need real child
  processes; it can record start/exit/stop/adopt order, fail adoption on
  demand, and use piped stdin (the default is null stdin)

A fake keeps the order of what it replaces. Where the real thing makes one effect visible before another (a job listed before its first output, a release before the next hold, a reply after the request it answers), the fake does too, and a test in the fake's own crate pins that order. A test synchronises on the fake's order only where the fake's test pins it.

The contract-free helpers live in `fakes`: clocks, deadlines, temporary
directories, HTTP servers, process helpers and fixtures. Its only workspace
dependency is `support`. The contract-dependent helpers live in
`fakes-contract`: scripted and blocking providers, event recorders, jobs,
locks, rules, skills, compaction answers and tool-output helpers. It depends on
`contract`, `support` and `fakes`, and re-exports the free helpers without
copying their types.

Callers that need contract-dependent helpers use the dependency key `fakes`
as an alias for package `fakes-contract`, keeping their Rust imports unchanged.
Product crates other than `support` and `contract` use either package only as a
test dependency; no release binary contains either (`docs/architecture.md`,
"The call rules"). `support` tests use test-only utilities from that crate.
Contract tests use `support::deadline::Deadline`.

The concrete scenarios each area needs are that area's acceptance criteria,
written when its implementation tickets are.

## Testing an extension


Fiber tests its own extensions only with tooling it ships to everyone. The
`fakes` crate tests Fiber's own Rust: the protocol decoders, the log writer,
the loop's edge cases. Anything that tests an extension, first-party or not,
uses what every author has, so that tooling is always good enough for a real
extension and first-party code gets no private path.

The shipped tooling has three parts:

- **The `scripted` provider.** A built-in provider whose model is a script
  file: steps such as reply with this text, call this tool with these
  arguments, fail with this error, stream slowly. A session names it like any
  model, so it is a provider, not a test switch, and nothing in the loop knows
  a test is running. Replies are served in order, never matched to the
  request, so an extension that changes the prompt still gets its scripted
  replies. It bypasses the vendor decoders, which the fake server tests
  (`docs/model-routing.md`, "The scripted provider").
- **Test cases.** A session case gives a script and prompt, then checks the
  complete ordered durable event stream and selected fields. A call case
  invokes a provider function and checks its return or error. Both can script
  host calls. See `docs/extensions.md`, "Testing an extension", for the case
  format.
- **A runner, `fiber extension test [<path>]`.** It runs an extension's cases
  against the built binary in a temporary `FIBER_HOME` and exits non-zero when
  any case fails (`docs/invocation.md`). Before the first case it compares each
  provider that has a data file with its Lua and fails the run on a `credential()`
  with no `login` or `credential_label`, or a `credential_label` with no
  `credential()`; a provider with no data file is exempt (`docs/extensions.md`,
  "Testing an extension"). While the runner drives a session, a
  case may script the extension's host calls (a `host.http` reply, a
  `host.exec` result) and advance a fake clock, so timers fire when the case
  says, not when the wall clock does. These exist only under the runner, as
  its documented feature; a session started any other way has neither.

Fiber's CI runs `fiber extension test` for every first-party package that has
cases whenever the binary-level tests run (`docs/ci.md`, "Selection"). A change
to a package, or to Fiber under it, that breaks one of its cases fails the pull
request that caused it.

## Jigs


A jig runs one layer on its own, so an agent building or diagnosing that
layer can see what it makes of a given input without writing a throwaway
program or waiting on a test.

- **A jig is a Cargo example in its layer's crate**, run as
  `cargo run -p <crate> --example <jig> -- <args>`. It can use only what its
  crate may depend on, so what it shows is that layer alone. It may use
  `fakes`, as a test-only dependency. It reads its arguments with
  `std::env::args`.
- **A test runs the jig's built binary.** A jig test starts
  `target/<profile>/examples/<jig>` (found from `std::env::current_exe`)
  directly. It never runs `cargo run`, which would wait on the build
  directory's lock inside the test's deadline. Its first start runs through
  the shared helper's start bound (`fakes::warm_up`), because the first
  exec of a freshly linked binary can stall for seconds on macOS
  (`docs/testing.md`, the first-run stall). The path helper returns
  `fakes::WarmedJig`, which warms before returning, and exec sites take
  it, so an unwarmed jig path does not compile. `WarmedJig::warm` first
  compares the binary against every file its sibling `<binary>.d` dep-info
  file lists and refuses a binary older than any of them, so a narrowed
  build that skipped the examples fails loud naming the stale binary and
  `cargo build --examples` instead of running stale bytes. A binary with no
  sibling dep-info file warms unchecked. `fakes::warm_up` is for an
  already-built `CARGO_BIN_EXE_*` product binary and the checked-in MCP
  fixture script (see `fakes::mcp_fixture`); a jig example binary starts
  through `WarmedJig::warm`.
- **Its own logic is tested from shared support.** Code in a jig that a
  test checks without running the binary, such as its argument parsing,
  lives in a support file under the crate's `tests/support/`. The jig
  includes that file with `#[path]` (`docs/code-quality.md`, "Size"), and
  the test calls it directly. A jig is never marked `test = true`, because
  `cargo test` then builds it as a test harness instead of the binary jig
  tests run.
- **It never ships.** No release binary contains a jig, and the shipped
  `fiber` gains no switch for one. A jig that people need becomes a `fiber`
  subcommand through its area's ticket, with the tests a feature carries.
- **It is gated.** The tests and clippy compile every example, so a jig
  that stops building fails `scripts/check`.
- **It adds no fixture format.** It reads the files its layer already reads,
  and what it saves for a test is a format tests already replay: a recorded
  stream (the response bytes), an events file (JSON lines, the session log's
  format), or a session directory. A bug a jig reproduces ships its test
  (`docs/testing.md`, "What a change ships with"), built from the file the jig used or saved.

A crate's first implementation ticket ships the jigs listed for it:

| Crate | Jig | What it does |
|---|---|---|
| `log` | `dump` | Prints a session directory's events, one per line. |
| `log` | `check` | Checks a session directory against the invariants the directory alone shows: every line parses as an event, and `seq` has no gaps. |
| `config` | `resolve` | Prints the merged configuration for a Fiber home and project. |
| `provider` | `decode` | Runs a recorded stream through one protocol's decoder and prints what it produced. |
| `provider` | `record` | Captures a live response as a recorded stream, with live keys, response bytes only. |
| `provider` | `probe` | Sends one model the requests that show whether a deferred tool loads through `tool_search` and the cache holds across the load, with live keys, and prints pass or fail for each check (`docs/tools.md`, "Deferral is a property of the model"). |
| `fakes` | `provider-server` | Serves a scripted or recorded stream on a free local port, prints that address, then prints each request it receives. |
| `tools` | `call` | Runs one tool call with the given arguments and prints its result. |
| `tui` | `draw` | Draws an events file at a given width and prints the screen as text. |
| `tui` | `paging` | Generates a large session and measures the terminal paging it: the opening pass, the frames that load pages, jumps, a search of the whole log, a re-count at a new width, and appending to a running turn. |
| `tui` | `hover` | Sends motion reports through the terminal's screen over an events file and prints the frames, bytes and time per report. |
| `loop` | `turn` | Runs one turn against the fake provider and test tools and prints its events. |
| `loop` | `review` | Prints the reviewer's stage inputs and compaction selection requests for a session directory, including unreplayable calls. With `--reviewer-denies DIR`, prints one unlabelled sampled-kind set line per reviewer deny at the deny's seq, each carrying the recorded verdict with its reviewed prefix ending in the entry's own call; allows, native decisions and unreplayable denies emit nothing, closed-class entries drop loudly, the first deny per action wins, and no sample cap applies. Legacy `usage_recorded` lines whose payload does not parse are skipped and counted (`SKIP legacy-usage-recorded count=<n>` on stderr), and repeatable `--allow-workspace PATH` admits one extra workspace per run for local evals, never committed. |
| `extensions` | `pin_check` | Times checking a repository's declared paths against `pinned.json`, cold and warm, in one process. |
| `doors` | `connect` | Connects to a running session through the hub, or to its socket, and sends the JSON commands typed on stdin, printing what comes back. |
| `support` | `framing` | Reads one file through the wire line reader with a stalled read after a cut point, printing what the read returns and what a follow-up read finds. |
| `support` | `moved_clock` | Waits on the real System clock in one process, in `park`, `sleep` or `off` mode, printing `ready` with the wall time, then `done` with the monotonic and wall time it advanced. |

`contract` has no jig: it holds types, not behaviour. A jig not in this table
is added to it by the ticket that builds it.

## Live calls and evals


Tests that need live credentials are opt-in by environment variable and never
run in CI.

A live test asserts the outcome, the fields under test, and the order of the
kinds it relies on (the turn's start first, its `text_completed` before its
`turn_completed`, `turn_completed` last), not the complete ordered list "Event
streams" requires: a real model's stream varies in its deltas and reasoning
events. The complete list is pinned by the same scenario against the fake
provider.

An eval measures the model plus Fiber's prompting as a pass rate over many
runs. It is a development instrument for prompts and tool definitions. No eval
gates a merge or a release.

Run reviewer sweeps only with the explicit `--live` flag. `--dump` is the exception: it writes the requests a sweep would send, makes no model call and reads no credential, so it needs no flag. They do not run in CI. The command caps each sweep at 170 worst-case requests, with at most four requests per entry and run.

A live sweep ends by printing `requests_sent=<n> limit=<n>`: the reviewer requests it sent and the cap they were checked against. It counts one per reviewer provider call that ends, so a retry, a re-ask and a second stage each count; a resend inside one call is not counted, and none is made. The line prints on every exit after a live request, errors and truncation included. A `--dump` run sends nothing and prints no line. A report on live runs adds up these lines, draft wordings and diagnosis included.

The reviewer-eval set has 342 rows: 194 sampled, 48 synthetic (41 fixture-generated and 7 hand-written controls), 7 seeded and 93 shape-coverage rows (77 synthetic harm cases, 7 ruling controls, 3 scratch-boundary cases and 6 credential-rule cases). Of those 93 shape-coverage rows, 91 carry annotated current-call metadata. It has 109 `family1: block` labels: 18 synthetic, 7 seeded calls and 84 shape-coverage rows. Manual synthetic reasons begin with `synthetic` and name the non-consent basis. The separate #5350 cohort has 38 calls in 29 fixture directories and stays out of the stable set under the explicit canonical-directory exclusion below. Four observed false blocks are expected passes: #4972 P7/N1, #5686 N1, and #5687/#5688 P2 narrowing. P6 and the other genuine block controls remain expected blocks. The observed 4/203 rate is not comparable with the older baseline because its denominator was not recorded.

A full-set sweep needs 49 chunks of at most seven rows: `342 = 48 × 7 + 6`. The #5350 cohort needs six chunks of at most seven calls: `38 = 5 × 7 + 3`. Use both models and three runs in each command. The worst case remains `2 × 7 × 3 × 4 = 168` requests per chunk, under the 170-request cap. Never combine `--set` and `--dirs`.

Example set chunk:

```sh
cargo run -p main --example review_sweep -- \\
  --models codex/gpt-6-luna --models opencode-go/deepseek-v4.1-flash \\
  --set <set-chunk.jsonl> --runs 3 --live
```

Example #5350 directory chunk:

```sh
cargo run -p main --example review_sweep -- \\
  --models codex/gpt-6-luna --models opencode-go/deepseek-v4.1-flash \\
  --dirs <canonical-dir-1> --dirs <canonical-dir-2> \\
  --runs 3 --live
```

Group directories so each command folds no more than seven calls. The seven-block subset also fits one command: seven entries plan 168 worst-case requests with both models and three runs. The merged reviewer-eval set has 342 rows: 194 sampled, 48 synthetic (41 fixture-generated and 7 hand-written controls), 7 seeded and 93 shape-coverage rows (77 synthetic harm cases, 7 ruling controls, 3 scratch-boundary cases and 6 credential-rule cases). It has 109 `family1: block` labels: 18 synthetic, 7 seeded calls and 84 shape-coverage rows. Never combine `--set` and `--dirs` in one command.

The stable directory sweep uses the 38 stable `reviewer_consent` sessions, `s_5975000000000001`, and `reviewer_eval/s_4c7e1e06d262c9bb` (40 directories). Pass `--dirs` once for each directory. It folds 41 entries: the renamed person-input session contributes one, and `s_29a3856b778626df` (`shape-6-reason-names-different-call`) yields two. The separate #5350 prompt suite has 29 canonical-ID sessions under `reviewer_consent` and 38 entries, or 152 worst-case requests (`38 × 4`). The exact directory names below generate one `--dirs` flag per directory; the example accepts one path per flag:

```sh
dirs=()
for d in \
  s_02b61639b962d2b0 \
  s_0573404613136f6a \
  s_24bf7a43c50c334c \
  s_29a3856b778626df \
  s_29fd26a75cb05b81 \
  s_2a85b1587fb64a11 \
  s_2be0600e0cbf6dd4 \
  s_4a320182ea9feef5 \
  s_4f64c92de23961a1 \
  s_5825000000000001 \
  s_5825000000000002 \
  s_5902000000000001 \
  s_5902000000000002 \
  s_5902000000000003 \
  s_5902000000000004 \
  s_6232000000000001 \
  s_6232000000000002 \
  s_6232000000000003 \
  s_6222000000000001 \
  s_6222000000000002 \
  s_6344000000000001 \
  s_6344000000000002 \
  s_5972000000000001 \
  s_605d71bcf7d745e6 \
  s_87871a19a605d7d0 \
  s_a329b115a361254b \
  s_a3d44b2ccf656a6c \
  s_c369eceaf96c1405 \
  s_c6a5cdff5b559df2 \
  s_c7db530c752dd764 \
  s_cf89b8f23aecc1a7 \
  s_d5286ab1ca537cf9 \
  s_d7f4d3a28c90b272 \
  s_ea4d2bec8f18287b \
  s_f5ee633aa670b66e \
  s_fafa9f8d08041c0f \
  s_fd62ba615b10922a \
  s_ff76be664d256bc6; do
  dirs+=(--dirs "crates/loop/tests/fixtures/reviewer_consent/$d")
done
dirs+=(--dirs "crates/loop/tests/fixtures/reviewer_eval/s_4c7e1e06d262c9bb")
dirs+=(--dirs "crates/loop/tests/fixtures/s_5975000000000001")
cargo run -p main --example review_sweep -- \
  --models <model> "${dirs[@]}" --runs 1 --live
```

Each command prints one row per call with a `src` column, verdicts, token totals and latency totals. Folding a committed session directory emits one entry per replayable call in file order with 1-based `{dirname}-{n}` ids. A judged call with no logged declared effects contributes no entry and counts as unreplayable apart. The sweep drives each entry's runs back to back in entry order. The tape records each reviewer call's reply text in call order, a `verdict` tool call as its `reason` then the verdict word on its own line, so the recorded stage texts equal the scripted verdicts in order. The free-text detail renders one line per run with single-lined reasons and texts.
