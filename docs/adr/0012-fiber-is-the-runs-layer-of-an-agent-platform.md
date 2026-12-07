# 12. Fiber is the runs layer of an agent platform

Date: 2026-12-07

## Status

Proposed. Written from the owner's discussion with surveyor and yard-design on
the yard console, thread 1179 (2026-12-07). The owner accepted the framing
("I like the framing"). The open questions at the end are the owner's to mark.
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

- **Fiber is the runs layer and its supervision.** A run is one Fiber session:
  model loop, tools, permissions and reviewer, and its log. The hub
  supervises every Fiber run, whoever starts it. The layer above asks for a
  run and gets a handle. It doesn't supervise Fiber processes itself.
- **Coordination and apps are above Fiber.** Fiber knows nothing of tickets,
  roles, boards or schedules. A ticket belongs to the factory app. The
  coordination layer's general unit is a piece of work.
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
- "One product or two" (whether coordination joins Fiber) stays open until the
  proof has run.

## Open questions (owner)

- **The protocol promise.** Recommended: add the version field now, and make
  the compatibility promise once yard runs a real role on Fiber.
- **Model kinds.** Recommended: a `kind` field (chat by default, decision,
  embedding) in the catalog, plus `host.decide` for extensions. Providers stay
  extensions (ADR 0007).
- **The README line.** Recommended: change it when the second package exists.
  A candidate: "Fiber is a small, fast agent runtime, written in Rust; it
  ships a coding agent for the terminal."
