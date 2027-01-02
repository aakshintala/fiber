# Changelog

## 1.3.1

### New features

- Skipping the global `AGENTS.md`: set `instructions.global` to `false`, in your global or project settings or with `-c` for one run, to leave the `AGENTS.md` in Fiber's home folder out. Repository instruction files are still sent, delegates leave the file out too, and a repository's own value is ignored with a notice. The setting is read when a session's process starts, so `/reload` does not apply a change. A resumed session that had already sent the file keeps it, and sends later changes to it, until a compaction.
- Opening files from links: a click on a Markdown link to an HTML, PDF, image or text file opens it in the computer's program for that type. Over SSH or on a remote hub, the click copies the file's path instead.

### Improvements

- Thinking levels: Claude Opus 5 and Claude Haiku 5.5 offer `off` on the Anthropic, Bedrock and OpenCode routes that list them, and several other models' levels are corrected. OpenAI's `gpt-6.3-astra` now defaults to `medium`.
- Codex web search: Codex models are offered the provider's hosted web search.
- Why a review failed: the approval panel says why, not only that the reviewer failed.
- Failed reviews in the log: when a review fails and no person can answer, the logged deny carries the failure as `error`, so a program can tell it from a block.
- `/mcp` view: a long login link or reason a server is unreachable wraps, so you can read all of it.

### Bug fixes

- Thinking off: on Claude models that think adaptively, level `off` now turns thinking off.
- Failed reviews: a review that fails no longer raises the notice that the reviewer blocked a call.
- Installing while a session starts: a session that starts or reloads during an extension install, update or removal no longer loads none or a mix of the extensions, and `/reload` brings a provider back for the next prompt.
- `/quota`: a credential added during a session is shown, and a label you log out of is dropped.
- Home counts: a session you resume no longer stays counted as exited.
- Delegates: a finished delegate's context figure no longer shows its size from before compaction, and usage reported as a delegate exits is no longer lost.
- Extension versions: `fiber extension install` records a version without the leading `v`, as an update does.
- Clearer messages: setting a role's `credential` before its `model` says to set the model in the same file first, and an unreachable MCP server's message no longer repeats the advice to check its `url`. A role `credential` that is not text is refused, or ignored with a notice in a repository's settings.
- Links that cannot open: a link to a destination Fiber does not open draws as plain text with its destination shown. A link to a file of a type Fiber opens draws as a link even when the file is missing; a click then says the file could not be opened, and copies its path. When the computer's opener fails, a notice says the link could not be opened and copies its URL.
- OpenAI thinking: the OpenAI and Codex models Fiber lists with thinking on now ask for a thinking summary, so the conversation shows it. Level `off` asks for none.
- `/status` in a yolo session: it shows `permissions  yolo`, not `auto`, and an extension's input status row is given the mode as `yolo`.
- Input box extensions: registering `input_box` raises a notice that replacing the input box is not built yet, where it did nothing in silence. `/reload` shows the notice again.
- View names: an extension that registers the built-in `view:model` view is refused at load with a notice naming the slot, as the other built-in views are.
- Extension updates on a candidate build: `fiber extension update`, with or without a name, moves first-party extensions to their newest release tag through git, where it failed with a 404 error.
- Updates on a candidate build: `fiber update` updates the installed extensions and says the version is not published, where it failed with a 404 error. The `fiber` binary, `fiber-keeper` and the docs are left as they are.
- Compaction notes: Fiber asks the model to keep the facts you gave that you may still be asked for, such as a name or a number, word for word, even when unrelated to the current work, including those an earlier note carried. The model may still omit or change one, and Fiber asks it to leave out secrets.
- Turns count after a fork: after `/fork`, the side panel's figures start from the new session, and its turns count leaves out the turns it inherits from the source.
- `/status` layout: it draws the Session, Model and Fiber groups with separate id, name and activity rows, the context row with its bar, size, window and percentage, and the hub row with the number of terminals attached.
- Thinking line while live: a thinking line with no summary text, and a tool call logged before the reply's text, stand above the reply, as they do when the session is reopened.
- Editing keeps the file's group: `write` and `edit` keep the group of the file they replace, where the system allows it. A private file's new contents are never readable by more users than the file itself while being written.
- Links on Linux: a click runs `xdg-open` first and `open` only when `xdg-open` is missing, so a link opens where `open` does not open links.

## 1.2.0

### Removed

- Process extensions: extensions now run only in Lua. Move separate-program integrations to a Lua extension or an MCP server.
- Kimi K3 on Bedrock: the Global and US entries are no longer in the model list.

### New features

- Switching tools off: `tools."<name>".mode` turns off a built-in, extension or MCP tool, and `tools_default` sets the mode of the built-in tools, globally, per project or for one run.
- Script-only tools: a tool set to `script_only` is hidden from the model, and a `codemode` script can still call it.

### Improvements

- OpenCode models: OpenCode Go and Zen list more models, take their thinking levels from models.dev, and show SubQ Savant 1.4 as a paid model, not a free one.
- Gemini replies: the Gemini provider's model data allows longer replies, up to 65,536 tokens.
- Guessed model limits: a notice tells you when a session's model runs on guessed limits.
- Fewer wrong blocks: the reviewer more often lets the agent undo its own successful edits to a named file.
- Reviewer retries: a failed review request is retried as often as other model calls, and the failure message names the error code.
- Clearer refusals: a refused home folder search says which path to narrow, and with no reviewer and nobody to ask, the agent is told that no person can answer.
- Sandboxed terminals: on Linux, the model is told that a sandboxed command cannot open a new terminal.
- Approval panels: they show the prompt and reviewer mode of a new delegate, and the recipient and text of a session message.
- Model picker: typing a reference such as `openai/gpt-5.6` finds that model, and long rows end in `…`.
- Provider errors: `fiber ask` prints what the provider said under Fiber's error.
- Hook failures: the message names the entry and the cause, including what a failed script wrote to standard error.
- Extension errors: a missing manifest field or an incompatible extension is named, and `fiber extension remove` lists the settings it will delete.
- Checked settings: `fiber config set` and `fiber mcp add` refuse values that cannot work, such as 0 compaction tokens or a server address that is not a web address.
- Missing sessions: when a session can't be selected, the error names it and says why or what to run.
- Terminal notices: `/reload` confirms success, `/export` shows the file it wrote as a plain status, and `/mcp` shows the login link.
- Hub memory: the hub uses much less memory when its list of recent sessions is large.

### Bug fixes

- Reviewer after large edits: long jobs on some OpenCode models no longer get stuck when the reviewer's request grows too large.
- Reviewer context: every second-stage review now carries the whole call it judges.
- Codex models: the live model list loads instead of falling back to the built-in one, and changing only the thinking level on `gpt-6.1-sol` no longer warns of a cache rebuild.
- Logged-out providers: Fiber no longer warns about their left-out models or lists them as unreachable in quota, and login and logout list only what is there.
- Accounts: after you log out, the next login under a new label is used, and a prompt or `/clear` right after `/credential` no longer stays unsent.
- Import: an import that finds nothing says so and no longer blocks a later one, Claude Code HTTP servers are imported, and typing over the import offer no longer starts an import.
- Installer: typing `y` keeps the offered directory instead of installing into a folder named `y`.
- Shell `PATH`: commands get a `PATH` that your shell's startup file sets without `export`.
- Resume: a reopened session shows the conversation it continued from, `fiber ask --resume` can edit files in a worktree session, and a session killed mid-turn no longer shows as working.
- Forks and rewinds: `/cd` works in a fork, a `/thinking` level survives `/fork`, `/compact` shows the right starting size, and jobs you stopped are not listed as orphaned.
- Lost connections: a silent remote connection no longer freezes the terminal or hides that your prompt got nowhere, and `/fork`, `/clear` and `/new` behave after a dropped one.
- After `fiber stop`: an open terminal shows the stop, and one Enter sends your next prompt.
- Home and the rail: deleted, cleared and crashed sessions are listed and counted correctly, projects keep their order, and typed text is no longer dropped.
- Slow session opening: opening a session no longer waits on counting many projects.
- Delegates: the counts and spend shown are right, a finished delegate's view no longer offers steering, and a delegate left behind by a delete can be deleted or exported.
- Terminal display: missing, wrong or repeated notices, doubled or cut-off lines, stale figures, stopped animations, missed skills and ignored clicks are fixed, as is a remote terminal ignoring your `tui.editor`.
- Compaction: the model can no longer compact over and over without end, and a failed compaction leaves no note.
- Hooks and watchers: an approved repository hook runs without a reload, and a failing or notice-watching hook no longer hangs the session or `fiber ask`.
- Stuck extensions: a stuck extension no longer keeps Fiber running.
- MCP: switching a project's tool off everywhere no longer creates a broken server, a server that is still starting when you stop gets time to clean up, and a dead server's message points to `/reload`.
- Jobs: a job you stop after a crash is recorded as cancelled, not failed.
- Declined delete: answering no to `fiber sessions delete` now exits 1.
- Sandbox: it no longer undoes worktrees that another program adds or removes, and it handles leftover processes and failed restores more reliably.

### Security

- Sandbox writes: on Linux 6.2 or newer, a sandboxed command can no longer empty files outside the folders it may write to.
- Moved extension tags: if a git extension's installed version tag now names a different commit, installing it again or updating keeps the installed copy and reports both commits. To accept the new commit, remove the extension, then install it again.
- First-party extensions: when a published binary installs one by short name at its own release tag, a tag that does not match the binary's build commit fails and nothing is installed.
- Private files: new state files and folders are private even when your system would make them group-writable.
- Leaked handles on macOS: a program Fiber starts can no longer inherit pipes or terminals meant for another.
- Feedback links: the public issue link from `fiber feedback` hides account labels and email addresses.
- Restores: the reviewer blocks restoring a file whose edit failed or never ran, and taking one side of a conflict you already resolved.
- Python guard: two more ways of writing the flag that overrides it are now flagged for the reviewer.

## 1.1.1

This release also carries other changes since 1.1.0, not all of them tried by hand.

### Bug fixes

- Approval double-clicks: one double-click, or a double press of Enter, answers one request, and a click answers only the request it was shown for.
- Sandbox denied paths: `sandbox.deny_read` paths stay unreadable by sandboxed commands in more cases.
- Required extensions on reload: reload keeps required extensions.

## 1.1.0

### New features

- Settings kept on resume: a session started with `-c key=value` keeps those settings when it resumes, and passes them on when you rewind, fork or move its workspace. Explicit `-c` values on `fiber ask --resume` still win for that run. The session log stores these values as plain text, so don't put a secret in one.
- Claude Opus 5.6 and Sonnet 5.6: both are in the Anthropic and OpenCode Zen model lists, with thinking levels from `low` to `max`.

### Improvements

- Visible Claude thinking: on Anthropic, Fiber asks Claude models that think adaptively for a summary of their thinking, so there is text to read when you open a thought.
- Tools loaded on demand: Claude Fable 5.2, Opus 5.6 and Sonnet 5.6 load tools when they need them, on Anthropic and Databricks.
- Fewer wrong blocks: the reviewer blocks a call over a credential when the call targets one, not because its output might contain one. It also knows which branches a delegate created, treats text the agent writes for a worker as the agent's own, and is clearer about scratch files.
- Clearer failed reviews: when a review fails and nobody can answer, the agent is told that nobody judged the call, not that the reviewer blocked it.
- Read-only sessions: the bar that explains why a session is read-only keeps its sentence whole and shortens the path instead.
- Update conflicts: when `fiber update` can't move Fiber and its bundled extensions across a major version, it tells you to reinstall with `install.sh`.
- Ended delegates: a delegate stopped because its parent session ended shows as cancelled, with the reason "its session ended", not as failed.

### Bug fixes

- Reviewer judging the wrong call: the reviewer could judge a call by the details of an earlier one, and so allow a call it should have blocked. Its request now ends by naming the call to judge.
- Yolo forks: after you fork a yolo session, the panel shows `yolo`, not `auto`.
- Rewind display: `/rewind` no longer sometimes misses the start of the new session, which could show `auto` in a yolo session.
- Login checks the key you entered: `fiber login` and `/login` test the new key, not another one already stored for that provider.
- Broken structured replies: when Anthropic or Bedrock reports that a reply couldn't match its schema, Fiber retries instead of using the partial reply.
- Oversized requests: Fiber no longer underestimates long base64 text, so it catches a request that is too big before sending it.
- Interrupted deletes: if deleting a session fails partway, deleting it again finishes the job.
- Missing worktrees: when a session's worktree is gone and can't be made again, the session opens read-only with the option to fork, rather than failing to resume.
- Rebuilt releases: `fiber update` installs a release that was rebuilt under the same tag.
- Linked folders in the sandbox: a path the sandbox must not read now works when the same link appears in it more than once.
- Feedback reports: `/feedback` and `/bug` use the workspace of the session on screen, not the folder Fiber started in.
- First-run setup: the login and model screens no longer replace the screen you're on; they wait until you're back on Home.
- Home warnings: on another machine's Home screen, closing the login screen no longer clears warnings about problems that are still there.
- Extension tools: a second tool registered under the same name in one Lua extension is refused with a message, rather than replacing the first.

### Security

- Sandbox control: an extension driving a session can turn its sandbox on but not off.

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
