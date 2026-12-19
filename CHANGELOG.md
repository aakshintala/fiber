# Changelog

## 1.0.0

The first stable release.

### New features

#### Sessions and the hub

- Sessions that outlive the terminal: every session runs as its own process behind a local hub. Close the terminal and the session carries on; `fiber resume` or `fiber continue` opens it again.
- Hub as a login service: `fiber hub install` registers the hub with launchd or systemd, so it runs without a terminal open.
- Remote clients: with `--port`, the hub also listens on `127.0.0.1`. `fiber hub pair` prints a pairing code and a QR code for a device, and `fiber hub add` connects to another machine's hub. You choose how to expose the port, such as `tailscale serve`, a reverse proxy or `ssh -L`.
- Drive Fiber from your own program: the hub speaks one JSON object per line, over its local socket or a websocket, with the same commands and events the terminal uses.
- Session management: `fiber sessions` lists sessions, and `search`, `archive`, `delete`, `prune` and `export` find, tidy and save them. `fiber resume` works from any folder in the repository or its worktrees.
- Background jobs: long shell commands run in the background under a keeper process, so they survive a session crash.
- Messages and search across sessions: the model can send a message to another running session, and search the logs of this project's past sessions.
- Compaction: when a session nears the model's context limit, Fiber summarises it and carries on. `/compact` starts one by hand.

#### Terminal UI

- Home: one screen lists running and recent sessions, and starts a new one with your choice of workspace, worktree, model and thinking level.
- Rail and panel: the rail lists your sessions, and the panel shows status, delegates, jobs, git and changed files.
- Steering: press Enter during a turn to queue a message that joins at the next step. Edit or drop queued messages before they are sent. Esc interrupts the turn.
- Switch model mid-session: `/model` and `/thinking` change the model or thinking level, and say first that the prompt cache will be rebuilt.
- Rewind and fork: `/rewind` returns the conversation to an earlier turn, and `/fork` continues from the end in a new session.
- Notifications: when a session waits for you, the terminal sends a desktop notification in Ghostty, iTerm2, kitty or WezTerm, and a bell elsewhere.
- Views: `/usage`, `/quota`, `/context`, `/tools`, `/mcp`, `/hooks` and `/diff` show cost, quota, context use, tools, servers, hooks and changed files.
- Themes, keys and accessibility: `/theme` picks a theme and `/keys` rebinds keys. A reduced-motion setting stills every animation, and a screen-reader mode drops styling.
- Images: in terminals that speak kitty's graphics protocol, such as Ghostty, kitty and WezTerm, images a tool returns and images you paste show inline.

#### Headless `fiber ask`

- One-shot runs: `fiber ask "<prompt>"` runs one turn and prints its events to stdout as JSON lines. The prompt can also come from stdin.
- One line to read: the last line, `fiber_exited`, carries the final message, so a script reads one line and is done.
- Resume and isolate: `--resume <id>` sends a prompt to an existing session, and `--worktree` runs the session in its own git worktree.

#### Providers

- Ten providers: Anthropic, OpenAI, Gemini API, ChatGPT/Codex, OpenRouter, OpenCode Go and Zen, Databricks, Muse, AWS Bedrock and Google Vertex ship with Fiber. Each is an extension, so adding a provider needs no Fiber release.
- ChatGPT subscription login: `fiber login codex` signs in through the browser, or with a device code using `--device`.
- Several accounts per provider: `fiber login --as <label>` stores a credential under a label, and `/credential` switches label mid-session.
- Model lists: `fiber models` lists each model's context window and price. Model lists are cached and refresh in the background.
- Cost and quota: Fiber records what each call costs, can cap a session's spend with `budget.usd`, and shows provider quota where the provider reports it.
- Prompt-cache care: request bytes stay stable, so repeated input is billed at the cached rate. `cache.warm_idle` keeps an idle session's cache warm.

#### Permissions and reviewer

- One mode: every session runs in auto mode. Each tool call is judged by what it does, such as read, write, execute or network, not by its command text.
- Reviewer model: a model you pick for each provider at login reviews calls that no rule settles. It sees your messages and the agent's tool calls, not the agent's reasoning. After 3 blocks in a row, or 20 in a session, the call comes to you instead.
- Reviewer switch: the Home screen starts sessions in Auto or Yolo, defaulting to the effective setting. The choice persists through resume, rewind and fork, and `--yolo` starts one new session without the reviewer ([`docs/tui.md`](docs/tui.md), [`docs/user/permissions.md`](docs/user/permissions.md)).
- Yolo delegates: a delegate inherits its parent's mode unless it sets its own. An auto parent's yolo delegate call asks the person for approval ([`docs/user/permissions.md`](docs/user/permissions.md)).
- Standing rules: remember a decision for the session, the project or everywhere. `/rules` shows them.
- Credential protection: Fiber refuses any tool call that touches its stored credentials. No rule or extension can lift this.
- Destructive-command guard: commands such as `rm -rf`, `git reset --hard` and `git push` are always reviewed, even inside the sandbox.

#### Sandbox

- Opt-in OS sandbox: shell commands run confined, under Landlock and seccomp on Linux and Seatbelt on macOS. They can write only to the workspace, temp directories and paths you allow, and cannot read stored credentials.
- Fewer reviews when confined: a confined call skips the reviewer, apart from destructive commands. A call that cannot be confined fails rather than running unconfined. `/sandbox on` and `/sandbox off` switch it for the running session.

#### Delegates

- Delegates: the model can hand part of a task to another Fiber session running in the background. It gets a receipt, wakes when the delegate finishes, and can steer a running delegate or resume a finished one. The full final message is saved in the delegate's `artifacts/final.md`.
- Worktree isolation: a delegate can run in its own git worktree.
- Forks: a fork starts from the parent's conversation and shares its prompt cache.

#### Extensions and MCP

- Extensions: add tools, providers, hooks, watchers, commands and screens, in Lua or as a program in any language. `fiber extension install`, `update`, `remove`, `list` and `test` manage them, globally or for one project.
- Replace any built-in: an extension that registers a tool, provider or command under an existing name replaces Fiber's own.
- Code mode: the model writes a short Lua script that calls other tools and keeps only the output it needs.
- Repository code needs approval: extensions, hooks and MCP servers a repository declares run only after you approve that exact content. `fiber approve` approves them outside a session.
- MCP servers: Fiber connects to stdio and streamable HTTP servers. `fiber mcp add` declares one, and `fiber mcp login` signs in to a server that needs OAuth.
- Skills: Fiber reads skills in the Agent Skills format, so skills written for pi or Claude Code work unchanged.
- Web fetch and web search: the model can fetch a page, and search the web through the provider's hosted search or a search backend extension.

#### Memory

- Memory across sessions: the agent keeps what it learns as linked Markdown pages, with an index for the machine and one for each project. The pages are plain files you can read, edit and delete.

#### Update and install

- Install script: one command installs Fiber on macOS arm64, Linux x86_64 or Linux arm64, checks each download's SHA-256 and runs `fiber setup`. The Linux binaries are static, so they run on any distribution, including Alpine.
- Signed macOS binary: the macOS build is signed with a Developer ID and notarised.
- Setup: `fiber setup` asks for providers, import, default model, shell completions and the hub. Run it again to change any answer.
- Import: `fiber import claude-code` or `fiber import codex` copies that tool's configuration into Fiber, once.
- Update: `fiber update` updates Fiber and its extensions together, and never touches your configuration, credentials or sessions. Choose the stable or nightly channel.
- If you installed a 0.x nightly, reinstall with install.sh; `fiber update` can't move across major versions.
- Doctor and feedback: `fiber doctor` says why a session will not start and how to fix it. `fiber feedback` writes a report that carries no session content.
- No telemetry: Fiber sends no telemetry, analytics or crash uploads, and never checks for updates on its own.
