# Fiber

Fiber is a coding agent for the terminal, written in Rust.

**Batteries included**

- Delegates: a session hands work to another session, in its own git
  worktree if you like, talks to it while it runs and collects its result
  ([`docs/delegates.md`](docs/delegates.md)).
- Background jobs: long shell commands run while the agent works, under a
  keeper that outlives a session crash.
- Code mode: the model writes a short Lua script that calls any tool,
  built-in, MCP or extension, filters what comes back and keeps only what it
  needs. On by default.
- Supervision: permission rules and an opt-in OS sandbox on Linux and macOS. A
  reviewer model checks calls that need review. The person can disable it
  globally with `reviewer.enabled=false` or for one run with `--yolo`, a
  shorthand for `-c reviewer.enabled=false`; earlier permission checks still
  apply ([`docs/permissions.md`](docs/permissions.md),
  [`docs/sandbox.md`](docs/sandbox.md)).
- Web fetch and web search, skills, and messages between sessions.
- Memory that carries what an agent learns into later sessions, and search
  over past sessions ([`docs/memory.md`](docs/memory.md)).
- Compaction when a session outgrows the model's context, and rewind to an
  earlier turn.
- Prompt-cache care: request bytes stay stable, so repeated input is billed
  at the cached rate, and an idle session can keep its cache warm
  ([`docs/prompt-cache.md`](docs/prompt-cache.md)).

**Extensible**

- Providers are extensions. Anthropic, OpenAI, ChatGPT/Codex, Gemini,
  Vertex, Bedrock, Databricks, OpenRouter, OpenCode and Muse ship with
  Fiber, and adding one needs no Fiber release
  ([`docs/model-routing.md`](docs/model-routing.md)).
- Tools, hooks, commands and screens as Lua extensions, or as process
  extensions in any language ([`docs/extensions.md`](docs/extensions.md)).
- MCP servers ([`docs/mcp.md`](docs/mcp.md)).

**Efficient**

- An idle headless session peaks at 14 MiB, the terminal at 20 MiB and a
  busy session at 46 MiB.
- An idle session and terminal make no context switches on any thread.
- A session starts in 20 ms, and the terminal draws its first frame in 50 ms.
- CI checks each of these on every merge
  ([`docs/performance.md`](docs/performance.md)).

**Headless by default**

- Every session runs under one background process, the hub.
- The terminal UI, `fiber ask`, a parent session and a paired remote client
  are all clients of the same command and event API; none is special
  ([`docs/invocation.md`](docs/invocation.md)).

**Private**

- Fiber never phones home: no telemetry, analytics or crash uploads
  ([ADR 0010](docs/adr/0010-fiber-never-phones-home.md)).

## Install

Fiber has no stable release yet. Nightly builds for macOS arm64 and Linux
x86_64 and arm64 are published every day. Expect breakage.

```sh
curl -fsSL https://raw.githubusercontent.com/aakshintala/fiber/main/scripts/install.sh | sh -s -- --channel nightly
```

The script installs the newest nightly and runs `fiber setup`
([`docs/user/install.md`](docs/user/install.md)).

To build from source instead, you need `rustup`; `rust-toolchain.toml` pins
the Rust version.

```sh
git clone https://github.com/aakshintala/fiber
cd fiber
cargo build --release -p main
./target/release/fiber --help
```

## Docs

- Using Fiber: https://aakshintala.com/fiber/ (source in `docs/user/`)
- How Fiber works, one page per area: [`docs/`](docs/). Start with
  [`docs/architecture.md`](docs/architecture.md).
- Vocabulary: [`GLOSSARY.md`](GLOSSARY.md).
- Decisions and their reasons: [`docs/adr/`](docs/adr/).
- Contributing, for people and agents: [`AGENTS.md`](AGENTS.md) and
  [`docs/workflow.md`](docs/workflow.md).

## License

MIT. See [`LICENSE`](LICENSE).
