# 12. Fiber becomes the general agent runtime

Date: 2026-12-07

## Status

Proposed. Written from the owner's discussion with surveyor and yard-design on
the yard console, thread 1179 (2026-12-07). The owner accepted the framing
("I like the framing", post 1252), set where coordination goes (posts 1274,
1277 and 1285), and named the direction (post 1289): v0.0.2 is Fiber
becoming the general agent runtime that apps run on. The open questions at the end are the owner's to mark.
v0.0.1's scope doesn't change. This record sets direction and a rule against
closing it off. It reopens nothing that is built.

## Context

Fiber's README calls it "a coding agent for the terminal". The owner's work
has moved past that. A software factory (yard) runs named roles and lanes
around a board of messages, tickets and schedules. A personal assistant would
look the same: roles to talk to, work in the background, things on a
schedule. The coding agent is one use of the engine, not the product.

Two daemons do overlapping work today. Fiber's hub keeps Fiber sessions alive,
lets clients attach and resume, and reads their logs
(`docs/invocation.md`, "The hub"). Yard does the same again for the jobs it
starts. Fiber also planned to start Claude Code and other harnesses as
delegates. The owner dropped that: once there is a board, a session that needs
another agent posts to the board, and the layer above starts that agent.

## Decision

An agent platform has these layers, bottom to top:

```
apps          factory · coding TUI · assistant
coordination  board · schedules · who may do what
supervision   keep runs alive, attach, resume, stop
runs          one agent session
machines      Mac · box · cloud
```

- **Fiber becomes the general agent runtime.** It grows from one coding
  agent into the runtime that apps run on: runs, their supervision, and
  coordination, on machines it can start. The primitives are the same whatever
  the app. A software company's sales, marketing, engineering and product
  people, a family's shared assistant, and a software factory all use the same
  ones, and each app adds only its four parts (below).
- **Fiber is the runs layer and its supervision.** A run is one Fiber session:
  model loop, tools, permissions and reviewer, and its log. The hub
  supervises every Fiber run, whoever starts it. The layer above asks for a
  run and gets a handle. It doesn't supervise Fiber processes itself.
- **Coordination is proven in yard, then becomes part of Fiber.** Today
  Fiber knows nothing of roles, boards, cards or schedules: yard holds them, in
  its own repository, so each moves at its own speed. When yard's coordination
  has settled, Fiber takes it in to Fiber's standards, moving the code as it is
  only where it already meets them. No date is set. Until then, nothing in
  Fiber may assume it stays out.
- **Apps sit on coordination.** An app gives four things: kinds of work, with
  their states and the check that closes them; connectors to the outside
  world; roles and their prompts; and permission rules. The software factory
  is the first app, so a ticket is the factory's, not coordination's. The test
  of the line is a second app: an assistant shared by two people, for home
  and personal admin.
- **No harness is fixed above Fiber.** The layer above picks a harness per role
  or job. Claude Code runs where a subscription pays for it, and Fiber runs
  everywhere else. Fiber doesn't start other harnesses
  (the other-harness delegates in `docs/delegates.md` are withdrawn in their own PR).
- **The coding agent is Fiber's first package.** Its built-in tools, system
  prompt and reviewer framing are the coding package's, not the core's
  (staged: first select what exists, later move it behind a package key).

What Fiber owes a caller, which is the gap list this record opens:

1. **Rules set at start.** The caller passes a session's rules when it starts
   it, including whether the reviewer runs. Today a caller can answer
   approvals live and set `budget.usd`, but it can't do either of these.
2. **Picked tools and standing prompt.** A caller selects the built-in tools
   and the system prompt, so a role with nothing to do with code isn't handed
   edit, shell and the coding prompt.
3. **A versioned protocol.** The hub's protocol carries a version the caller can
   pin. Compatibility is promised only once a second program runs on Fiber.
4. **Long-running steered sessions.** A role lives for days, and work reaches
   it while it runs, from board posts and schedules. Steering through the hub
   and compaction carry it. A role's state survives compaction through
   `before_compaction` (`docs/extensions.md`, "The hook points").

5. **Supervision a caller can rely on.** A caller that supervises its own
   processes today, as yard does, has to get the same from the hub. Most of
   it exists: the session id before the process runs, a stop the hub carries
   out, and the result and usage at exit (`docs/invocation.md`, "The hub").
   The gap is a no-progress limit the caller passes at start. The hub ends a
   run that makes no progress for that long, and reports why.

6. **Grants scoped by arguments.** A session grant can cover one recipient
   or one thread, not only a whole tool, so an app can let a role reply on one
   thread without asking.
7. **An approval answer with edited arguments.** The person answering can
   change the call, such as a draft's text. Fiber checks the edited arguments
   again, and the log records that the person edited them.
8. **An answer records who gave it.** With two people answering one
   assistant's questions, the log says which of them approved a call.

9. **Memory scoped by audience.** An audience is the set of people who may
   see a session's subject. A household of two has three: each person alone,
   and both. The caller passes an audience key at start, and the session
   reads and writes only that audience's memory store, with no shared
   machine store, so a role can't carry what it read for one audience into
   another's. Running one Fiber home per audience would do the same with no
   Fiber work, but it gives one hub per audience. The hub is meant to be the
   one supervisor.

What already holds, so it isn't on the list: headless start with no person and
no terminal, supervised sessions whose escalations become refusals
(`docs/permissions.md`, "Supervised sessions"), the caller's environment
(`docs/invocation.md`, "A session's environment"), and cost reported at exit
(`docs/events.md`).

**The rule against closing it off.** A change that would bind the core to
coding, to a person at a terminal, or to one caller says why it doesn't, or
puts the binding in the coding package.

## Consequences

- The proof is one role with nothing to do with code, run on Fiber by yard's
  Fiber driver, with code tools off and its own prompt. Whatever that role
  can't do today goes on this record's gap list.
- Fiber's other-harness delegate tickets close, and their docs are removed in
  their own PR.
- v0.0.2 is Fiber becoming this runtime. It is planned as one map of
  decision tickets, settled one at a time, not as one document. The map
  covers:
  - this record's gap list
  - coordination's primitives, taken in from yard as each settles
  - people at scale: identities, teams and audiences
  - machines Fiber starts in the cloud
  - microVMs for isolation
  - many agents running at once
- The tickets already in v0.0.2 stay, because compaction and fork both serve
  long-running roles.
- Yard goes on as its own app in its own repository. It's the first app on
  the runtime and the proving ground for coordination.

## Open questions (owner)

- **The scale the primitives are designed for.** Recommended: design for an
  organisation from the start (thousands of people and agents, teams,
  tenancy), and build and prove it first on a family's shared assistant and
  the factory. "One owner" and "one machine" are cheap to leave out now and
  costly to remove once apps depend on them.
- **The protocol promise.** Recommended: add the version field now, and make
  the compatibility promise once yard runs a real role on Fiber.
- **Model kinds.** Recommended: a `kind` field (chat by default, decision,
  embedding) in the catalog, plus `host.decide` for extensions. Providers stay
  extensions (ADR 0007).
- **The README line.** Recommended: change it when the second package exists.
  A candidate: "Fiber is a small, fast agent runtime, written in Rust; it
  ships a coding agent for the terminal."
