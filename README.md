# Fiber

A coding agent you can take apart.

Fiber is a small, fast coding agent for the terminal, written in Rust. Your
sessions keep working after you close the terminal. You can swap any tool,
provider or hook for your own. And it runs on the provider you already pay
for.

## What makes Fiber different

- Sessions outlive the terminal. Each session runs as its own process behind
  a small local hub. Close the terminal mid-task and the work carries on.
  Pick it up again from another terminal, from another machine, or from a
  script of your own ([`docs/invocation.md`](docs/invocation.md)).
- You can swap out any part. Your extensions plug in where Fiber's own tools,
  providers and hooks do. Register a tool called `read`, and yours is the one
  the model uses. Write extensions in Lua, or as a program in any language
  ([`docs/extensions.md`](docs/extensions.md)).
- It stays small and fast. Memory, start-up time and idle CPU each have a
  hard limit, and CI fails any change that crosses one
  ([`docs/performance.md`](docs/performance.md)).
- It works with the provider you already use. Ten providers ship with Fiber:
  Anthropic, OpenAI, Gemini, your ChatGPT subscription, OpenRouter, OpenCode,
  Databricks, Muse, Bedrock and Vertex. Switch models mid-session, or add a
  provider as an extension ([`docs/model-routing.md`](docs/model-routing.md)).

## The limits CI holds

These are ceilings, not averages, measured on Linux x86_64
([`docs/performance.md`](docs/performance.md)):

- An idle headless session peaks at 14 MiB of memory.
- The idle terminal stays under 20 MiB.
- A busy or resumed session stays under 46 MiB.
- A session starts in 20 ms.
- The terminal draws its first frame in 50 ms.
- An idle session and terminal make zero context switches, on every thread.

## Also included

- Auto mode: a reviewer model judges each call that no rule settles, and asks
  you when it keeps blocking the agent. Turn the reviewer off for one run with
  `--yolo`, or everywhere with `reviewer.enabled=false`; rules and protected
  paths still apply ([`docs/permissions.md`](docs/permissions.md),
  [`docs/user/permissions.md`](docs/user/permissions.md)).
- An opt-in OS sandbox for shell commands on Linux and macOS
  ([`docs/sandbox.md`](docs/sandbox.md)).
- MCP servers, code mode and skills ([`docs/mcp.md`](docs/mcp.md),
  [`docs/extensions.md`](docs/extensions.md),
  [`docs/system-prompt.md`](docs/system-prompt.md)).
- Delegates: hand part of a task to a background session, in its own git
  worktree if you like ([`docs/delegates.md`](docs/delegates.md)).
- Memory that carries what an agent learns into later sessions
  ([`docs/memory.md`](docs/memory.md)).
- A one-time import of your Claude Code or Codex setup
  ([`docs/configuration.md`](docs/configuration.md)).
- No telemetry, analytics or crash uploads
  ([ADR 0010](docs/adr/0010-fiber-never-phones-home.md)).

## Install

Fiber runs on macOS arm64, and on Linux x86_64 and arm64.

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh
```

The script installs the newest release and runs `fiber setup`. Run
`fiber update` later to update Fiber and its extensions together
([`docs/user/install.md`](docs/user/install.md)).

To follow the newest build instead, install the nightly channel:

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- --channel nightly
```

To build from source, you need `rustup`; `rust-toolchain.toml` pins the Rust
version.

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
