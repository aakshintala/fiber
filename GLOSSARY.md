# Fiber

Fiber is a terminal coding agent. This glossary is the project's vocabulary and
nothing else: it defines what words mean, never how anything is built.

It is deliberately small. Terms are added when a decision gives them meaning,
not in advance. Nothing here was inherited wholesale from the archived Zig tree;
each word was argued on its own merits.

The process documents (`docs/workflow.md`, `docs/code-quality.md`,
`docs/testing.md`, `docs/ci.md`, `docs/agents/`) describe how Fiber is built,
not Fiber. There a reviewer reviews a pull request, a role is a part an agent
plays, the gate is `scripts/check`, and a test seam is a point where a test
injects a fake. Cargo's test harness and Rust's panic hook keep their own
names. Everywhere else the words below have only the meanings given.

## Language

### Session

The whole piece of work, from the first input to the last, surviving Fiber being
closed and reopened. A headless one-shot review started by another harness is a
session like any other.

### Process

One run of the Fiber binary, from launch to exit. It opens zero or more sessions
over its life: none when it fails at startup, and two after a rewind or a
workspace move. In each session it opens, `fiber_started` opens its boundary,
and `fiber_exited`, `rewound` or `moved` closes it.
_Avoid_: run, instance

### Image child

A short-lived process that processes one image for a session. The session
starts it by running `fiber` again with an internal command, not a door.
It is not a delegate and not a job.
_Avoid_: helper, sidecar, decoder process

### Turn

One round of the loop: input arrives, Fiber works, Fiber yields and waits.
_Avoid_: exchange, round

### Step

One round-trip to the model within a turn. A turn that makes four tool calls has
five steps.
_Avoid_: iteration, cycle, round

### Action

One thing Fiber produces inside a step that has a beginning, a middle and an end:
a message, a block of reasoning, or a tool call. Messages and reasoning are
actions as much as tool calls are.
_Avoid_: item, part, block, entry, step, move

### Event

One written record of something that happened. The event stream is the record.
_Avoid_: record, entry, line

### Session log

The events of one session, in order, as written down. It is the session's only
state of record: everything else is derived from it.
_Avoid_: journal, transcript, history file

### Durable event

An event a client needs in order to know the session's true state, work in
flight included. Durable events are exactly the session log.

### Ephemeral event

An event a later durable event makes obsolete, such as a fragment of streamed
text. Losing one costs nothing.

### Sequence number

A durable event's position in its session log. It is what a client stores to
say where it got to, and it is never reset or reused.
_Avoid_: offset, index, cursor position

### Fold

Replaying events in order to arrive at some present fact — what the model is
sent, what the screen shows, what a session has cost. A fold is never written
down as its own record.
_Avoid_: projection, snapshot, materialised view

### Tool call

Fiber doing something outside the conversation, such as reading a file or running
a command. It carries a request, a result, and a record of whether it actually
ran.
_Avoid_: tool use, function call

### Inner call

A tool call an extension makes with `host.tool` while its own tool call, the
outer call, or one of its commands is running. The outer call is what was
judged; the inner call still meets the denies and the tool hooks, and is logged
as a call of its own.
_Avoid_: nested call, sub-call, child call

### Interaction

A question Fiber puts to the person and waits on: a confirm, a select, a
multi-select, a text input or a form. A tool call or an extension raises it,
and the person's reply, or a decline, resolves it. An approval is not one.

### Job

Work a tool call starts that outlives the call, such as a background command, a
monitor or a delegate. It has its own id and its own ending, and it survives
cancellation of the turn that started it.
_Avoid_: background session, task, process

### Keeper

The small process that runs a session's shell commands and delegates, so
they outlive a crash of the session. While the session is gone it writes their
endings to the session log, and a resumed session takes them back.
_Avoid_: daemon, supervisor

### Journey

A binary-level test that walks one flow a person takes, end to end. See
`docs/testing.md`, "Journeys".

### Delegate

A Fiber session a session starts to do part of its work. It is a job, and its
own session.
_Avoid_: subagent, child, worker

### Harness

An agent program, such as Fiber, Claude Code or Codex. A delegate always runs
Fiber; `fiber import` copies another harness's configuration.
_Avoid_: agent type, backend

### Session tree

A top-level session and every delegate under it. Each session in it is its own
process, with its own MCP servers and extensions. Nothing is shared between
them.
_Avoid_: process tree, job tree

### Hub

The one process every client talks to, the local terminal included. It lists
sessions, starts and resumes them, relays every client connection to a
session's socket, and serves one feed of every live session's status. It
holds no session.
_Avoid_: daemon, server, gateway, broker, host (host is the Lua `host.*` calls)

### Device token

The secret one client presents to a hub's port, minted by pairing and named
after the device. The hub keeps only its hash; revoking it closes the device's
live connections.
_Avoid_: API key, bearer token, session token

### Diagnostic log

The file in Fiber home's `logs/` where a process records what happens outside
any session: failures with no session to hold them, and the hub's operations.
A session's own events stay in its session log.
_Avoid_: debug log, telemetry

### Pairing code

A short code that `fiber hub pair` prints on the hub's machine, or a paired
client asks the hub for, which a new client exchanges once, within 10 minutes,
for a device token.
_Avoid_: invite, one-time password

### Fork

A Fiber delegate whose history begins as its parent's conversation up to a
point, shared rather than copied.
_Avoid_: clone, branch

### Rewind

A new session that continues an existing one from an earlier point, sharing its
history rather than copying it. The existing session keeps its history.
`/fork` is a rewind to the latest point.
_Avoid_: branch, backtrack, checkpoint, undo

### Compaction

Restarting the model's context from a compaction note, appended to the session log
so nothing before it is lost. Started automatically, by a person, or by a tool.
_Avoid_: summary, collapse, reset

### Compaction note

The text a compaction restarts the model's context from, written by the session's
own model, or by an extension's `before_compaction` hook.
_Avoid_: summary

### Background note

A compaction note requested before the compaction boundary. It covers the durable
session log through a recorded sequence number; later lines remain as the kept
tail after the note.

### Prompt cache

A provider's store of the start of a request, reused by a later request whose
leading bytes match. A request that differs from some point on pays in full
for everything after it.
_Avoid_: context cache, KV cache

### Preamble

What every model request in a session starts with: the system prompt, the tool
definitions and the request settings. It changes only when it is built again.
_Avoid_: prefix, header

### Opening message

The first message of a session's conversation, written by Fiber: the
environment, the project's instruction files, extension sections and the
skills listing. It is
logged once and written again after each compaction. See `docs/system-prompt.md`.
_Avoid_: environment context, session context

### Instruction file

An `AGENTS.md`, or a `CLAUDE.md` in a directory with no `AGENTS.md`, that a
project or a person writes for the model. It applies to its directory and
everything below it.
_Avoid_: context file, project doc, memory file

### Memory

What agents keep from one session to the next: a store of linked memory pages,
one per machine, with a memory index for the machine and one per project. Kept
by the first-party `memory` extension. See `docs/memory.md`.
_Avoid_: knowledge base, notes, recall

### Memory page

One Markdown file in the memory store, named by its file name, with a one-line
`description` and `[[name]]` links to other pages.
_Avoid_: memory, note, entry

### Memory index

A hand-written list of memory pages that reaches the model in the opening
message: one for the machine, one for each project.
_Avoid_: table of contents, catalog

### Skill

A directory holding a `SKILL.md`: a name and description the model sees in the
skills listing, then instructions it loads with the `skill` tool only when a
task needs them. A person runs one by typing `/name`. See
`docs/system-prompt.md`, "Skills".
_Avoid_: plugin, recipe, command

### Prompt template

A skill only a person runs, by typing `/name`: one whose header sets
`disable-model-invocation: true`, one in a package's `prompts/` directory, or
an MCP server's prompt. It is left out of the skills listing.
_Avoid_: slash command, macro

### Role

A configured name for a delegate's model reference, and optionally its
credential label, so that written instructions survive a model being
withdrawn.
_Avoid_: preset, alias, tier

### Artifact

The full bytes behind something too large to put in the session log, such as a
cut tool result or an image, kept beside the log and referenced from it by path.
_Avoid_: attachment, blob, spill file, result store

### Watcher

Something that reads the event stream and cannot reply. The terminal's
rendering, `fiber ask`'s stdout, a second client. A watcher can be
absent, slow or added later without changing the session.

### Driver

Something that sends commands to a session over its socket: the terminal's
input, a GUI, a parent driving its delegate. A driver may only send the
commands Fiber defines.
_Avoid_: controller

### Client

Something attached to a running session that watches it and may drive it: the
terminal, a GUI, a phone, a parent session. Every client Fiber ships, except a
parent, reaches a session through the hub, and every client has the same powers. A `full`
client receives the whole stream; a `summary` client only the session's
status. Clients do not keep a session alive.
_Avoid_: frontend, UI

### Participant

Something the loop asks during a turn, whose answer may refuse or change what
happens. Tools, providers and hooks are participants. A watcher and a driver
never are.

### Seam

The defined surface one kind of participant is reached through. Fiber has three:
the tool seam, the provider seam and the hook seam.
_Avoid_: interface, plugin point, API

### Hook

A participant asked before or after something happens, which may allow it,
change it or refuse it. Distinct from a tool, which is asked to do work, and a
provider, which is asked for a model's response. A hook only changes things;
something that only needs to know what happened is a watcher. See
`docs/extensions.md`.

### Hook point

One of the fixed places in a session where hooks are asked, such as
`before_tool` or `turn_end`. Each runs before what it changes is logged or sent
to the model.
_Avoid_: hook event, lifecycle event

### Hook phase

Where a hook runs among the others at its point: `sanitize` first, which makes
content safe to handle; `transform`, the default, which changes or adds to it;
and `check` last, which only refuses or lets it pass. See `docs/extensions.md`,
"When several hooks share a point".
_Avoid_: priority, stage

### Extension

A package Fiber installs and loads, registering tools, providers and hooks
through the three seams exactly as a built-in does, and watchers and commands
besides. It may also carry skills, prompt templates, themes and binaries. Its
code runs with the account's full rights, as a Lua extension, a process
extension or both. See `docs/extensions.md`.
_Avoid_: plugin, addon, module

### Lua extension

An extension whose code is Lua 5.4 run inside the session's own process.
_Avoid_: script, embedded extension

### Process extension

An extension whose code is a separate program, in any language, that the
session starts and talks to over a pipe as a client with extra rights. It is
not an MCP server.
_Avoid_: external extension, sidecar, plugin host

### TUI extension

The part of an extension that runs in the terminal's process and draws there.
It belongs to the client and loads only from the client's own Fiber home. It
reaches sessions only through the event stream and driver commands, like any
client.
_Avoid_: UI plugin, facet

### Slot

A named place the terminal draws, such as a ledger row, a panel card, the input
box or the root layout. Each has a built-in renderer, and a TUI extension may
replace it or add slots of its own. See `docs/tui.md`, "Extension seams".
Distinct from a seam, which is how a participant is reached in a session.
_Avoid_: component

### Extension state

The values an extension keeps in a session's log, by key, so they survive a
resume and follow a rewind or fork. An extension's configuration, credentials
and data directories are not extension state.
_Avoid_: extension storage, session state, entry

### Fork rule

What a fork or rewind gives one key of extension state: its value at the fork
point, the parent's latest value, or nothing.
_Avoid_: fork policy, inheritance

### Data directory

A directory in Fiber home that belongs to one extension, one per machine and
one per project, for what it keeps across sessions.
_Avoid_: storage, cache, extension home

### Repository approval

A person's decision to let code a repository declares run: an extension, a
hook declared in configuration or an MCP server. The session raises it as one
offer before its first model request, and `fiber approve` makes it outside a
session. It holds for one hash of the exact content, and the approved content
is copied into Fiber home and run from there, so a change brings a new offer.
_Avoid_: review (the reviewer is the permission model), trust

### MCP server

A program Fiber starts or connects to that offers tools, prompts and resources
over MCP. See `docs/mcp.md`.
_Avoid_: MCP tool server, plugin

### Provider

An endpoint Fiber sends model requests to: a name, a credential and a list of
models. Every provider is an extension except the built-in `scripted`
provider. See `docs/model-routing.md`.
_Avoid_: connection, backend, vendor

### Credential label

The name of one of a provider's credentials, such as `work` or an account's
email, so one provider can hold several accounts. A session uses one label at
a time. See `docs/model-routing.md`, "Credentials".
_Avoid_: account, profile, credential name

### Protocol

A wire format a provider speaks: how a request is shaped and how a streamed
reply is read. Protocols are built into Fiber; an extension cannot add one.
_Avoid_: API, dialect, adapter

### Fiber home

The one directory holding everything Fiber writes outside a repository,
`~/.fiber` unless `FIBER_HOME` moves it.
_Avoid_: state directory, configuration directory, config dir

### Configuration layer

One place a configuration value can come from. From lowest to highest: built-in
defaults, global, repository, per project, per run. A higher layer wins key by
key. See `docs/configuration.md`.
_Avoid_: scope, profile, level

### Project

A git repository, identified by git's shared directory so its worktrees are one
project and a separate clone is another; outside git, the launch directory.
Sessions, prompt history and per-project standing rules are kept per project,
distinct from the workspace, which is the root a session was launched against.
_Avoid_: repo, workspace

### Workspace

The root Fiber was launched against, recorded on `session_started`. Where a
project's own files live, and the boundary a permission decision turns on.
_Avoid_: project root, cwd, repo

### Effect

What one tool call does, in a closed vocabulary its tool declares before the
call runs: reads, writes, executes, network, plus whether it is reversible and
which paths it touches. Effects are what the loop reasons about; it never sees
the call's arguments.
_Avoid_: capability, permission, risk, category

### Sandbox

The opt-in operating-system sandbox a shell call runs inside when the
`sandbox.*` keys turn it on: Landlock plus seccomp on Linux, Seatbelt on
macOS. Off by default. A call the model marks `unconfined: true` runs
outside it. Calls remain reviewed. See `docs/sandbox.md`.
_Avoid_: container, jail, seatbelt, landlock

### Confined

A call that runs in it.
_Avoid_: sandboxed, jailed, isolated

### Reviewer

The model asked whether a tool call may proceed. It is shown the human's
messages, the agent's tool calls and the reply each human message answers,
never the model's other prose or any tool result, and it answers allow or
block with a reason.
_Avoid_: guardian, classifier, gate, judge

### Standing rule

A permission decision recorded in Fiber home, surviving every session until
deleted. Scoped globally or to one project.
_Avoid_: saved rule, policy, preference

### Session grant

A permission decision recorded in the session log, honoured for the rest of
that session and gone when it ends. Never written anywhere but the log.
_Avoid_: always-allow, remembered approval

### Step boundary

The point between one round-trip to the model and the next, where the loop
accepts anything that arrived while it was busy. The only moment inside a turn
at which a turn can change course.
_Avoid_: checkpoint, safe point, yield point

### Steering message

Input sent while a turn is running, which joins that turn at the next step
boundary rather than starting a new one. A steering message the turn ends
before applying becomes the next turn's input.
_Avoid_: follow-up, queued prompt, interjection

### Session message

A message one running session sends another with `session_message`: a session
it did not start, a sibling delegate, or a session in another project. The
target takes it as steering during a turn, or as a new turn between turns. It
is never the person's voice.
_Avoid_: intercom, peer message, cross-session message

### Shutdown

Fiber stopping because a signal, or a `close` with `now`, told it to: within a bound, stopping everything
the session started, asking nobody anything. Distinct from exiting because the
work ran out, or an ordinary `close`, which waits for jobs.
_Avoid_: teardown, graceful exit, termination

### Front door

A way a person or program reaches Fiber. There are two: the terminal, a client
of the hub, and `fiber ask`, a one-shot session for a caller outside Fiber.
A program that drives sessions, such as a delegation supervisor, uses neither:
it is a client of the hub, as the terminal is, and the sessions it starts are
supervised.
Which door was used changes where a prompt comes from and when a session
exits, never what the loop does.
_Avoid_: mode, entry point, interface

### Driver command

One thing a driver may send to a session, from a closed set Fiber defines. A
command is not an event: it goes in, it is acknowledged, and what it causes is
recorded as events like everything else.
_Avoid_: request, message, RPC

### Cancellation

Ending a turn early because a person asked. The model stream stops, in-flight
tool calls complete as cancelled, and the turn completes with the outcome
interrupted. Background jobs survive it, because a job outlives the turn that
started it.
_Avoid_: abort, stop, kill, interrupt (the outcome is named interrupted; the
act is cancellation)

### Jig

A development command that runs one layer of Fiber on its own, so an agent can
see what that layer makes of a given input: a recorded stream decoded, an events
file drawn, one tool call run. A jig never ships to people, and what it finds
ends as a test.
_Avoid_: driver (a driver sends commands to a session), harness, rig (rig is a
reference library, and pi-rig the owner's pi extension)

## Reading another tool's source

Fiber's terms set against pi's, for reading pi's source:
`research/reference-comparisons/README.md`.
