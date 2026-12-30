# The modules

The modules Fiber is made of, and the rules about which may call which. This is
what is true now, not a plan. It is settled by
[What modules exist, and who may call whom?](https://github.com/aakshintala/fiber/issues/7);
that ticket's resolution holds the rationale and the rejected alternatives.

Vocabulary is `GLOSSARY.md`. Watcher, driver, participant, seam, hook, session,
turn, event and tool call mean what it says there and nothing else.

How Fiber is started, the commands a driver may send, and which process runs
what are `docs/invocation.md`.

## Three kinds of participant

Everything that touches a running session is one of three things.

- **Watcher** — reads events, cannot reply. The terminal's rendering,
  `fiber ask`'s stdout, a future GUI, a log shipper. A watcher may be
  absent, slow, or added later, and nothing about the session changes.
- **Driver** — sends commands in. The terminal's input handling, a GUI, a
  parent session driving its delegate. A driver may only send commands Fiber defines.
- **Participant** — is asked during a turn and may refuse or change what
  happens. Tools, providers and extension hooks. A participant's answer
  changes the turn.

Map premise 5 ("Fiber is a set of modules with defined API semantics and no
cross-module reach. The TUI is an ordinary consumer of the event stream, with
no privilege a second GUI client would not have.") governs watchers and
drivers absolutely. Participants are a deliberate, named exception whose
entire surface is the three seams below.

An extension can be all three. Its watchers are watchers, the driver commands
it sends are a driver's, and only its tools, providers and hooks are
participants (`docs/extensions.md`).

**The terminal is a watcher and a driver, never a participant.** When the loop
needs an answer from a human it emits a request and waits for a reply
command. The terminal is one possible answerer; a calling harness is another,
answering identically. The TUI reads the same event stream as every other
client, through the hub (`docs/invocation.md`, "Processes"), so it holds no
private path to state; anything it renders exists in this contract, as an
ephemeral event where it is display-only.

## The modules

| Module | Job |
|---|---|
| `contract` | The vocabulary every other module speaks: what an event looks like, what a command looks like, and what a tool, a provider and a hook must each be able to do, and the clock seam and the `Cancel` trait, re-exported from `support`. It contains no behaviour beyond checking that a value fits the vocabulary, and pure conversions of its own values, such as a wall time to milliseconds or to a UTC date. It also holds caller attribution and the `from_session` refusal, which `hub` and `doors` must decide alike and neither may take from the other. Parsing a command line (`CommandLine::deserialize`) and matching an answer to an interaction (`Interaction::fit`) count as checking that a value fits. |
| `support` | Shared mechanisms with no domain knowledge: clock traits, process and manual clocks, deadlines and clock waits; the cancel signal and trait; process groups, ancestry and socket identity; poison-tolerant locks, admission and stoppable reads; line framing and counted body reads; one-line text and pacing; stable project keys; lowercase hex, percent-decoding and SHA-256; the PKCE verifier and challenge, and reading and answering one loopback callback request; id generation, atomic writes, scrubbed `git` commands, Unix socket setup, starting child processes one at a time, and the websocket frame codec and accept key that `hub` and `net` share. |
| `log` | Owns the session directory. The only thing that opens `events.jsonl`, holds the lock, mints `seq` and decides fsync order. Also hands events to whoever is watching. |
| `diag` | The diagnostics leaf: the writer behind the per-process files in `logs/`, the operation timer (`diag::timed`) every timed place goes through, and the usage, rate and allocation folds. `log` re-exports its paths, and `tui` depends on it instead of on `log`. |
| `loop` | Runs turns and steps (`docs/loop.md`). The only thing that decides what happens next. |
| `provider` | Talks to model APIs: wire formats, credentials, streaming. Reached only through the provider seam. |
| `tools` | Runs the built-in tools that act on the workspace and the session: shell, file edits, search, web fetch, `ask_user`, session messaging and `tool_search`. Reached only through the tool seam. |
| `mcp` | The MCP client: both transports, OAuth, the cached tool lists and `mcp_resources` (`docs/mcp.md`). Reached only through the tool seam. |
| `jobs` | Background jobs and delegates: starting, watching and stopping them, and the delegate runner. The runner receives injected closures for worktree creation, worktree finishing and child launch; `main` supplies Fiber's closures, with worktree operations through `doors` (`docs/delegates.md`). Reached only through the tool seam. |
| `net` | The TLS configuration every HTTPS call uses: the platform verifier, or on Linux, when the system store has no certificates, Mozilla's roots compiled in through ureq (`docs/dependencies.md`), and the connector that keeps each request's socket so another thread can close it ("Cancellation"), with the connect and idle limits (`docs/model-routing.md`, "When a model call fails"), and the hub client's websocket transport (`docs/invocation.md`, "What the hub speaks"). |
| `worktree` | Creates and removes the git worktrees sessions and delegates run in, by running the `git` program (`docs/invocation.md`, "Isolation"). |
| `extensions` | The runtime loads and hosts extension code, and wires what extensions register into the three seams; the installer installs, updates, removes and resolves extensions from a local path, git or a release; the approvals store keeps repository approvals for code a repository ships (`docs/extensions.md`, "Code a repository ships"); the model catalog holds the providers extensions register as data and the session's model chosen from them (`docs/model-routing.md`, "Naming a model"); it also runs extension test cases (`docs/extensions.md`, "Testing an extension"). |
| `routing` | Model routing: picks the model for a session or a switch, looks up its credential, starts its Lua provider, builds its `Provider`, and finds the reviewer. The one module that uses `config`, `extensions` and `provider` together. `main` calls it at startup and when a session switches models. |
| `tui` | Draws the terminal, in its own process, as a client of the hub. Watches events, sends commands, knows nothing else. |
| `config` | Reads the configuration files in [Fiber home](state.md) and the repository's `.fiber/` ([Configuration](configuration.md)). Answers questions; never asks any. |
| `hub` | Lists, starts and resumes sessions and relays every client connection to a session's socket, over its local socket and, when installed with a port, a websocket on `127.0.0.1` that authenticates each device by token (`docs/invocation.md`, "The hub"). Answers configuration reads and writes through a trait `hub` defines and `main` supplies, using the existing configuration implementation. The same trait supplies file search, device-code login, and the one-time import on the hub's machine. Holds no session and no push credential; does no TLS. |
| `doors` | The hub client: a client's list of hubs and its connections (`docs/invocation.md`, "Several hubs"). Also `fiber ask` (argv or stdin in, JSON lines out), and the internal session command that it, the hub and a parent run. Which doors exist and what a driver may send is `docs/invocation.md`; this page only fixes that none has a privilege the TUI lacks. |
| `picture` | The image child (`docs/invocation.md`, "Processes"): decodes, refuses, fits and re-encodes one image under the limits in `docs/model-routing.md`, "Image limits", counts a PDF's pages and cuts a page range, and converts a stored JPEG or WebP to PNG for the terminal (`fiber image --png`). Only `main` depends on it, so no session process runs image code. |
| `cli` | Every command that does not run a session: `login`, `logout`, `doctor`, `approve`, `sessions`, `sessions export`, `sessions delete`, `sessions prune`, `sessions search`, `models`, `extension install/update/remove/reinstall/list/test`, `config get/set`, `hub add`, `hub remove`, `hub install`, `hub uninstall`, `hub status`, `hub refresh`, `hub pair`, `hub token list` and `hub token revoke`, `update` (with `--channel`) and `upgrade` today, and top-level `stop`. `upgrade` runs the same command as `update`. It also reads and refreshes the model lists that `fiber models` and the terminal's model picker show. `main` dispatches to it. |
| `main` | The composition root. Parses argv, builds everything once, picks a door. No feature logic. |

### Why contract exists

Everything else points one direction: the loop calling down into providers,
tools and extensions, with nothing calling back up — except that an extension
mid-turn needs to ask Fiber something, such as what is in the session. That is
a call upward, and it is the one thing that would make the dependency graph
circular. Putting the types and the seam definitions in a module that depends
on nothing, and that everything else depends on, breaks that cycle: the
extension talks to `contract`, not to `loop`.

## The call rules

The following call rules describe workspace dependencies only.

`support` depends on nothing in the workspace, and every crate may depend on
it; the rules below leave it out because it holds no domain knowledge.
`contract` depends only on `support`. Every crate except `picture`, `support`, `fakes`, `bench` and `xtask` depends on it.
`picture` depends on nothing in the workspace. `config`
depends only on `contract`. `diag` depends only on `contract`. `log` depends
on `contract` and `diag`. `provider`, `tools`, `mcp`, `jobs` and
`extensions` depend on `contract` and never on `loop`, on each other, or on
`tui`. `extensions` also depends on `config`, for what an extension reads
while it runs; `tools` also depends on `config`, for where a project's
protected-path state lives in Fiber home. `tools` also uses `config` for
reviewer notes. `extensions` also depends on `log`'s reading side, to replay
the log to watchers at session end and to derive the project key.
`support` implements stable project keys; `log::project_key` forwards to
that helper, which extension package loading and `doors` worktree layout
use. `loop`
depends on `contract`, `log` and the three seams, and never on `tui`, `doors`
or `main`. `hub` and `doors` depend on `contract` and on `log`'s reading side.
`hub` also uses `log` to open and append archive events and to hold and
delete session logs, while `doors` uses its hold and read APIs when
managing worktrees. `cli` uses `log` for project and session selection,
feedback and pruning. File opening, appending, locking and deletion remain
implemented in `log`; `hub` and `doors` never depend on `loop`, `provider`,
`tools`, `mcp`, `jobs` or `extensions`. `tui` depends on `contract` and on `diag`, which holds the
diagnostic writer, and never on `loop`, `provider`, `tools`, `mcp`, `jobs`,
`extensions` or `log`. `doors` also depends on `config` and `net` for the hub client.
It uses `config` for project worktree layout, the run directory, and hub
settings and credentials, and `net` for remote hub connections.
`cli` depends on `contract`, `log`, `config`, `doors` and
`extensions`, and never on `loop`. `worktree` depends only on `contract`, and
`jobs`, `doors` and `cli` may depend on it. `net` depends only on `contract`
and ureq's TLS stack, the crates already in its tree through ureq included,
and `provider`, `tools`, `mcp`, `extensions` and `doors` may depend on it,
so `hub` and `tui` still do no TLS. `routing` depends on `contract`,
`config`, `extensions` and `provider`, and is the only crate that depends on
both `extensions` and `provider`; only `main` depends on it. `main` depends on
everything, and nothing depends on `main`.

`fakes` holds the contract-free helpers that tests and jigs run against
(`docs/testing.md`, "Fakes" and "Jigs"). `fakes` depends only on `support` in the workspace.
`fakes-contract` holds the contract-dependent fakes and re-exports the free
helpers. `fakes-contract` depends on `contract`, `support` and `fakes`.
Neither helper crate is a module. Product crates other than `support` and
`contract` may take either as a test-only dependency, never a normal one; no
release binary contains either. The tests in `support` use its own test-only
utilities, and the contract tests use `support::deadline::Deadline`; neither crate
depends on a helper crate. The normal helper dependency points only from
`fakes-contract` to `fakes`.
Callers needing domain fakes alias package `fakes-contract` under dependency
key `fakes`.

`bench` holds the benchmark harness behind `docs/performance.md` as its
`bench` example. It is not a module and nothing ships in it. It takes the
Fiber crates it measures through, plus `fakes`, as dev-dependencies only,
and no release binary contains it.

When a module needs code that sits in a module it may not call, `contract`
defines a trait and `main` injects the implementation: `Sessions`, the socket
client in `doors` that `tools` uses for the session tools, `Images`, the
image child's driver in `tools` that `doors` and `mcp` use for pasted and MCP
images, `Scan`, the session log search in `log` that `tools` uses for
`session_search`, `SearchBackend`, the Lua search backend in `extensions`
that `tools` uses for Fiber's own `web_search`, `Skills`, skill
discovery in `loop` that `tools` uses for `skill`, `PersonalSourceCheck`,
the already-read and header-validity skill checks in `loop` that `config`
uses for `import`, and `TokenFiles`, credential
files in `config` that `mcp` uses for remote servers' OAuth tokens, and `HostModel`,
the session's model call in `main` that `extensions` uses for `host.model`, `HostDelegate`,
the session's delegate start in `main` that `extensions` uses for `host.delegate`, and `CommandHost`,
the shell host in `main` that `tools` uses for keeper runs. `KeeperProbe`
is defined in `hub` and `main` injects it for the feed's keeper set and
`stop_keepers`. The delegate runner also receives three closures from
`main`: `jobs::CreateWorktree` creates delegate worktrees,
`contract::jobs::FinishWorktree` finishes them, and `jobs::Launch` builds
the child command (`crates/main/src/delegates.rs`).

1. Calls point one way. If A may call B, B may never call A. B answers, or it
   emits an event and A picks it up.
2. `loop` is the only module that decides what happens next.
3. Only `log` opens the session directory, holds the lock, or mints `seq`.
4. `loop` never names a tool, a vendor or a provider. It reasons about what a
   tool is allowed to do, never about which tool it is. The reviewer history
   renderer is the exception: it recognises `write` and `edit` solely to omit
   and restore their text under the budget rule in `docs/permissions.md`,
   "What it is shown" (D-3053-2). It does not decide permission by tool name.
   An audit of the
   archived Zig tree found about 211 string literals naming
   built-in tools inside `src/core/` production code, plus a core enum listing
   every built-in by name
   ([Core reasons about tool kinds, not builtin names](https://github.com/aakshintala/fiber-zig/issues/138)).
5. Only `config` reads configuration files ([Configuration](configuration.md)),
   `SYSTEM.md` and `APPEND_SYSTEM.md` included, and only `config` knows the
   layout of Fiber home.
   `main` distributes what it returns at startup. What an extension reads
   while it runs, such as a secret through `host.secret`, a manifest or the
   cached model list, `extensions` asks `config` for itself.
6. `main` holds no feature logic.

## How the boundaries are enforced

Fiber is a cargo workspace with one crate per module. Each crate's
manifest lists what it may use, so a call the rules above forbid does
not compile — it is a build failure, not a lint finding or a review
comment. The rationale is
[Module boundaries are crate boundaries](adr/0002-module-boundaries-are-crate-boundaries.md);
the measurements are on
[issue #7](https://github.com/aakshintala/fiber/issues/7#issuecomment-5756970986).
This is why `contract`'s only normal workspace dependency is `support`: a cycle between
crates is a build failure, so the module holding the shared types has to sit at the
bottom.

Manifests enforce the call rules and rule 1. Rules 3, 4 and 5 name what code
inside an allowed crate may do, which a manifest cannot see, so `cargo xtask`
checks them by grep in `scripts/check`: an open of `events.jsonl` or a
`sessions/` path outside `log`, a Fiber-home path outside `config`, and a
built-in tool's name in `loop`. Rules 2 and 6 are checked in review.

## The three seams

### Tool seam

"run this and give me a result." Fiber's own built-in tools are compiled in
and register through this seam exactly as an extension's would. An extension
registering the same name replaces the built-in, and **the replacement is
recorded in the session log** (`replaced` on `preamble_built`,
`docs/events.md`), so a headless caller, a resumed session and an
audit all see it. The loop asks the registry for a name and runs what comes
back; it never learns whether the answer was Fiber's or an extension's.
An extension runs a tool through the same registry with `host.tool`: the
inner call takes the deny steps and the tool hooks, is logged as a call of
its own, and is never sent to the model as one of its calls
(`docs/extensions.md`, "Running a tool").

### Provider seam

"send this to a model and stream back actions." A provider is an extension
over a native wire protocol; see `docs/model-routing.md` and
[ADR 0007](adr/0007-protocols-are-native-providers-are-extensions.md).
A provider extension's Lua functions, `models()`, `quota()`, `credential()`,
`sign()` and `cost()`, reach the `provider` module through this seam, wired by
`extensions`, so `provider` never depends on `extensions`. `sign()` is the one
called on the request path, and `credential()` only when the cached token has
already expired (`docs/model-routing.md`, "Keys, tokens and OAuth").

### Hook seam

"here is what is about to happen: allow it, change it, or refuse it."
Synchronous: the loop stops, asks, waits and honours the answer, under a
timeout Fiber enforces. The hook points are `docs/extensions.md`, "Hooks". A hook is Lua in the
session's process and answers inside the turn, under the hook's timeout: the one it declared, or the extension's
`hook_timeout_ms` when the person set it (`docs/configuration.md`).

## Asking a human

**Anything Fiber itself needs from a human goes through the contract. A
medium-specific surface may only add capability a client is free not to
offer.**

Fiber ships one closed, versioned set of interactions — approval, confirm,
select, multi-select, text input and form — carried on the same
request events the loop uses to ask a human anything, and answerable by any
connected client including a headless one. An extension raises the same
interactions, and may also send status and widget lines as data for a client
to show or ignore.

A session never ships drawing code to a client. An extension that draws
carries a TUI extension, or a half for whatever other surface it draws on,
which runs in that client's process and reaches its session only through the
event stream and driver commands (`docs/extensions.md`, "Commands and
screens"). What a TUI extension may draw is the TUI's to settle.

What an approval actually asks about, and what answers it when nobody is at
the keyboard, is `docs/permissions.md`. How the model asks the person a
question, and what happens when a program drives the session, is
`docs/tools.md`, "Asking the person".

## Concurrency

Settled by
[The threading and streaming model](https://github.com/aakshintala/fiber/issues/9);
the rationale and the rejected runtimes are
[ADR 0004](adr/0004-blocking-threads-no-async-runtime.md).

### What a thread is here, and what owning means

A thread is a worker inside the Fiber process. It does one thing at a time and
parks — asleep, costing nothing — until something wakes it. Fiber needs
several because some work blocks: reading a model's answer off the network
takes twenty seconds, and nothing else can happen on that worker meanwhile.

**Owning** a piece of state means exactly one worker may touch it, and
everyone else asks that worker. It is the whole of Fiber's concurrency
discipline: the rules below say who owns what, and nothing else is shared.

Fiber uses blocking threads and no async runtime.

### The threads

| Thread | Owns | Lives |
|---|---|---|
| loop | the turn: what happens next, and every durable event | the session |
| two per client | one reads its commands and answers them, one writes its events | the connection |
| one per running tool call | that call's subprocess and its output | the call |
| signals | the process's SIGTERM, SIGINT and SIGHUP, and end of file on a delegate's lifeline; it starts a shutdown (`docs/invocation.md`, "Shutdown") | the process |
| accept | the session's socket: it accepts each connection and starts that client's two threads | the session |
| status | `session_status`: it folds the log as it is written into the session's status line (`docs/events.md`) | the session |
| status-git | one branch read for `session_status.git`, handing its result to the status thread | only while a read is in flight; the status thread joins it before folding its result |
| printer | the session's stdout, as a watcher: the `fiber ask` run's output, and the hub's drain of a hub-started session | the session |
| one per blocking wait | one wait and nothing else: a command's exit, a web fetch's deadline, one Lua host call's HTTP request, a background refresh, a switch's credential read, a stdio MCP server's process start, the shutdown bound | the wait |
| late-cost | Pending cost lookups: a call recorded without the vendor's own figure gets one lookup 30 seconds later on the session's clock (`docs/model-routing.md`, "Cost"). The thread calls `cost()` and hands any figure back; only the loop writes it | the session, from the first deferred lookup until the loop stops; an in-flight lookup may finish after the loop stops |

A client is a reader and a writer on the session's socket, and every client
is the same code. `fiber ask`'s stdout is not a client: it only receives, so
it is a watcher, and `ask` spends its stdin on the prompt.

A session process runs one session. When it starts a shell job or delegate,
it starts the separate `fiber-keeper` executable installed beside `fiber`.
Both binary roots live in the `main` crate and share the existing
`keeper_child::run` implementation. The session resolves the sibling next to
its own executable, passes the session ID, and holds the keeper's stdin as
its lifeline. The keeper is the parent of that session's shell jobs'
process groups and of its delegates (`docs/tools.md`, "The keeper"). A
delegate's stdin is a socketpair lifeline the keeper creates and holds, and
never writes to; end of file on it starts a shutdown (`docs/delegates.md`,
"Lifetime").

An image child is a short-lived process, one per image: `fiber` run again
with an internal command, not a door (`docs/invocation.md`, "Processes").
The session process runs no image code.

The terminal runs in a separate process (`docs/invocation.md`,
"Processes") with three threads of its own: terminal input, which owns the
keyboard, terminal render, which owns the screen, and the Kitty writer,
which sends image uploads in chunks. None is in the
session's process.
Each thread the terminal spawns has a 1 MiB stack (rendering runs on the
process's main thread, whose stack the OS sets): a 2 MiB default stack can
sit on a 2 MiB-aligned span, and the kernel backs its first touch with a
2 MiB huge page, which showed as 2 MiB more in the idle terminal on Linux x86_64.

`log` is not a thread. It is a shared object behind a lock: whoever emits an
event calls it, and it mints `seq`, writes, fsyncs and fans out.

Background jobs, delegates and MCP servers each add one
parked thread per blocking pipe or wait. Each Lua extension in use adds one thread,
which blocks on that extension's inbox (`docs/extensions.md`, "How an
extension runs"). That is affordable: 512 parked threads measured 11.6 MiB RSS
and 0.35 ms of CPU over ten seconds on macOS arm64.

### One inbox

Everything that wants the loop's attention between steps sends to one
queue: a driver's commands and news from a background job. A step waits on
its own tool calls directly ("Tool calls in a step"). While a call waits on
an interaction it raised, the step also reads the queue, as an approval
wait does, so the `reply` reaches it: anything else it takes then is
admitted as at a step boundary, and a steering message still applies at the
next one (`docs/events.md`, "Interactions"). The loop blocks on
that queue when it is idle, which is why an idle Fiber costs nothing.

The loop drains the queue **at step boundaries** — between one round-trip to
the model and the next. It does not drain it while a model response is
streaming, and it does not need to: cancellation does not travel through the
queue, and a steering message applies at the next step boundary anyway.
A budget reached by a delegate's spend is acted on outside the queue too: the
thread reading that delegate stops the running delegates at once
(`docs/loop.md`, "Spending budget").

A driver command that writes no durable event is not queued either. The
thread reading the client's connection handles it at once, even while a
model response streams: `subscribe`, `history`, `background`, `job_stop`,
`job_input`, `offered_file`, `shell` with `send` false, and `tools`. It answers each of them itself,
except `shell`, which it starts on a thread of its own (the "one per running
tool call" row in "The threads") before it reads on, so a `cancel` on the
same connection reaches it.
`job_stop` stops the job at once, and its `job_completed` is logged at the
next step boundary. Every other command waits for the drain, except `message`, which is answered once it is in the inbox (`docs/tools.md`, "Messaging other sessions"), and `steer` and `steer_drop`.
The steering queue is a shared object behind a lock, like `log`. The thread
reading the connection puts a `steer` in the inbox, adds it to the queue,
writes `steering_queue` and answers it at once, even while a model response
streams or tool calls run, so
every attached client shows it while it waits. A `steer_drop` takes the
message off the queue at once and writes `steering_queue`. At the drain the
loop applies the steering messages still on the queue and skips a dropped
one, so a message dropped before the step boundary is never applied.

### Streaming

The loop reads the model's response itself, on its own thread, blocking. There
is no separate reader thread and no parser task: during a model response the
loop has nothing else to decide.

As fragments arrive it emits them as ephemeral events and keeps reading.
Watchers receive events on bounded channels. **When a watcher falls behind,
ephemeral events are dropped and durable ones are not** — a lagging watcher
re-reads what it missed from the log by `seq`, which `docs/events.md` already
guarantees is possible. The loop never blocks on a watcher, so a slow screen
cannot stall a turn.

**Within a session process, only the loop thread emits durable events.** Any thread may emit ephemeral
ones through an emitter handle defined in `contract`. This keeps `seq` minted
in one place and keeps the fsync ordering rule in `docs/events.md` — two
fsyncs bracketing each side effect — a property of one thread's sequence of
calls rather than of a race. While the session is gone, its keeper appends
`keeper_started`, `keeper_bound`, then `job_completed` as the holder of
`session.lock` (`docs/events.md`; `docs/tools.md`, "The keeper"). One
process holds the lock at a time, so `seq` still has one minter.

### Tool calls in a step

A step may request several tool calls. **Permission decisions are made in
order, before any of them runs**, so a person is never asked about four calls at
once and the reviewer is never asked about a call whose sibling has already
changed the workspace. Once they are all decided, they **run concurrently**,
one thread each, and their results are returned to the model in the order the
model asked for them.

Two tools writing the same file at the same time is the hazard this creates.
`tools` owns a per-path lock that its file-mutating built-ins take, and that is
available to an extension's tool. It is offered, not enforced: an extension
runs with the account's full rights, so an extension that skips it corrupts
its own writes and nothing else, exactly as `docs/permissions.md` already
accepts for misdeclared effects.

### Cancellation

Fiber owns the socket its model requests run on. The HTTP client is ureq
behind a custom connector in `net` that keeps the `TcpStream` handle, so a second
thread can close the socket and unblock a read that is stuck inside the
client — measured at 211 µs on macOS arm64.

One press of the cancel key ends the **turn**:

- the model stream stops,
- any in-flight tool call is stopped and then completes as `cancelled` (how
  Fiber stops each kind of tool is `docs/tools.md`),
- a pending approval or question in the turn ends with its resolved line
  before its call completes: `permission_resolved` with `decision: deny` and
  `decided_by: cancel`, or `interaction_resolved` with `by: fiber` and
  `declined: true`, so a client clears its panel as it does on any answer. A
  delegate's pending request is not in the turn and stays pending
  (`docs/delegates.md`, "Lifetime"),
- the turn ends with `turn_completed { outcome: interrupted }`,
- background jobs keep running, because a job outlives the turn that started
  it,
- queued steering messages are kept. Once `turn_completed` is written they
  start the next turn at once, as its input in queue order, so cancelling with
  messages queued means "stop, and read these". To stop with nothing sent, a
  person drops them first.

What the log shows afterwards follows from `docs/events.md` and adds nothing
new: the cancelled calls carry `status: cancelled`, there is no
`assistant_message_completed` for the interrupted response, and the partial
text is gone, because deltas are ephemeral. It is on screen for the rest of
the session and absent after a resume.

A cancelled turn always writes `turn_completed`. A `turn_started` with no
`turn_completed` therefore means the process died, not that someone pressed
escape.

### Steering

A message typed while a turn is running reaches the loop immediately and is
applied at the next step boundary: after the current tool calls finish, before
the next model call. It is a durable event, so the log shows exactly what the
turn received. A message that a turn ends before applying becomes the next
turn's input rather than being dropped.

### Every door

The threading is identical whoever started the session, as map premise 6
requires. The hub, `fiber ask` and a parent all run the internal session
command, so every session process is the same program: a thread per client,
and the loop, the inbox, the streaming, the cancellation and the tool-call
scheduling as above.
A door has no privilege the terminal lacks, and neither has a path to state
that the other does not.

## Not settled here


- Extensions are `docs/extensions.md`
- The tool contract is `docs/tools.md`; the tool set is indexed in
  [Epic: tools](https://github.com/aakshintala/fiber/issues/59)
- Background jobs are `docs/tools.md` ("Background jobs")
- Delegates are `docs/delegates.md`
- MCP is `docs/mcp.md`
- Compaction is `docs/compaction.md`
- Memory is `docs/memory.md`
