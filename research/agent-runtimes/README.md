# Agent runtimes: Google's AX and Agent Substrate

This note answers [#5747](https://github.com/aakshintala/fiber/issues/5747),
part of the v0.0.2 map [#5736](https://github.com/aakshintala/fiber/issues/5736):
what Google's AX and Agent Substrate do as agent runtimes, and what Fiber
should take from them or leave out.

Sources are the two repositories, read from shallow clones at these commits,
plus their sibling repositories and one announcement post by AX's authors:

- AX: [google/ax](https://github.com/google/ax) at
  `7b734036acefdc844e6e7b49531ada52fb89e09a` (2026-12-05).
- Agent Substrate: [agent-substrate/substrate](https://github.com/agent-substrate/substrate)
  at `90c70ed99d806e449f2061c81c67e1be0adc6e67` (2026-12-06).
- Sibling repositories in the `agent-substrate` organisation: `env`,
  `always-on-agent` and `claude-managed-agents` (READMEs only).
- [Agent Executor: Google's distributed agent runtime](https://cloud.google.com/blog/products/ai-machine-learning/agent-executor-googles-distributed-agent-runtime),
  Jaana Dogan and Ethan Bao, 2026-05-20.

Paths below are relative to the repository named in each section.

## Which project "agent-substrate" is

The owner named it without a link. It is
[github.com/agent-substrate/substrate](https://github.com/agent-substrate/substrate),
with confidence: AX's README says AX "runs on top of
[Agent Substrate](https://github.com/agent-substrate/substrate) for sandboxed
execution", and Substrate's README lists AX as its first ecosystem project.
The announcement post describes both as released together, Substrate "built
with the Google Kubernetes Engine team". No other candidate came up.

## AX (Agent Executor)

### What it is

- "Google's open agentic orchestration runtime" (repository description). A
  declarative, `kubectl`-shaped control plane: you apply `ax.io/v1alpha1`
  manifests and AX runs each task in a sandbox on Agent Substrate (README).
- Maintained by Google. Apache-2.0. Written in Go. Created 2026-03-30.
- Maturity: pre-release. Latest stable is v0.3.1 (2026-09-25); v0.4.0-rc.3
  is out (`gh release list --repo google/ax`). The README warns of "major
  breaking changes prior to a stable release". `ax-server` "has no
  authentication yet" (`docs/observability.md`, trace sampling section).
  There are no versioned database migrations (`DESIGN.md`).

### Its nouns

| AX term | What it is | Source |
|---|---|---|
| Task | "The smallest unit of isolated execution": an image, a command, limits, env, an optional Workspace, a goal text, a free-form `config`, a `sessionId`. Immutable once created. | `docs/concepts.md`, `pkg/apis/v1alpha1/task.proto` |
| Workspace | Declarative setup materialised into `/workspace` once: git repos, files, MCP servers, skill registries, setup commands. Bound by many tasks. | `docs/concepts.md`, `docs/runner.md` |
| Gateway | Egress allow rules per host, plus header replacement that injects a credential outside the sandbox. | `docs/manifests.md`, "Injecting credentials" |
| Model | A provider, model id, parameters and a Kubernetes secret reference. Only `google` is supported. | `docs/concepts.md`, `docs/manifests.md` |
| Session | "only an ID": `spec.sessionId`, defaulting to the task's uid. AX stores no history: "bringing session storage is up to you". | `docs/session.md` |
| Runner | PID 1 in every task container (`ax-runner`). Takes the pushed task, prepares the workspace, runs and supervises the command. | `docs/runner.md` |
| Atespace | The scope every resource lives in, inherited from Substrate. | `docs/concepts.md` |

AX has no "tool" or "app" noun. Tools reach an agent as MCP servers and
skills in a Workspace. The roadmap's "Agent specification" (harness,
instructions, tools, model) is not built (`docs/roadmap.md`, section 3).

### Isolation, supervision, state

- **Isolation** is Substrate's: each task is a Substrate actor in a gVisor or
  microVM sandbox (README, "AX and Agent Substrate").
- **Supervision inside the sandbox** is the runner: it starts the command in
  its own process group, sends `SIGTERM` on stop or suspend, waits ten
  seconds, then kills. It stays up after the command exits, and "the control
  plane does not currently read the command's exit status back"
  (`docs/runner.md`, "What a runner must do"; `docs/sandbox.md`).
- **Supervision outside** is AX's reconcile loop: `ax-server` holds specs in
  PostgreSQL under distributed locks and reads the actor's live state from
  Substrate on every get, "so AX never keeps a copy that can drift"
  (`DESIGN.md`).
- **Lifecycle:** a task starts `Suspended`; `ax resume` schedules it;
  `ax suspend` checkpoints. States mirror the actor's: resuming, running,
  suspending, suspended, crashed, deleting, reverting (`docs/concepts.md`).
- **State:** only `/workspace` survives a suspend. The runner sees "the same
  files but a new process tree" on resume, and records a marker file so it
  never re-clones over an agent's work (`docs/runner.md`).
- **Memory:** none yet. Sessions with history and long-term scoped memory are
  roadmap section 5.

### Protocol and versioning

- gRPC service `ax.v1alpha1.AX` with get, list, create, delete, suspend and
  resume per resource (`DESIGN.md`, "API reference"). Version lives in the
  proto package and the manifest `apiVersion`.
- Control plane to runner is HTTP on port 80: `POST /runner/v1alpha1/task`
  pushes the task on every resume, answered `202`, `200` (already hold it),
  `409` (hold other work) or `400` (`docs/runner.md`). Runners are told to
  decode leniently "so the runner keeps working when a newer control plane
  adds fields". `TaskState` reserves enum values 8 to 199
  (`task.proto`).
- Reaching a running task is HTTP through Substrate's router, selected by one
  header, `ate-target-actor` (`docs/networking.md`).
- There is no protocol yet for messaging or steering a running task:
  "Task Communication and Steering Protocols" is roadmap section 3.

### Coordination

None built. `docs/concepts.md` says a task "may be the root of a large tree
of tasks spawned as the agent breaks the problem down", but AX "does not try
to model that shape". The announcement post claims an event log,
"single-writer architecture", reconnection that "backfills responses from the
last sequence seen by the client" and trajectory branching. None of these
appears in the repository at the pinned commit (searched for event log,
single-writer and backfill). Forking tasks is roadmap section 2. Treat the
post's claims as direction, not fact.

### Packaging and deployment

- An agent is an OCI image pinned by digest (`spec.profile.image`). The
  runner is mounted read-only at `/opt/ax`, so the image needs no AX binaries
  (`docs/runner.md`). Prebuilt images such as Antigravity live in
  `agentexecutor/images` (README).
- AX itself installs into Kubernetes (`ax install`) or a local Kind cluster
  (`ax local start`, about three minutes). On macOS that needs a Linux VM
  such as OrbStack, Docker Desktop or Colima (`docs/local_installer.md`).
  `ax promote` copies a task and what it binds to another cluster.

### Tenancy, identity, permissions

- Atespace scopes every resource. AX itself authenticates no caller.
- Credentials never enter the sandbox: the task sets a placeholder such as
  `ANTHROPIC_API_KEY=placeholder` and a Gateway rule replaces the header at
  the egress gateway (`docs/manifests.md`, `docs/sandbox.md`).
- SPIFFE identity per task, approval policies and budgets are roadmap items
  (`docs/roadmap.md`, sections 1 and 4).

## Agent Substrate

### What it is

- "Zero-trust sandboxing for millions of agents on Kubernetes" (README). It
  maps many stateful "actors" onto a smaller pool of warm "workers",
  snapshotting idle actors out of memory and restoring them on the next
  request (`docs/concepts/architecture.md`).
- A "low-opinion runtime, not an agent SDK": the workload need not be an AI
  agent (README).
- Maintained by 19 people, 16 from Google and 3 from Solo (`MAINTAINERS.md`),
  with CNCF-style governance (`GOVERNANCE.md`) and CNCF Slack channels.
  Apache-2.0, Go. Created 2026-05-13.
- Maturity: 1.0 (v1.0.0 on 2026-11-05, v1.0.1 on 2026-11-20), with a written
  compatibility promise: no breaking API, CLI or configuration change without
  a major version (README, "Status and compatibility"; `CONTRIBUTING.md`,
  "Compatibility and schema evolution").

### Its nouns

| Substrate term | What it is |
|---|---|
| Actor | One instance of a stateful workload. States: suspended, resuming, running, suspending. Created suspended. |
| ActorTemplate | Immutable definition of an actor version: image, config, environment. Used to make a "golden snapshot" that new actors start from. |
| Worker / WorkerPool | A pre-started sandbox pod waiting for an actor; a pool of them, as a Kubernetes CRD. |
| SandboxConfig | The sandbox runtime versions for a class: `gvisor` or `microvm`. |
| Atespace | "The Substrate equivalent of a Kubernetes namespace": groups resources, partitions snapshot paths, scopes authorisation. |
| EgressPolicy | Per-actor outbound rules, enforced outside the sandbox. |

All from `docs/concepts/architecture.md`, "API Resource Models", and
`docs/security/security.md`.

### Isolation, supervision, state

- **Isolation:** every actor runs in gVisor (`runsc`) or a Kata plus Cloud
  Hypervisor microVM. "Plain Linux containers are not supported" (README,
  "Security Model"). The microVM class needs `/dev/kvm`
  (`docs/dev/microvm-local.md`).
- **Supervision:** a control plane (`ate-api-server`: PostgreSQL state store,
  scheduler, workflow engine for resume and suspend), a node daemon
  (`atelet`) and a worker process (`ateworker`) that runs, checkpoints and
  restores the workload (`docs/concepts/architecture.md`, "System
  Components").
- **State:** snapshots of kind `MEMORY` (the whole process tree or VM),
  `VOLUMES` or `ROOTFS`. A suspend keeps a node-local copy and uploads to GCS
  or S3, synchronously or in the background; an asynchronous suspend "risk[s]
  state loss if the node fails before background upload completes". Each
  snapshot records its sandbox runtime so a memory restore runs on a matching
  worker. `RevertActor` drops a node-local snapshot back to the durable one
  (`docs/concepts/architecture.md`, "Actor Lifecycle";
  `api/ateapi/v1/*.proto`).
- **Targets:** 100 ms p95 activation, a billion actors per cluster, 1000
  wake-ups a second (`docs/concepts/architecture.md`, "North Star Metrics").
  These are goals, not measurements.

### Protocol and versioning

- gRPC `ateapi.v1`: actors, templates, workers, atespaces, tags, volumes,
  egress policies, access policies, and minting actor JWTs and certificates
  (`api/ateapi/v1/*.proto`).
- Traffic to an actor goes through `atenet-router` (Envoy with an external
  processor), which resumes a suspended actor before forwarding. Under
  saturation it "parks" the request and retries instead of returning `503`
  (`docs/concepts/request-parking.md`).
- Versioned by the proto package (`v1`) and the 1.0 promise above.

### Coordination

Deliberately none. Substrate forbids lateral actor-to-actor traffic. An
actor calls another through the egress gateway, which injects an actor JWT;
"your app frontend" verifies it and decides whether A may call B
(`docs/security/identity.md`, "Actor → Actor"). Coordination is left to the
layer above.

The `always-on-agent` repository gives the pattern for a messaging assistant:
"Split presence from cognition. An always-on gateway holds the channel
connections and stays cheap. The expensive part, the agent itself, runs as a
suspendable Substrate actor." Suspending the whole instance fails for
socket-based channels, because "a suspended instance has a dead socket, so
nothing ever learns a message arrived" (`always-on-agent` README).

### Packaging and deployment

OCI images through ActorTemplates, created over the API (`kubectl ate create
actor-template`), not as Kubernetes objects. Substrate installs onto a
Kubernetes cluster with `ate-setup`, or onto GKE with Google's installer
(README).

### Tenancy, identity, permissions

- Every caller of `ate-api-server` is authenticated (mTLS, Kubernetes service
  account tokens or OIDC) and every RPC is checked against an embedded
  OpenFGA model, per atespace (`docs/guides/authorization.md`).
- Every running actor gets a short-lived SPIFFE X.509 certificate; the egress
  gateway can mint actor JWTs (README, "Security Model").
- "Zero credentials in the sandbox": the egress gateway terminates TLS for
  listed hosts, replaces a placeholder header with a secret from a credential
  provider, and re-originates the request. The bundled Kubernetes Secrets
  provider denies by default (`docs/guides/egress-credential-injection.md`).
- Atespaces are not yet tenant isolation: OpenFGA is in, but "network
  policies and quotas [are] pending" (`docs/security/security.md`). The ingress
  and egress proxies are shared by every actor in an installation.

## Mapping onto Fiber's layers

Fiber's layers are ADR 0012's (branch `docs/adr-0012-runtime`): apps,
coordination, supervision, runs, machines.

| Layer | AX | Agent Substrate | Fiber today |
|---|---|---|---|
| Runs | Task: one command in one sandbox, spec immutable, goal text. Session is a correlation id only. | Actor: any stateful workload. | A session: one process, model loop, tools, permissions, reviewer, and its log (ADR 0009). The log is the state. |
| Supervision | Runner as PID 1 (process group, `SIGTERM`, ten-second grace); `ax-server` reconciles against Substrate. Exit status not read back. | Control plane plus `atelet` and `ateworker`: suspend, resume, revert, delete; router resumes on request. | Hub lists, starts, resumes, relays and serves one status feed; keeper holds delegates and shell commands; `fiber_exited` carries the verdict (`docs/invocation.md`, "The hub"). |
| Coordination | None built; steering and messaging are roadmap. | None by design; app frontend authorises actor-to-actor calls. | None in Fiber; yard holds board, roles and schedules (premise 2). |
| Machines | Kubernetes cluster or local Kind. | Kubernetes worker pools; gVisor or microVM (Kata, Cloud Hypervisor), memory snapshots to object storage. | The person's Mac or box; microVM isolation planned, libkrun the lead (#5743). |
| Apps | OCI image per agent; Workspace for repos, MCP and skills; Gateway for egress. | ActorTemplate (OCI image). | The coding agent, becoming the first package (ADR 0012). An app adds kinds of work, connectors, roles and permission rules (premise 1). |
| Tenancy and identity | Atespace; no caller authentication. | Atespace with OpenFGA, SPIFFE per actor, credentials injected at egress. | One account owns Fiber home; device token on the hub's port (ADR 0009). Audiences proposed (ADR 0012, gap 9). |
| Protocol | gRPC `v1alpha1`; HTTP push to runner. | gRPC `v1`, compatibility promised since 1.0. | JSON lines with `schema_version` in `hub_hello`; compatibility promise deferred to a second program (ADR 0012, gap 3). |

The two projects split exactly where Fiber does not: Substrate is machines
plus generic supervision, AX is a thin declarative layer over it, and neither
has a run with a model loop in it. Fiber's run is the part both leave to
"your agent".

## What Fiber should take

1. **Split presence from cognition.** A cheap always-on part holds the
   connectors; the run exits when idle and resumes on the next message
   (`always-on-agent`). This is the family assistant's shape, and it puts
   connectors in coordination or the app, not in a run. Fiber's resume from
   the log already does what Substrate's memory restore does, at no snapshot
   cost.
2. **Credentials never enter the run.** The run holds a placeholder and
   something outside it, on the egress path, swaps in the secret for allowed
   hosts only (Substrate's egress gateway, AX's Gateway). Once runs move into
   microVMs (#5743), this is how a run calls a model or a connector without a
   prompt-injected agent being able to read the key.
3. **One immutable start record.** AX's Task carries everything the run needs
   at start, frozen once created, with a free-form, size-capped `config` the
   runner owns. That is the shape for ADR 0012's gaps 1 and 2 (rules,
   reviewer, tools and prompt set at start) and gap 9 (the audience key).
   Fiber should record it on `session_started` and never let it change, as
   the workspace already never changes.
4. **Prepare a workspace once, with wider access than the run.** AX prepares
   a workspace in a separate setup step that is then snapshotted, marks it
   done on the durable volume so a resume never redoes it, and its roadmap
   gives setup and run different egress and credentials. Fiber's worktree
   creation already does the first half; the privilege split is worth
   taking when machines arrive.
5. **One scope key on every resource and every check from the start.**
   Atespace scopes resources, snapshot paths and authorisation alike, which
   is what premise 5 asks of Fiber ("one owner" is costly to remove later).
   Substrate's own note that atespaces are not yet network or quota
   isolation shows the key is cheap to add early and the enforcement can
   follow.
6. **Version in the name, decode leniently, promise late.** AX puts
   `v1alpha1` in the package path, tells runners to ignore unknown fields,
   and reserves enum ranges; Substrate made its compatibility promise only at
   1.0. This matches ADR 0012's recommendation: add the version now, promise
   compatibility once yard runs a real role.

## What Fiber should deliberately leave out

- **Kubernetes and PostgreSQL as the floor.** Both projects need a cluster,
  even locally (Kind inside a Linux VM on a Mac). Premise 6 says Fiber runs
  on machines the person owns and requires no host.
- **Memory snapshots as a run's state.** They are tied to one sandbox runtime
  version and need `/dev/kvm` or gVisor, and an asynchronous suspend can lose
  state. Fiber's log is portable across machines and runtimes, which is the
  open question of how a role's state survives a machine move.
- **A session that is only a correlation id.** AX leaves history to the
  caller. Fiber's log is the session and the product; keep it.
- **An OCI image as the app package.** An image packages an operating
  system, not kinds of work, connectors, roles and permission rules. Fiber's
  package is a Fiber-level thing (ADR 0012); an image may matter later only
  as a machine's base.
- **Hosting other harnesses.** Both projects sell harness-agnostic hosting
  (Claude Code, Codex, Antigravity). Premise 4 says Fiber starts no other
  harness.
- **A control API with no caller authentication, and resume on any routed
  request.** AX's server trusts every caller today. Fiber's hub
  authenticates every connection, and should keep doing so.

## Open questions

- Is exit-and-resume-from-log enough for an idle run inside a microVM, or
  does a run need its shell state and MCP servers kept, which only a memory
  snapshot gives? This decides whether Fiber ever needs Substrate-style
  suspend.
- Where does credential injection live on a Mac with libkrun: in the hub, in
  a per-run proxy, or in the machine layer? Injecting into HTTPS means a
  TLS-terminating proxy and a CA the run trusts, as Substrate does.
- Do connectors (presence) belong to coordination or to each app? This is
  yard-design's call; the `always-on-agent` pattern argues they sit outside
  the run either way.
- The announcement post claims an event log, single-writer sessions, client
  backfill by sequence number and trajectory branching, none of which is in
  AX's code at the pinned commit. If AX builds them, they overlap Fiber's
  log, attach and fork closely. Worth re-reading AX when v0.4 ships.
- Could Fiber run as a Substrate actor (one session per actor, log on a
  durable volume) for the hosted case premise 6 allows? It would be a cheap
  test of whether Fiber's run is truly host-independent, not a commitment.
