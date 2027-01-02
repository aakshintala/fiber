# The front doors

How Fiber is started, what goes in, and what comes back out. This is what is
true now, not a plan. It is settled by
[Front doors: which invocation modes does v0.0.1 have?](https://github.com/aakshintala/fiber/issues/10)
and [Control center: one hub, headless sessions, clients over it](https://github.com/aakshintala/fiber/issues/256);
those tickets' resolutions hold the rationale and the rejected alternatives.

Vocabulary is `GLOSSARY.md`. Front door, hub, driver command, session, turn,
step boundary, steering message, watcher and driver mean what it says there
and nothing else. The events named here are `docs/events.md`; this page is
only the process contract over them.

## Two doors

Every session is headless. A person or a program reaches one through a door.

| | What it is |
|---|---|
| `fiber` | The terminal, with `fiber resume` and `fiber continue` opening it on a session. Requires a tty; without one it is a usage error naming `fiber ask`. It is a client of the hub, starting the hub if none is running ("The hub"). |
| `fiber ask` | A one-shot session for a caller outside Fiber. Its prompt is its argument or stdin, its stdout is the event stream, and it accepts no further prompts. |

The hub is not a door. It is the one process every client talks to, the
terminal included ("The hub"). A GUI, a phone, a web page or a bot is a client
of the hub, exactly as the terminal is. The terminal ships in the `fiber`
binary because a fresh machine or an SSH box needs a door that works with
nothing installed, not because it has a power another client lacks. The hub
serves no UI, and which other clients are first-party is decided by the
application that needs them, not by the hub.

A program that drives sessions, such as a delegation supervisor ("The
delegation supervisor is external"), is a client of the hub too, and does not
use `fiber ask`. It starts a supervised session with the hub's `start`
command, drives it with the commands in "Driver commands", and ends it with
`close` ("Lifecycle"). A supervised session follows the delegate rules
(`docs/permissions.md`, "Supervised sessions").

A session started by the hub and a session started by `fiber ask` are the same
program. Both run the internal session command; `ask` runs it with its prompt
already supplied and no more coming. There is no second execution path, as
the archived tree also concluded in
[fiber-zig#190](https://github.com/aakshintala/fiber-zig/issues/190).

Map premise 6 governs both: every session is headless and runs one agent
loop, and the terminal, `fiber ask` and every other client see the same
session, event stream and log. No door has a privilege another lacks, and
none has a path to state another does not.

## Getting a prompt in

Fiber decides the prompt's source from `fiber ask`'s arguments alone and
never probes stdin, like a Unix command. It does not notice when stdin is
piped but unused.

```sh
fiber ask "review the diff on this branch"
fiber ask < brief.md
git diff | fiber ask "review this diff" -
```

`fiber ask "<prompt>"`: the argument is the prompt, and stdin is never read.

`fiber ask` with no prompt argument: the prompt is stdin, read to its end.

`-` as an argument means "read stdin". `fiber ask -` reads stdin as the
whole prompt. `fiber ask "<prompt>" -` appends stdin to the argument as one
prompt: the argument, a newline, then stdin. `-` is read to its end even
when stdin is a terminal, as `cat -` reads it.

`-` is accepted only as the last positional argument. `fiber ask - "<prompt>"`,
two `-` arguments, or more than one prompt is a usage error. The sentence is
`` `fiber ask` takes one prompt, then an optional `-`; quote the prompt. ``
and it ends with `` Run `fiber --help` for usage. ``

A whitespace-only part is dropped. When nothing is left, the usage error is
`` No prompt. Run `fiber ask "<prompt>"` or `fiber ask < <file>`. ``

`fiber ask` with no prompt argument and no `-`, when stdin is a terminal, is
a usage error, not a silent drop into the TUI. Checking whether stdin is a
terminal is not reading it.

A prompt whose first word is `/` followed by a skill's name runs that skill
or prompt template, as typing it in the terminal does: Fiber sends the skill's
text, then the rest of the prompt as its arguments, as the person's message
(`docs/system-prompt.md`, "Skills"). `fiber ask "/review-pr 42"` runs the
`review-pr` skill on 42. The `prompt` driver command does the same. When the
first word names no skill and no MCP server's prompt, the prompt is sent as
written.

A large prompt goes on stdin. Linux caps a single argument at
`MAX_ARG_STRLEN`, 131072 bytes, so a long brief passed as an argument can
fail with `E2BIG` on Linux after working on macOS; stdin has no cap.

## Commands and flags

This is the whole command line. Every other doc that names a command uses the
names here.

The top level holds the commands that run a session, act on Fiber itself, or
belong to a first run. Every other command is a noun, then a verb:
`fiber extension install`, `fiber mcp add`. A command has one name. The one
exception is a pair of words both in common use for the same job: today only
`upgrade`, which runs `update`.

`fiber help` lists only the commands that are built, one line each, in
groups, then the flags and examples.

**Sessions.**

| Command | What it does |
|---|---|
| `fiber [--hub <name>] [--model <model>] [--yolo] [-c <key>=<value>]...` | Opens the terminal ("Two doors"). |
| `ask [--model <model>] [--yolo] [-c <key>=<value>]... [--resume <id> [--credential <label>]] [--worktree] [<prompt>] [-]` | Runs one session of one turn; its events go to stdout. `--resume` sends the prompt to an existing session ("Lifecycle"). `--worktree` runs it in a new worktree ("Isolation"); with `--resume` it is a usage error, because a resumed session keeps its workspace. |
| `resume [<id>] [--credential <label>]` | Opens a session in the terminal, resuming it if it has exited. With no id, opens home at the session list (`docs/tui.md`, "The session list"). |
| `continue [--hub <name>]` | Opens the most recent session in this project, the launch directory's own outside a git repository, live or exited, never an archived one ("Archiving"), in the terminal. With `--hub`, it asks for `active: true` and opens the entry with the greatest (`active`, `id`) among entries whose `active` is not `null` across every project, since a client has no launch directory there; with no eligible entry it is the same usage error as an empty hub. With none, it is a usage error naming `fiber`. |
| `sessions [--all] [--archived] [--json]` | Lists sessions: id, state, the cleaned name or first prompt, what it waits on, and spend (`docs/tools.md`, "Naming the session"). Archived sessions are left out; `--archived` lists only them ("Archiving"). |
| `sessions search [--all] [--json] <text>` | Searches the logs of past and running sessions for the text, as the `session_search` tool does (`docs/tools.md`, "Searching past sessions"). `--all` searches every project. |
| `sessions archive [--hub <name>] <id>` | Archives an exited session, asking nothing ("Archiving"). |
| `sessions delete [--hub <name>] [--cascade] [--yes] <id>` | Deletes a session ("Deleting and pruning"). |
| `sessions export <id> [<path>]` | Writes the session's log and its artifacts to `<path>`, default `./<id>/` ("Deleting and pruning"). |
| `sessions prune [--hub <name>] [--older-than <duration>] [--cascade] [--force] [--dry-run] [--yes]` | Deletes exited sessions older than the duration and removes kept worktrees that hold nothing to lose, then prints the space freed ("Deleting and pruning"). |
| `models [<search>] [--json]` | Lists models only from installed providers with credential presence, merged with the current workspace's approved repository set: `provider/model`, context window, and price per million tokens in and out, with the configured default marked. `<search>` filters by substring. A model whose per-account setting has no value is omitted from the list; one grouped notice on stderr counts the omitted models ("A per-account host" in `docs/model-routing.md`). |
| `reviewer evidence --json` | Prints the evidence behind the reviewer's notes as one JSON object keyed by topic, with credentials removed from URLs as the panel redacts them. |

The `reviewer_notes_save` confirm is the exception to the idle-exit rule in Lifecycle (lines 676-686): it is raised with `suspends: false`, so it has no timeout and no resume — the session waits instead of idling out while this confirm is pending. A `close` or shutdown arriving while it is pending refuses the save with nothing written.

`sessions`, `sessions search` and `sessions prune` use the scope of the terminal's session list. Inside
a git repository that is the repository's project, every worktree of it;
outside one it is every project. With `--hub`, `continue`, `sessions archive`, `sessions delete`
and `sessions prune` never read this machine's directory or logs: their scope
is every project on that hub. `sessions --all` lists every project.

`sessions` shows at most 80 characters of a name: a longer one is cut at a word
boundary where there is one and ends in `…` (`docs/tools.md`, "Naming the
session"). `sessions search --json` prints nothing when there are no hits, and
exits 0. A rewound session is named `fork of <source name>`, when the source has
a name, with 0 turns until its first prompt. That prompt then becomes its name
unless a person or the model has named it, and its turn count counts only its
own turns.

`models` filters cached lists by credential presence on every read
(`docs/model-routing.md`, "Credentials"). Installed providers without presence
show no models, even with a cache. An installed but logged-out provider is
not reported as uninstalled. Presence checks never run credential commands.

`models` lists providers in name order, retaining each provider's model list order. In the text table an unknown context window or price is `-`. With `--json`, it writes one JSON object per line, in the same order, with `model` (the reference), `context_window` (tokens), `input` and `output` (US dollars per million tokens), and `default` (boolean). An unknown window or price is `null`.

For a provider with presence, `models` prints its cached model list at once,
and runs its `models()` only when it has no cached copy. A list older than
`model_lists.refresh_after` refreshes in the background for the next run
(`docs/model-routing.md`, "Model discovery"). Providers without presence never
refresh; logout hides their models without deleting their caches.

`fiber ask` has no `--continue`. Several callers run `fiber ask` at once, so
"the most recent session" is a race.

`-c <key>=<value>` sets one configuration key in the per-run layer
(`docs/configuration.md`, "Layers"). Both doors take it, as they take
`--model`, and it may be given more than once. The terminal passes it to each
session it asks the hub to start, in `start`'s `overrides` ("The hub"). A new
session records its accepted override strings in `session_started.overrides`.
When a process resumes, Fiber restores saved settings without separate
lifecycle rules from that list after file layers, then applies explicit
resume-time `-c` values. Resume-time values do not replace the saved list
(`docs/events.md`, "Session and turn").

`--yolo` on either session door sets `reviewer.enabled=false` for a new
session. It does not change a resumed session's saved mode. Fiber applies the
setting before explicit `-c` values, so a later `-c reviewer.enabled=true`
wins. It disables only the reviewer step; earlier permission checks stay in
force (`docs/permissions.md`, "The order a call is judged in").

The terminal's new-session screen offers Auto or Yolo, defaulting to the
effective `reviewer.enabled` setting. It sends the selected value explicitly
in `start.overrides`, so inherited configuration cannot change the choice.
The session log records the starting mode. A resume restores it from
`reviewer_disabled`; neither a saved nor a resume-time `reviewer.enabled`
value changes it. Other accepted starting `-c` values restore from
`session_started.overrides` before explicit resume-time values.

`--credential <label>` on a resume switches the session to another credential
label, and the log records the switch (`docs/model-routing.md`, "Which
credential a session uses"). A new session takes its label from
`providers."<name>".credential`, which `-c` can set for one run.

**Fiber itself.**

| Command | What it does |
|---|---|
| `update` | Updates the Fiber binary and every installed extension together (`docs/releasing.md`, "Updating"). Takes `--channel stable|nightly`, or `FIBER_CHANNEL` when the flag is absent: the flag beats the environment, and an empty setting means stable. `upgrade` runs the same command. A repository's extensions are not updated: each changes only through a new offer. |
| `setup [--provider <name>]... [--model <model>] [--reviewer-model <provider/model>] [--thinking <level>] [--import <claude-code \| codex>]... [--completions <shell> \| --no-completions] [--hub \| --no-hub]` | Asks the questions a new install needs, and applies each answer with the command that already does it (below). `install.sh` runs it last; a person runs it again at any time. |
| `approve [--yes]` | Run in a repository: shows every extension, hook and MCP server the repository declares, as one offer would, and approves them for this person (`docs/extensions.md`, "Code a repository ships"). `--yes` approves without asking, for a script or a machine image. It prints each approval on stderr. |
| `login [<name>] [--as <label>] [--device]` | Stores a provider's key under a credential label, switching it on (`docs/model-routing.md`, "Logging in"), or a secret an installed extension declares (`docs/configuration.md`, "Secrets"). Without `--as`, a provider's label is the account's email when the login reveals one, otherwise `default`; a label already stored is refused. `--as` applies only to a provider. `--device` applies only to a provider that logs in by browser, and logs in with a device code instead of the browser. A name that is neither an installed provider, nor a provider the current workspace's approved repository set registers, nor a declared secret is a usage error that names the providers and the declared secrets. With no name, a terminal offers the providers, installed and approved repository ones alike, and the declared secrets; without a terminal, it is a usage error. |
| `logout <provider> [--as <label> \| --all]` | Deletes a provider's stored key. Removing its last label switches it off unless another source still supplies credential presence; the extension and model cache remain installed. With several labels it needs `--as` or `--all`. A key from an environment variable, a file outside Fiber home or a command is named, not removed, and the exit is non-zero. |
| `import <claude-code \| codex>` | Copies another harness's configuration into Fiber home, once (`docs/configuration.md`, "Importing"). |
| `doctor` | Says whether a session can start, and how to fix it when it cannot. |
| `stop [--hub <name>]` | Shuts down every running session and keeper on this machine, then the hub. It needs no hub: it finds sessions and keepers by their sockets under `run/` (`docs/state.md`, "What each part holds"). Each session gets `close` with `now`; each keeper gets a stop that ends every job and delegate as a shutdown does, then exits (`docs/tools.md`, "The keeper"). The opening exchange on a session's or keeper's socket and the stop message are frozen across versions, so any newer Fiber stops any older session or keeper, straight after a breaking update. It never signals a recorded process id. It waits for the sockets to close, then prints what it stopped. With nothing running it prints `Nothing running.`. With `--hub`, it stops the sessions and the hub process. It prints `The hub starts again at the next login or on fiber hub install.` |
| `feedback [<prompt>] [-] [--session <id>]` | Writes a feedback report with the description, version, platform, `fiber doctor` output and diagnostics, and prints the issue link. |
| `completion <shell>` | Prints a completion script for `bash`, `zsh` or `fish`, such as `source <(fiber completion zsh)`. The script completes visible commands and flags, installed names after `extension remove`, and unique cached model ids from switched-on providers after visible `--model` flags. Dynamic registration is the default; each Tab runs Fiber again. If Fiber cannot embed its executable path, it prints the static script, which completes commands and flags but not values. The dynamic script embeds the current executable path, so source it again after moving or upgrading Fiber. |
| `help [<command>]` | Prints the menu, or a command's help. |
| `version` | Prints the version. |

`doctor` builds one structured startup report. It prints that report as plain text.
The `/doctor` view draws the same facts from the report, without parsing the
printed output. Both begin with a ready or blocked verdict. A blocked verdict
is followed directly by each startup blocker and its fix. The remaining groups
appear in this order: Fiber, Model, Providers, Extensions, Hub and Logs.
Extensions appears only when an enabled extension declares a missing or
unreadable secret. Each secret row gives the `fiber login <name>` command.

Fiber reports the version and commit, permission mode, MCP server count and a
guide-install command when Fiber home has no `docs/` directory. Model reports
the default model, its provider, selected credential label and source.
Providers report each credential label and source, never its value. The
provider used by the default model appears first. Other providers are ordered
by readiness: key found, not checked, then no key. Names are alphabetical
within each readiness class. When models.dev is enabled and its cached catalog
lists a provider's source but matches none of its models, the provider warns
`models.dev: 0 of N <provider> models matched`. This warning does not block
startup. An environment variable counts as present only
when it is set and non-empty.

Hub reports whether the local hub is running. When available, it reports the
hub's environment source, PATH (`not set` when the hub captured none) and names
of other variables. Logs reports the
log directory, newest error and newest crash with their ages. Doctor may query
the local hub socket, but it never contacts credential providers, validates a
key over the network, runs a credential command or runs extension code. Its
exit status is unchanged: 0 when a session can start, 1 for a startup blocker,
and the existing nonzero codes for other failures.

`fiber feedback` takes its description as `fiber ask` takes its prompt
("Getting a prompt in"): the argument is the description, else stdin, and `-`
is accepted only as the last positional.

The report's Diagnostics section (`docs/state.md`, "What each part holds") is for
one session. `--session <id>` names it: any session in Fiber home, from any
project, by its full id, never a prefix. Without the flag it is the newest
session in the current project, as `fiber continue` picks, and a project with
none gets the hub's lines only. An id that is not `s_` and 16 lowercase hex
digits is a usage error, exit 2. An id that names no session, a session
whose log cannot be read, or a delegate fails with `session_not_found`, exit
1, and writes no report. The Diagnostics section is in the saved file and
never in the issue link, in either of its forms. It also holds the shapes of the last 20 painted frames with the scroll state that produced each one — per cell its width class, style and whether it is blank, plus the frame geometry, never glyphs — captured on every frame with no flag set in advance. Each row lists its cells in column order, left to right. Rows run top to bottom. Palette entries appear in first-appearance order, numbered from 0. The headless door draws no frames, so its report says no frames were captured.

**Setting up.** `fiber setup` asks, in this order, and each answer runs the
command that already does that job:

1. which providers to sign in to: installed providers eligible for
   `fiber login`, including those that declare a browser login. Function-credential
   providers are omitted. A provider with a stored credential is marked and
   not selected. Each selected provider runs its login, as `fiber login
   <name>` does, including the reviewer pick (`docs/model-routing.md`,
   "Logging in").
2. whether to import Claude Code's or Codex's configuration, offered for each
   source whose directory exists and has no completed receipt. Yes runs
   `fiber import` for it (`docs/configuration.md`, "Importing"). A source with
   a completed receipt is shown as already imported, and nothing is said to be
   skipped unless a source still waits for its import.
3. the default `model` and `thinking`, from the signed-in providers' models,
   with the current global values preselected. The answer is written to the
   global `config.json`; skipping leaves it unset.
   Each provider lists its recommended models, then one
   `Other… (type to filter)` row that opens the full list
   (`docs/model-routing.md`, "Recommended models").
4. whether to install completions for the shell `$SHELL` names. Yes appends
   one line that runs `fiber completion <shell>` to that shell's startup
   file (`~/.zshrc`, `~/.bashrc`, or `~/.config/fish/config.fish`), unless
   the line is already there. It prints one line naming the file it added the line to,
   or that already held it.
5. whether to register the hub as a login service, default no. Yes runs
   `fiber hub install` without `--port`; a hub already registered is named,
   not asked.

Each question has a flag. A flag answers its question and the rest are still
asked. `--reviewer-model <provider/model>` writes the supplied reference
verbatim to the global `reviewer.model` setting without checking the model
catalog.
Without a terminal nothing is asked: setup does what the flags say, skips
every question without one, and prints each skipped step with the command
that does it later. It never picks a model nobody chose. In either mode,
setup prints a closing line when at least one provider is signed in and none
has a reviewer model from any source:

```text
no reviewer model is set: run fiber setup --reviewer-model <provider/model>
```

Running `fiber setup` again asks the same questions with the current answers
preselected; a step already done is shown as done, and changing it runs its
command again.

Setup prints no `model_unconfigured` notice. A model missing its per-account
host is left out of the model question. For a provider that logs in,
picking it in the first question runs its login, which asks for the missing
value (`docs/model-routing.md`, "A per-account host"). `fiber models` still
prints each such notice.

**Extensions.** `fiber extension` manages extensions (`docs/extensions.md`,
"Installing").

| Command | What it does |
|---|---|
| `extension install [--project] <name or path>` | Installs an extension and its dependencies. `--project` installs it for the current project only. |
| `extension update [<name>]` | Updates one extension, or every installed extension, to its newest tag (`docs/extensions.md`, "Versions"). It never touches a repository's extension. |
| `extension remove <name>` | Removes an extension, the dependencies nothing else uses, and their data. Run in a project on a repository's extension, it removes that and records never for its content. |
| `extension reinstall <name>` | Removes an extension and installs it again, from its recorded source and commit, or from `<name>` as given when it is damaged (`docs/extensions.md`, "Installing"). |
| `extension list` | Lists installed extensions: name, version and commit; and each repository extension with its project, its path in the repository and the content it loads. |
| `extension test [<path>]` | Runs an extension's session and provider-call cases from its directory or the current one in a temporary Fiber home, and exits non-zero if any case fails. Before any case it checks each provider's data against its Lua `credential()` registration and exits 1 on drift (`docs/testing.md`, "Testing an extension"). |

**MCP servers.** `fiber mcp` manages MCP servers (`docs/mcp.md`).

| Command | What it does |
|---|---|
| `mcp add [--project \| --repo] <name> <url>` | Declares a remote server. A url that is not an `http://` or `https://` address with a host is a usage error, and nothing is written. |
| `mcp add [--project \| --repo] <name> [-e KEY=value]... [--secret KEY]... -- <command> [args]...` | Declares a stdio server. `--secret KEY` reads the value from a hidden prompt, or stdin without a terminal, stores it at `credentials/mcp.<name>.<KEY>`, and writes `{ "secret": "mcp.<name>.<KEY>" }` as the variable's value. |
| `mcp remove [--project \| --repo] <name>` | Removes a server's declaration. |
| `mcp list` | Lists every declared server, the layer that declares it, and whether a repository's server is approved. |
| `mcp login <server>` | Logs in to a server that needs OAuth. |
| `mcp logout <server>` | Deletes a server's stored token. |

**Configuration.** `fiber config` reads and writes configuration
(`docs/configuration.md`, "When Fiber writes").

| Command | What it does |
|---|---|
| `config get <key>` | Prints the effective value and the layer it came from. |
| `config set [--project \| --repo] <key> <value>` | Writes one key. |

The commands that write configuration take the same scope flags. With
neither, they write the global file in Fiber home. `--project` writes the
per-project file in Fiber home. `--repo` writes the repository's
`.fiber/config.json`. `mcp add --repo` also records the approval of that
exact declaration for the person who ran it (`docs/mcp.md`, "A repository's
servers").

**The hub.** The first seven run on the machine whose hub they manage; `add`
and `remove` run on a client ("The hub"). A paired client can also mint a
pairing code, list devices and revoke one, through the hub commands
`pairing_code`, `devices` and `revoke` ("Remote clients"):

| Command | What it does |
|---|---|
| `hub install [--port <port>]` | Registers the hub as a login service. Without `--port` it listens on its local socket only. With `--port` it also listens on `127.0.0.1:<port>`, where every connection presents a device token, and writes `hub.port`. Only an installed hub reads `hub.port`; set by hand with no installed hub, it does nothing. On Linux it checks linger with `loginctl show-user $USER -p Linger`; when linger is off, it still installs and warns that the hub and its sessions stop when the user's last login session ends. Run `loginctl enable-linger` to keep them running. Fiber does not enable linger. |
| `hub uninstall` | Removes the login service and unsets `hub.port`. Running sessions carry on. A later local client starts an on-demand hub if none is running. |
| `hub status [--hub <name>] [--json]` | Without `--hub`, reports the local hub's running state, version, commit and connected clients. It reports the local port only while the hub listens, plus paired devices, login service and (on Linux) linger when known. With `--hub`, it reports the selected hub's running state, version, commit and clients. The status request and response share one deadline. If the hub cannot connect or answer in time, Fiber reports the reason and exits successfully. Text and JSON include the `local_only` explanation. JSON includes `reason` when the selected hub is unavailable. Port, paired devices, login service and linger are available only from `fiber hub status` on the hub's own machine. |
| `hub pair <device> [--address <url>]` | Prints a pairing code for a device of that name, and in a terminal draws a QR code that carries the pairing code, plus the address given with `--address`. The optional address must be a `ws://` or `wss://` URL; without it, the QR code carries the code alone. The code itself needs no port. Pairing over a `ws://` or `wss://` address needs the installed hub to listen on a port, which `hub install --port <port>` sets; see `hub install` above. The code works once, within 10 minutes. |
| `hub token list` | Lists paired devices: name, when paired, last connection. |
| `hub token revoke <device>` | Revokes a device's token and closes its live connections. |
| `hub refresh` | Rebuilds the selected hub's environment for future sessions and reports whether the login-shell capture succeeded. When it targets the local hub, it starts one if none is running. |
| `hub add [--default] <name> <address>` | Adds a hub to this client's list. For a `ws://` or `wss://` address, it asks for a pairing code and stores the returned device token; the hub must listen on a port for that, as `hub pair` says. It reads the code from standard input, so a script can pipe it in. The typed code is hidden only when standard input and standard error are both terminals: with standard error redirected, the terminal shows it. A `unix:` address followed by a socket path needs no pairing code or token. `--default` makes it the hub this client uses without `--hub`. Successful add prints nothing. |
| `hub remove <name>` | Removes a hub from this client's list, deletes its local device token, and clears `hub.default` when it names that hub. It does not revoke the paired device on the hub. |

Every command that talks to the hub takes `--hub <name>` to use a hub from
the client's list instead of the default.

**Internal commands.** Fiber starts child processes for the session command,
the hub, the case runner that `fiber extension test` starts, the image child
("Processes"), and the keeper (`docs/tools.md`, "The keeper"). The release install step runs from `install.sh`
(`docs/releasing.md`, "Installing"). The file tools start `grep` and `find`
(`docs/tools.md`). These commands are not in the menu. No person or client runs
them.

The flags are `-h`, `--help`, `-v` and `--version`. There is no `-V`.
`-v` and `--version` are top-level only: `fiber ask -v` is an unknown
argument.

`-h`, `--help` and `fiber help` print the menu on stdout and exit 0.
`fiber <command> --help`, `fiber <command> -h` and `fiber help <command>`
print that command's help on stdout and exit 0. `fiber ask --help` starts
no session and prints no `fiber_exited` line. It is the one exception to
"ask's stdout is the event stream".

`fiber --version`, `fiber -v` and `fiber version` print
`fiber <version> (<commit>)` on stdout and exit 0, or `fiber <version>`
from a build with no git history (`docs/releasing.md`, "Versions"). The
version is this binary's package version.

Help and version are printed before Fiber reads `FIBER_HOME`, configuration,
credentials or stdin, so they succeed when home is empty or no provider is
installed. A failed write to stdout is ignored and the exit is still 0, as
with `fiber extension list`.

Every other command stops quietly with exit 0 when standard output is closed early, as with `| head`; any other failed write to standard output is an error, with exit 1. A command that has already failed keeps its own exit code and error, and a failed write to standard output changes neither.

```sh
fiber ask "review the diff on this branch"
fiber ask < brief.md
git diff | fiber ask "review this diff" -
fiber extension install openrouter
fiber help ask
```

A wrong invocation prints one sentence on stderr and exits 2. The sentence
is the parser's first paragraph, and where the parser has a suggestion it
includes `did you mean '<suggestion>'?`. It ends with
`` Run `fiber --help` for usage. `` A usage error from parsing an invocation
whose first argument is `ask`, including `ask`'s own argument-shape errors,
also prints one `fiber_exited` line on stdout, carrying the exit code and
`error` (`docs/errors.md`, "Before a session exists"). Any other parse
error prints the sentence on stderr only, and stdout is empty.

`fiber` with no arguments opens the terminal. Without a tty on stdin and
stdout it is a usage error naming `fiber ask`, and nothing is written to
stdout. The sentence is `` The terminal needs a tty; run `fiber ask "<prompt>"`. Run `fiber --help` for usage. ``

`-V` is an unknown argument: `Unexpected argument '-V' found.` An unknown
command names the suggestion when there is one, as
`Unrecognized subcommand 'instal'; did you mean 'install'?`. An unknown
flag does the same, as
`Unexpected argument '--modle' found; did you mean '--model'?`. A missing
required argument names the value, as `<name or path>` for `fiber extension install`.

## Why stdin is the prompt

On `ask`, stdin is the prompt when the arguments say to read it
("Getting a prompt in"). No session takes driver commands on stdin:
every driver is a client over a socket ("Processes").

What `ask` gives up by spending its stdin on the prompt is the ability to
answer an interaction or steer mid-run. That costs nothing, because
`docs/permissions.md` already settles the unattended case — "With no client
attached and no answer possible, escalation is a block and the run continues
under the rule above until it exhausts the block budget" — and cancelling is a
signal, not a command. A program that wants to talk back is a client of the
hub, as the terminal is ("Two doors").

## Driver commands

The closed set a driver may send. Every command is answered with exactly one
ephemeral `command_accepted` or `command_rejected` echoing the command's id;
acknowledgements carry no `seq`, so they never reach the log.

Commands held for the next turn boundary apply there in the order they arrived,
so the last model switch wins.

### The command line

One JSON object per line. Its keys follow the rules of `docs/events.md`,
"Payload types": snake_case, and an optional key is absent, never `null`.

| Key | Type | Required | Meaning |
|---|---|---|---|
| `id` | string | yes | minted by the client from random bytes, as Fiber mints its own ids (`docs/events.md`, "Identity and ordering"). Acknowledgements and events name the command by it, as `command_id` |
| `command` | string | yes | the command's name, from the table below |
| `session_id` | string | no | on a connection to the hub, the session the command is for; the hub passes the line to that session without this key. Absent there, the command is for the hub itself ("The hub"). A session's own socket never receives it |
| `args` | object | no | the command's own keys, below; a missing `args` is read as an empty object, so a command whose keys are all optional may leave it out |

```json
{"id":"c_7f3a","command":"steer","args":{"content":[{"type":"text","text":"use the other test file"}]}}
```

A driver requests a workspace move with `change_workspace`. On a connection to
one session, the command is:

```json
{"id":"c_cd","command":"change_workspace","args":{"path":"../other"}}
```

On a hub connection, the client also sets the top-level `session_id` to the
session it wants to move. If the resolved path names the current workspace,
the session answers `command_rejected` without changing state
(`docs/events.md`, `command_rejected`).

A client forks a read-only session with a hub command. Its `session_id` names
the source session, and `workspace` is the selected absolute path on the
hub's machine:

```text
{"id":"c_fork","command":"fork","session_id":"source-session-id","args":{"workspace":"/work/new"}}
```

The hub answers with `command_accepted` carrying `result.session_id`,
the new child's id. The source remains unchanged; the child continues its
history from the source's last durable line (`docs/events.md`, "Rewind").

A line that is not a JSON object, has no string `id` or `command`, has
`args` of the wrong type, or has a key not in this table, is rejected
`malformed`. A client line longer than the framing cap (64 MiB) closes the
connection with no answer. `args` with a missing key, a key of the wrong type or a
key the command does not take is rejected `invalid_arguments`, so an older
Fiber says no to a newer client's key instead of ignoring it. On the hub port,
an authenticated WebSocket text message above the same cap closes with code
1009 and no answer.

A session remembers the id of every command it accepted for as long as its
process runs, and rejects a second command with the same id
`duplicate_command`. A client that lost its connection resends each session
command it had no answer for, with the same id, so a command that had
already arrived is rejected `duplicate_command` and never applied twice. A
hub command with no answer when the connection dropped is not resent: it
settles as "No answer before the connection was lost."

`content` is content parts (`docs/events.md`, "Content parts"). A client sends
an image part as `type`, `data`, the image's bytes in base64, and `mime_type`,
and nothing else: a remote client cannot write into the session directory.
Fiber processes the image (`docs/model-routing.md`, "Image limits") and writes
the processed file to `artifacts/`, then logs the part with its `path`,
`mime_type`, `width` and `height`. An image that cannot be read, or is over
50 megapixels, is rejected `invalid_arguments`, naming the image.

| Command | `args` |
|---|---|
| `subscribe` | `level` (string), `summary` or `full`; `credential` (string, optional), a credential label of the session model's provider, or of the queued model's provider while a model switch is queued |
| `prompt` | `content` |
| `steer` | `content` |
| `steer_drop` | `command_id` (string), the `steer` command's id |
| `message` | `from_session_id` (string), `parent_session_id` (string, optional), the sender's parent session when it has one, `text` (string) |
| `cancel` | none |
| `reply` | `request_id` (string) and the answer ("Replying") |
| `job_stop` | `job_id` (string) |
| `job_input` | `job_id` (string), `text` (string) |
| `offered_file` | `request_id` (string), the pending offer; `path` (string), exactly one of its items' `files` |
| `background` | none |
| `reload` | none |
| `sandbox` | `enabled` (boolean, required) |
| `tools` | none |
| `hooks` | none |
| `mcp_servers` | none |
| `mcp_login` | `server` (string), the server's name |
| `mcp_reconnect` | `server` (string), the server's name |
| `commands` | none |
| `skills` | none |
| `credentials` | none |
| `quota` | `fetch` (boolean, optional, default false) |
| `history` | `from_seq` (integer, optional), `to_seq` (integer, optional), `session_id` (string, optional), default this session: this session or one its `forked_from` chain passes through, the session whose log `from_seq` and `to_seq` count in |
| `artifact_page` | `path` (string, as a result's `artifact` names it), `offset` (integer, bytes, default 0) |
| `model` | `model` (string), a model reference as a person types one (`docs/model-routing.md`, "Naming a model"); `thinking` (string, optional) |
| `credential` | `label` (string), a credential label of the session model's provider, or of the queued model's provider while a model switch is queued |
| `name` | `text` (string); empty clears the name |
| `compact` | `instructions` (string, optional) |
| `rewind` | `from_session_id` (string, optional), `seq` (integer, optional), `summarise` (boolean, default false), `at_end` (boolean, default false) |
| `change_workspace` | `path` (string) |
| `shell` | `command` (string); `send` (boolean, default false) |
| `propose_notes` | `topic` (string: `source_control`, `internal_hosts`, `internal_tools`, `routine_actions`, `never` or `read_only_commands`), `answer` (string, optional), `earlier` (array of strings, optional) |
| `command` | `name` (string); `text` (string, optional), what the person typed after the name |
| `close` | `now` (boolean, default false) |
| `import` | `source` (string, optional), `claude-code` or `codex`; absent means both sources |
| `add_directory` | `path` (string) |

### What each command does

| Command | What it does |
|---|---|
| `subscribe` | The first command on every connection to a session, and on a connection to the hub the first command for each session. `full` receives the session's whole stream, folded from the log first; `summary` receives only the latest `session_status` and `extensions_loaded` (`docs/events.md`) and reads no log. Only a `full` connection counts in `clients`. Any other command for that session before it is rejected `not_subscribed`. A later `subscribe` at the other level changes the connection's level: raising it to `full` folds the stream from the log as a first `full` subscribe does; lowering it to `summary` ends the connection's count in `clients`, sends every durable line written before the change, then stops the stream and sends the latest `session_status` and `extensions_loaded`. Its acknowledgement is the first line at the new level. At `full`, its `command_accepted` carries `result.last_seq`, the `seq` of the last line the fold sends before the stream goes live; `result` is absent on an empty log. A rejected change leaves the level as it was. A `subscribe` at the level the connection already holds is rejected `invalid_arguments`. Through the hub, a session that resumes is subscribed at the level the connection last held. At `full`, the client then receives `stream_reopened` (`docs/events.md`) before the new fold. Through the hub, a `full` subscribe naming a delegate whose run has finished replays that run's log instead of opening the session: `command_accepted` carries `last_seq`, then the fold follows, with no live tail after it; the kept subscription follows the delegate into its resumed run on a later `delegate_message` (`docs/delegates.md`, "Talking to a delegate"). A log that vanished is refused `session_not_found`; one that cannot be read or serialised `log_corrupt`. A `summary` subscribe, and one whose parent still runs the job, are refused as a delegate that is not running ("Lifecycle"). When the session cannot read its log to serve a connection, a line that does not parse or a failed read, it closes that connection: the client receives every line before the one that failed, then end of file. The session keeps running. Through the hub, the client receives `stream_closed` (`docs/events.md`) where a direct client receives end of file, and its next command for that session is rejected `not_subscribed` until it subscribes again. With `credential`, a subscribe that resumes an exited session starts it on that label, as `--credential` on a resume does (`docs/model-routing.md`, "Which credential a session uses"). On a running session it switches the label as the `credential` command does. A credential switch accepted while a model switch is queued applies to the queued model's provider, else the session model's provider. It applies to that subscribe only. A later subscribe, or a reconnect, carries no label unless it names one. A subscribe on a running session is accepted with one `command_accepted`, carrying only `last_seq` at `full`, even when its requested switch fails; the failure follows as an ephemeral `notice` (`docs/events.md`, "Usage and notices") carrying the switch rejection's code and message, and the session keeps its old label. When a session exits while a connection's `start` answer or `full` `subscribe` for it is pending, and the last line of its log is `fiber_exited`, the hub sends that line on the connection before any rejection. |
| `prompt` | Starts a turn. Rejected `busy` if a turn is running. Rejected `invalid_arguments` or `mcp_prompt_failed` when its `/name` runs an MCP server's prompt Fiber cannot get (`docs/mcp.md`, "Prompts and resources"). |
| `steer` | Sends a steering message, which joins the running turn at its next step boundary. |
| `steer_drop` | Removes a queued steering message, so nothing is applied. Names the message by the id of the `steer` command that sent it, as `steering_queue` lists it (`docs/events.md`). |
| `message` | Delivers a session message from another session (`docs/tools.md`, "Messaging other sessions"). During a turn it is a steering message; between turns it starts a turn. Rejected `closing` after `close`. |
| `cancel` | Ends the running turn (`docs/architecture.md`, "Cancellation"), and stops a running `shell` command. A `shell` that `cancel` stops before its command starts is rejected `cancelled`. Rejected `stale_request` if no turn is running and no `shell` command is. |
| `reply` | Answers an interaction the loop raised: approval, confirm, select, multi-select, text input or form ("Replying"). |
| `job_stop` | Stops a running job by `job_id`, at once, even while a model response streams (`docs/architecture.md`, "One inbox"). Rejected `stale_request` if the job is not running. |
| `job_input` | Writes `text` to a running job started with `tty`, as the `jobs` action `write` does for the model (`docs/tools.md`, "Background jobs"), and is accepted once written. The job's output reaches the client on its stream as usual. Rejected `stale_request` if the job is not running, and `invalid_arguments` if it was not started with `tty`. |
| `background` | Moves every shell call running in the current turn to the background (`docs/tools.md`, "Shell"). Rejected `stale_request` if none is running. |
| `reload` | Re-reads configuration, restarts changed MCP servers and extensions, and declares the tool set again (`docs/mcp.md`, "Reload"). Rejected `busy` if a turn is running; rejected with the start's code when the reload fails as a start would, changing nothing (`docs/configuration.md`, "When Fiber reads configuration"). |
| `sandbox` | Turns the session sandbox on or off for this session only, until `/reload` (`docs/sandbox.md`, "The rule"). Enabling while the sandbox is unavailable sets the setting on with one `sandbox unavailable` notice, confines no call and reviews every call; disabling never needs availability. A toggle on an already-on setting is a no-op with its reply. Accepted at once while idle, running or waiting; rejected `closing` after `close`. |
| `history` | Answers, in its `command_accepted`, with the session's durable lines from `from_seq` to `to_seq` inclusive, or to the latest when `to_seq` is absent, at most 256 lines. With no `from_seq`, it answers with the last lines up to `to_seq`, or up to the latest, at most 256; on an empty log, with none. With `session_id` naming a session this session's `forked_from` chain passes through, the set `rewind`'s `from_session_id` accepts, `from_seq` and `to_seq` count in that session's log, and the answer stops at the point the chain continues from: its lines up to the `seq` the next session on the chain names in `forked_from`, the lines the model receives (`docs/events.md`, "Rewind"). When `forked_from.project` is present, the reader opens that project's session directory directly; when absent, it uses this session's project. A missing parent fails closed. The session answers from its own read of the chain; the hub resumes no ancestor. A client pages back past this session's first line by reading `forked_from` from its `session_started`, asking `history` with that `session_id` and `to_seq` set to that `seq`, and doing the same for each further ancestor. A client pages for more. This is how every client pages history, the local terminal included: no client reads a session's log from disk (`docs/tui.md`, "History and paging"). Rejected `invalid_arguments` when `from_seq` is past the latest line, or past the point for an ancestor, and when `session_id` names any other session. |
| `artifact_page` | Answers with one page of a file under the session's `artifacts/`, starting at `offset`: at most 64 lines, the page size of history paging (`docs/tui.md`, "History and paging"), and at most 64 KiB, a longer line cut at a character boundary and continued on the next page. A client pages with `next`, so a file is never loaded whole; the terminal's call view reads a cut call's full output this way (`docs/tui.md`, "Swapped views"). The path is resolved as `read_file` resolves it ("A session's files"): outside `artifacts/` it is rejected `invalid_arguments`, and a missing file is `not_found`. An `offset` past the end of the file is rejected `invalid_arguments`. `size` is the file's size when the page is read: a file that grows is paged to that size, and one that shrinks during the read is rejected `io_failed`. `offset` and `next` count bytes; `lines` gives each line's starting byte, so a client maps a byte range to lines without counting `text`; bytes that are not valid UTF-8 become `�` in `text`, and an `offset` inside a character is rejected `invalid_arguments`. |
| `offered_file` | Reads one file listed by the pending repository offer and answers with its full UTF-8 `text`, with no size cap. The connection's reader answers it at once, even while a turn streams. Rejected `stale_request` when the offer is no longer pending or the session has no repository code; `closing` when its log is gone; `invalid_arguments` when the path is not exactly listed, resolves outside the workspace, is not a regular file, or is not UTF-8 text; and `io_failed` when it cannot be opened or read. A filesystem refusal names the path. |
| `tools` | Answers with every declared tool: its source, whether it is full, deferred or loaded, and its approximate size (`docs/tools.md`, "Seeing the tools"). |
| `hooks` | Answers with every hook and watcher the session registered: hooks first in hook-point table order and run order, then watchers in registration order. For a hook its extension, its entry when declared, its point, its `on_failure` and its phase when declared; for a watcher its extension, its entry when declared and its kinds. The terminal's `/hooks` view reads it (`docs/tui.md`, "Swapped views"). |
| `mcp_servers` | Answers with every configured MCP server: its name, the layer that declares it (`global`, `project` or `repository`), its state (`not-started`, `starting`, `ready`, `failed` or `needs-login`), the failure's sentence when it failed, its tool count, and for a repository's server whether it is approved (`docs/mcp.md`, "Servers, their state and the per-server commands"). The terminal's `/mcp` view reads it (`docs/tui.md`, "Swapped views"). |
| `mcp_login` | Runs for one MCP server the login `fiber mcp login` runs (`docs/mcp.md`, "What Fiber does with MCP"): it opens the browser and waits for the loopback callback, then stores the token and starts the server. Accepted at once and answered when the login ends. Rejected `invalid_arguments` for a server nothing declares, `mcp_server_unapproved` for a repository's server nobody approved, `busy` when a login for that server is already in flight, and `authentication_failed` when the login fails, storing nothing. |
| `mcp_reconnect` | Restarts one MCP server and answers with its outcome (`docs/mcp.md`, "Servers, their state and the per-server commands"). Restarts only the server it names. Rejected `busy` while a turn runs, `invalid_arguments` for a server nothing declares or when session-start MCP startup has not joined yet, and `mcp_server_unapproved` for a repository's server nobody approved. |
| `skills` | Answers with every skill discovery found (`docs/system-prompt.md`, "Skills"), including those `skills.disabled` switches off and those another skill shadows, which `commands` leaves out: in discovery order, each skill followed by the skills it shadows. Each entry is the skill's name, its description, the path of its `SKILL.md`, its source and, for an extension's skill, the extension's name, whether its header and place let the model load it, whether `skills.disabled` switches it off, the paths of the skills it shadows, and, on a shadowed skill, the path of the skill that wins. The model can load a skill only when its header and place allow it, it is not switched off and no skill shadows it. A skill whose header is invalid is left out, as discovery leaves it out. The list is fixed when the session starts, again at each turn start (the turn-start check's discovery, `docs/system-prompt.md`, "Added and removed skills"), again when an offer's approval loads extensions with no `reloaded` (`docs/events.md`, "`extensions_loaded`"), and again when it reloads. The terminal's `/skills` view reads it (`docs/tui.md`, "Swapped views"). |
| `quota` | Without `fetch`, answers at once with every provider credential label's cached quota and `quota.notice_at`. The first command starts loading quota providers off the request path; later commands read the same caches (`docs/tools.md`, "Fetching"). With `fetch: true`, starts a fetch for every label whose key read succeeded, whatever the cache's age, and answers once every fetch it started has ended. Each fetch keeps the 8 s timeout, so the answer comes within 8 s of the fetches starting, plus loading. A label whose fetch failed or timed out answers `unreachable`. A fetch already in flight for a label is shared (`docs/tools.md`, "Fetching"). |
| `credentials` | Answers at once with the provider a `credential` command would switch now, the queued model's when a model switch is queued, else the session model's; the credential labels it has, as a `credential_missing` names them; and the label it uses now (`docs/model-routing.md`, "Which credential a session uses"). A scripted session answers with no labels and no label. The terminal's credential picker reads it. |
| `commands` | Answers with every `/name` the session runs: each skill and prompt template that discovery keeps and `skills.disabled` does not switch off (`docs/system-prompt.md`, "Skills"), each MCP server's prompt (`docs/mcp.md`, "Prompts and resources"), and each extension's command (`docs/extensions.md`, "Commands and screens"), including a lazy extension's declared commands, which the answer lists from its manifest without starting its VM. Each entry is a name, a one-line description, the skill's `argument-hint`, or an MCP prompt's arguments as `<name>` when required and `[name]` when not, and a tag: `skill`, `template`, the extension's name, or the MCP server's name, and, on an extension's command, `extension` set to true. The list is fixed when the session starts, again when an offer's approval loads extensions with no `reloaded` (`docs/events.md`, "`extensions_loaded`"), again when it reloads, and again at each turn start that changes it. A client's `/` list reads it (`docs/tui.md`, "Slash commands"). |
| `model` | Switches model or thinking level at the next turn boundary. Takes a model reference and an optional thinking level. A switch that rebuilds the prompt cache is announced by the terminal with the rebuild's size first (`docs/prompt-cache.md`, "Switching model"). Rejected `invalid_arguments` for an unknown model, and with the credential's own code, such as `credential_missing`, when the new model's credential cannot be read (`docs/model-routing.md`, "When a credential is missing or fails"). |
| `credential` | Switches the session's credential label at the next turn boundary (`docs/model-routing.md`, "Which credential a session uses"). Accepted while a model switch is queued, it applies to the queued model's provider. The switch rebuilds the prompt cache, as a model switch does. It changes this session only; the terminal's `/credential` also saves the label. Its `command_accepted` names `provider`, the provider the switch applies to, which the terminal saves the label under. Rejected `credential_missing` for a label the provider does not have, naming its labels, and with the credential's own code when the label's source cannot be read. |
| `name` | Sets the session's name, which pins it against the model's `name_session`. Takes the text; empty text clears the person's name and unpins it. Written as `session_named`. |
| `compact` | Starts a compaction: the model's context restarts from a note the model, or an extension's `before_compaction` hook, writes (`docs/compaction.md`). Takes optional instructions saying what the next stretch of work focuses on. During a turn it applies at the next step boundary, as a steering message does; between turns it is a turn of its own whose input is the command. |
| `rewind` | Starts a new session process that continues a session from an earlier point (`docs/events.md`, "Rewind"), and answers with the new session's id, or the code the new session's start failed with, when its process could not start. Takes an optional `from_session_id`, default this session: this session or one its `forked_from` chain passes through, the session whose log `seq` counts in, and any other is rejected `invalid_arguments`, since it is rewound through the hub; an optional `seq`, default the start of the latest turn that is not a summary's (`docs/events.md`, `turn_started`, `rewind`); and whether to summarise, which first runs the old session's model in a turn of its own (`docs/events.md`, "Rewind"). With `at_end`, the point is the log's last line, resolved at admission; `at_end` with `seq`, `from_session_id` or `summarise` is refused `invalid_arguments`, and a log with a tool call with no recorded result is refused `not_step_boundary`. Every job still running stops (`docs/events.md`, "Rewind"). Rejected `busy` if a turn is running, `not_step_boundary` if `seq` is not a step boundary, `session_held` if another process holds the session, `delegate_session` if it is a delegate, and `summary_failed` if it asked for a summary that could not be made. |
| `change_workspace` | Starts a new session process as a rewind from this session's tip into another workspace (`docs/events.md`, "Change workspace"). Takes `path`: a relative path resolves at admission against the admitting session's workspace; a bare `~` or leading `~/` resolves against the hub's home. An empty path, an unusable home, or a missing or non-directory path is rejected `invalid_arguments` before anything starts, naming the path as typed. Compare resolved paths: the current workspace is rejected `invalid_arguments`, exactly `already in that folder`, without a log event, session start or prompt-cache miss. Every running job stops before the final `moved` event. The event names the new session, the last durable line before `moved`, and the resolved target workspace. The child continues from that point without a summary; its `session_started.forked_from` names this session and point, with `project` when the parent is in another project. Answers with the child id or its start failure code. A concurrent `change_workspace` or `rewind` is rejected `busy` until `moved` is durable, then `closing`; also rejected `session_held` when another process holds the session, and `delegate_session` for a delegate. |
| `shell` | Runs a shell command the person typed, as `!` does in the terminal. Takes the command and `send`, default false. Answered when the command ends. Accepted during a turn. |
| `propose_notes` | Proposes reviewer-note lines for one topic on the session's model, in a request of its own with no conversation, from the evidence `docs/permissions.md` "Setting up the notes" lists, with user names and passwords removed from every URL; answers `evidence`, `proposed` and `error`; when it sends the request, writes one `usage_recorded` with no turn and no action, and no configuration; rejected `busy` while a turn runs or an approval waits, and `closing` after `close`. For `read_only_commands` it sends no model request and writes no `usage_recorded`: `proposed` is built by template from the tally, and `evidence` is the counted subjects; an `answer` or a non-empty `earlier` is rejected `invalid_arguments` for this topic, while an empty `earlier` is omitted as absent; `busy` and `closing` are kept. |
| `command` | Runs an extension's command by name, with the text after it as arguments, as a person typing `/name args` does (`docs/extensions.md`, "Commands and screens"). Rejected `unknown_command` for a name no extension registers or declares. A first-run start that fails rejects the command `extension_failed` (`docs/extensions.md`, "Commands and screens"). |
| `close` | Accept no more prompts; finish the turn in flight, then any running jobs (`docs/tools.md`, "Background jobs"), and exit. With `now`, it starts a shutdown instead ("Shutdown"): the turn in flight ends, every job and delegate stops, and the session exits 0. A `close` with `now` is accepted also after `close`. |
| `import` | Runs the same one-time import `fiber import` runs (`docs/configuration.md`, "Importing"), and reports the same imported and left-behind lists. |
| `add_directory` | Adds a folder to the session's boundary. `path` is resolved against the workspace, with symlinks resolved, and must name an existing directory outside a `.git/` or `.fiber/` tree; any other path is rejected `invalid_arguments`. A folder that is itself a `.git/` or `.fiber/` directory, or sits below one, is rejected too: it never joins the boundary. A folder already inside the workspace or an added folder is accepted, and no event is written. There is no removal: an added folder lasts for the session, and a `/cd` or a new session drops it. The workspace stays the primary path base. |

Rejection codes: `malformed`, `invalid_arguments`, `unknown_command`,
`not_subscribed`, `not_found`, `busy`, `stale_request`, `not_step_boundary`,
`session_held`, `delegate_session`, `summary_failed`, `closing`, `indeterminate`,
`duplicate_command`, `session_not_found`, `message_refused`, `hook_failed`,
`io_failed`, `cancelled`, `mcp_prompt_failed`, `authentication_failed`, `config_invalid`, `connection_failed`, `credential_failed`, `credential_missing`, `extension_failed`, `extension_incompatible`, `extension_missing`, `extension_not_found`, `extension_not_installed`, `extension_required_failed`, `extension_unapproved`, `fetch_failed`, `hook_unapproved`, `log_corrupt`, `mcp_required_server_failed`, `mcp_server_unapproved`, `model_ambiguous`, `model_unconfigured`, `no_model`, `session_has_dependents`, `usage`, `version_conflict`, `from_session`.

A prompt or steer that a hook refuses is rejected `message_refused`, with the
hook's reason and extension in the message. One whose blocking hook failed is
rejected `hook_failed`. A `fiber ask` whose first prompt is rejected exits 1,
with the rejection as `fiber_exited`'s `error`.

**`reply` answers every interaction that asks something, not just approvals.**
`docs/architecture.md` fixes the set: "Fiber ships one closed, versioned set
of interactions — approval, confirm, select, multi-select, text input and
form — carried on the same request events the loop uses to ask a human
anything, and answerable by any connected client including a headless one." The interaction kinds are
versioned and may grow; one command that carries a `request_id` does not have
to grow with them. What happens to a stale one is already `docs/events.md`'s:
"a reply naming a request that is no longer pending is rejected and does
nothing, so a late approval can never authorise a different action."

**Editing a queued steering message is drop, then steer.** If the loop
drains the queue between the two, the new text joins one step later. If it
drained before the drop, the drop is rejected `stale_request`, so the client
knows the original was applied. Nothing is lost or applied twice.

**A delegate is reached on its own connection.** A client that shows a
delegate subscribes to that delegate through the hub, and sends it `steer`
and `reply` there like any session. No session forwards a command to another
(`docs/delegates.md`).

**`job_stop` names a running `job_id`.** It is rejected `stale_request` if the
job is not running. The terminal lists jobs with `/jobs` and can stop one from
there. The list is a fold of the log, so there is no driver list command.

**`job_input` types `text` into a running job started with `tty`.** It is
rejected `stale_request` if the job is not running, and `invalid_arguments`
if the job was not started with `tty`. A write the terminal refuses is
rejected `io_failed`.

**`background` frees the turn without a message.** It moves every running
shell call to the background, as a person's Ctrl+B does, with nothing sent
to the model. The terminal binds it to Ctrl+B. It never kills a command: the command becomes a
job and keeps its timeout.

**`shell` runs the person's own command, and the model sees it only if asked.**
It runs in the session's workspace with the shell and output cap of the shell
tool (`docs/tools.md`, "Shell"), and `cancel` stops it. It has no timeout: it
runs until it exits or the session shuts down. The 600,000 (10-minute) default
in `docs/tools.md` ("Timeout") bounds the agent's `shell` tool calls, not this
command. It needs no approval:
the person typed it, and a client that can attach already controls the session
([#30](https://github.com/aakshintala/fiber/issues/30)).

- With `send` false, the output goes back in the command's
  `command_accepted` to the client that sent it and is never logged. The
  terminal's side panel reads git state this way.
  While it runs, the output reaches only that client, as
  `shell_command_delta` (`docs/events.md`, "`shell_command_delta`"), and
  never reaches the log.
- With `send` true, the loop writes the output as `shell_command`
  (`docs/events.md`) when it takes the command, after it ends, and the
  command's `command_accepted` carries no result. It joins the next turn's
  input, never the running turn. The terminal sends it for `!command`, and
  sends `!!command` with `send` false.
  Once the command has started, the loop writes `shell_command_started`
  (`docs/events.md`, "`shell_command_started`"), and every attached client
  gets its output as `shell_command_delta` while it runs.

Settled by
[#148](https://github.com/aakshintala/fiber/issues/148).

**`rewind` starts a new session process.** The session being rewound closes
with `rewound` while it still holds its lock, and the hub starts the new one,
whose `session_started` names, in `forked_from`, the old session or the ancestor whose log the point is in. Each client
connected to the old session is sent the new session's id and is subscribed to
it by the hub at the level it held, with no `stream_reopened`; a client's own
`subscribe` at that level is then rejected `invalid_arguments` like any other. When the new session's start is refused, the rewind is rejected with the start's code, and no client is moved to the new id. The hub starts it again when the old session's process exits, as it does for a rewind no client relays. Until a start succeeds, a command for that id is rejected `session_not_found` while the new session has no log; once it has one, the command resumes it as for any session ("Lifecycle"). For a session no process holds, the hub starts a session process for it, and
that process rewinds it.

**`change_workspace` moves the session as a rewind from its tip.** It is a
separate command, not an option on `rewind`. The path resolves against the
workspace of the session that admits it. The first admitted `change_workspace`
or `rewind` wins; while it is in progress, another of either command is
rejected `busy` until `moved` is durable, then `closing`. A command that reaches the old id after the move resumes that
session in its recorded workspace, as a session ending `rewound` does; it is
not forwarded to the child. Clients connected at the move switch to the child.

The old session stops its jobs, writes `moved` with the child id, the last
durable line before `moved`, and the resolved target workspace, then the hub
starts the child. When the inbox disconnects with jobs still unfinished, the
move fails without writing `moved`: buffered ends are still written, no end
is fabricated, and the acknowledgement is never answered. Its
`session_started.forked_from` names the old session and
that point. When the projects differ, `forked_from.project` names the old
project key; otherwise it is absent. The child starts with no summary and no
prompt. Each session keeps the workspace recorded in its own
`session_started`. If child startup fails, the old log stays ended and the hub
retries the same child id once when the old process exits, as for rewind. The
command answers with the child id or the start failure code. No rollback or
new child id is made. The new folder's configuration layers, instruction
files, MCP servers, extensions and repository approval load as they do for any
new session, and the switch costs one prompt-cache miss. Session grants and
repository-code answers do not carry over; known hosts and the conversation do.

**The set is a floor, not a proof.** It is what Fiber's settled semantics
require today. A later ticket may add one. Adding a command is additive and not
breaking, which is why `unknown_command` exists: an older Fiber tells a newer
client no, in words, instead of ignoring it.

A driver that needs a command Fiber does not define has found a hole in the
contract, not a reason for a private channel. Premise 5 gives the TUI "no
privilege a second GUI client would not have", so a command the terminal needs
is a command every driver gets.

### Replying

`reply`'s answer keys are the keys of the line it causes, so a client builds a
reply from the table it already reads.

An interaction (`interaction_requested`) is answered with `declined: true`, or
with the answer keys for its kind: `confirmed`, `labels`, `text`, or `answers`
with an optional `note` (`docs/events.md`, `interaction_resolved`).

An approval (`permission_requested`) is answered with these keys, which
`permission_resolved` records:

| Key | Type | Required | Meaning |
|---|---|---|---|
| `decision` | string | yes | `allow` or `deny` |
| `feedback` | string | no | with `deny`, what the person typed; the model receives it |
| `remember` | object | no | with `allow`, on a request that offers a `rule`: `scope`, which is `session` for a session grant or `project` for a standing rule in the project's rules file, and `prefix`, which is the request's `rule.subject` or `rule.prefix` |

```json
{"id":"c_91be","command":"reply","args":{"request_id":"r_2c01","decision":"allow","remember":{"scope":"project","prefix":"npm test"}}}
```

An offer of a repository's code (`repository_code_offered`) is answered with
`decisions`: an array of strings, one per offered item in the offer's order,
each `approve`, `skip` or `never`, which `repository_code_resolved` records.

A reply is rejected `stale_request` when its request is no longer pending, and
`invalid_arguments` when its keys do not fit the request: another kind's
answer keys, a typed answer that does not fit its MCP elicitation field
(`docs/mcp.md`, "Elicitation, sampling and roots"), `feedback` with `allow`,
`remember` on a request with no `rule`
or with a prefix the request did not offer, or `decisions` whose length is
not the number of items offered. A global standing rule is added by
editing the global rules file, never from an approval.

## Lifecycle

**Every process announces itself with `fiber_started`**, carrying the Fiber
version, the `schema_version`, the `session_id`, and whether the session is
new or resumed. In a new session it follows `session_started`, the log's
first line; in a resumed process it is the process's first line
(`docs/events.md`, "Session and turn").
`fiber ask --resume <id>` and `fiber resume <id>` take the same selector: a
full session id or any prefix of one that is unique among the project's
sessions. A session whose plain directory or repository is gone is opened from
home, because `fiber resume <id>` looks only in the current project. A selector
that names another project's session is an error saying which directory to run
from, or that the directory is gone and Home's session list opens or deletes it.
`sessions archive`, `export` and `delete` select the same way. A delegate is
not selected by them or by `fiber resume`: the error names its parent. The one
exception: `sessions export` and `sessions delete` select a delegate by its own
id when no session with its parent's id exists in any project. A parent whose
log cannot be read still exists, and so does one Fiber cannot look for, as when
a project directory cannot be searched.
`fiber ask --resume` still takes a delegate's id. `fiber resume` with no id opens home. `fiber ask --resume` with no
id is a usage error, because `ask` has no list to show.
`--model` and `-c` on `fiber ask --resume` take effect only when the resume
starts a new process. A running session keeps its current configuration and
ignores them. A new session records only starting `-c` settings Fiber applies;
an ignored key still produces its `config_key_ignored` notice. For an
object-form setting, Fiber omits only ignored members and keeps accepted ones.
A resumed process restores accepted starting `-c` settings after file layers,
then applies explicit resume-time values. Fiber does not restore model,
thinking, credential or reviewer settings from that saved list. Model, thinking
and credential settings follow their own lifecycle rules; reviewer mode comes
from the session's first events.

Fiber skips a saved non-sandbox value it ignores or refuses and writes a
`config_invalid` notice that names the key but not its value. An ignored or
refused saved `sandbox.*` value fails the resume with `config_invalid`. An
explicit resume-time value for the same parsed sandbox key replaces the saved
value before validation.

A rewind, workspace move or top-level fork uses the same skip-or-fail rule
before starting the child session. If a saved `sandbox.*` key fails, the
continuation writes no child session and leaves the source unchanged. A child
session records the inherited settings without skipped values; delegates do
not copy the source settings.

**A session exits when it has been idle for `session.idle_exit_ms`**, 30 minutes
by default (`docs/configuration.md`), whoever is connected. Idle means no turn
running, no jobs running and no cache warming and no session message waiting
to join a turn (`docs/prompt-cache.md`,
"Warming while idle"). Waiting on an approval or a question is idle
unless a session message is waiting to join the turn,
because nothing is in flight. A question `ask_user` raised counts as idle
only once every other call of its step has its result; until then the
session waits for the answer. Connected clients do not keep a session alive: a
phone or a terminal left open is connected all the time. Leaving never
cancels. When the delay passes, Fiber exits.

**A session left unattended with jobs running checks them once.** Unattended
means no prompt or steer from a person or a driver for
`session.idle_exit_ms`, jobs or no jobs. A session message is neither. A running job keeps a session from being idle, so the idle delay
never ends it; instead, when it has been unattended that long with jobs
running, Fiber wakes the model once with the jobs check: a notice listing
the running jobs and telling it to stop any that look hung or that it no
longer needs, judging from each job's output file. The session does not end.
The check fires once and is armed again only by the next prompt or steer, so a job
the model keeps does not cost a turn every delay.
A job an extension started with `host.delegate` holds no session open and is
not in the jobs check: it does not make a session busy, and a session that
ends normally stops it.

**A delegate exits as soon as its run finishes**: its final answer is written
and its own jobs are done. It does not wait for `session.idle_exit_ms`. A later
`delegate_message` resumes it (`docs/delegates.md`).
The jobs in this rule do not include a job an extension started with
`host.delegate`: it holds no session open and is not in the jobs check.

**A `fiber ask` session exits when its turn ends** and its jobs are done.
The jobs in this rule do not include a job an extension started with
`host.delegate`: it holds no session open and is not in the jobs check.

**A prompt sent to an exited session through the hub resumes it**, then
delivers the prompt. A client showing a session that exits keeps showing it,
because its conversation is its log.

**A delegate is never resumed through the hub.** It resumes only through its
parent (`docs/delegates.md`, "Talking to a delegate"). A command for a delegate
that is not running is refused `session_not_found`, "A delegate resumes only
through its parent." A delegate whose log ends in `fiber_exited` is refused at
once, without the shutdown wait below — except a `full` `subscribe`, which replays the finished run's log instead: `command_accepted` carries `last_seq`, then the fold follows, with no live tail after it. A log that vanished is refused `session_not_found`; one that cannot be read or serialised `log_corrupt`. A `summary` subscribe, and a `full` one whose parent still runs the job, are refused as a delegate that is not running. A running delegate is reached as any session.

A session whose log ends in `fiber_exited` has exited, even while its process
is still shutting down. The hub does not pass on a `closing` answer from it: it
resumes the session and delivers the command. If that resume fails
`session_held`, the hub waits for the old process to release the lock, up to
the 5-second shutdown bound, and the client gets `session_held` only once the
bound has passed. Commands keep their order across that resume ("What the hub
speaks"). A command read after `close` still gets `closing`, except a `close`
with `now`, which is accepted and upgrades the close. A line that arrives
after the session stopped reading is re-routed after the clean exit, as the
relayed-command table says, and a direct client reads end of file. Once a
session has accepted a `close` the hub relayed, with or without `now`, the hub
resumes it after its `fiber_exited` only for a `prompt`, a `full`
`subscribe`, `rewind` or `change_workspace` and rejects any other command for it
`closing`; the hub keeps that mark in memory only and forgets it when the session
resumes.

What the client receives for a command the session left unanswered depends
only on how the session ended, as the tables under "What the hub speaks" say;
an acknowledgement that consumes the in-flight write first is forwarded instead,
and a late write result changes nothing.

**A resume whose workspace is gone and cannot be made again is refused
`io_failed`.** For a resume that needs a new session process, the hub checks
the workspace before starting one. A missing workspace is unrecoverable when
the session recorded no Fiber `worktree`, so the workspace is a plain
directory, or when the session recorded a Fiber `worktree` but its repository
is gone too. When it is unrecoverable, the hub rejects the resume with
`io_failed`, and the message names the missing path, the workspace or the
repository: "<path> no longer exists". A recorded Fiber worktree whose
repository still exists is made again when its worktrees directory can be
written to and searched. If that directory is missing, Fiber checks its
nearest existing ancestor instead. If the existing directory, or the nearest
existing ancestor when it is missing, cannot be written to and searched, the
workspace is unrecoverable and resume opens it read-only. Once the worktrees
directory can be written to and searched again, resume makes the worktree. A
live session is attached as before, without the check.

**A resume refuses a workspace that now holds a different repository.** When
a session has `workspace_identified` roots, `fiber resume`,
`fiber ask --resume` and a hub resume compare those roots with the repository
at the recorded path. If the existing path is no longer a Git repository, or
its root commits share none with the recorded roots, the resume is refused
`io_failed` with "<path> now holds a different repository". Fiber checks
whether the path exists first, so a missing path keeps the "<path> no longer
exists" refusal. Sessions without recorded roots keep legacy resume behavior.
Start a new session, or use `change_workspace` ("Change workspace") to
continue in the other repository.

The check guards against resuming into a different repository by accident; it
is not proof that the workspace is the original checkout. A session with no
recorded roots (a plain directory, an empty, unborn or shallow repository, or
an older log) resumes without it, and any shared root commit counts as the
same repository. Same-user control of the workspace is outside the refusal
boundary (`docs/permissions.md`, "Sessions on the sockets").

**A session whose workspace is gone and cannot be made again is still
readable.** A `full` `subscribe` for it is not refused: the hub replays its
log instead, as for a finished delegate. `command_accepted` carries
`last_seq` and `workspace_gone`, the missing path, then the fold follows,
with no live tail. The hub answers `history` for it from the log, its
`forked_from` chain included, as the session would. Nothing resumes it, so
nothing unarchives it. Every other command for it is refused `io_failed` as
above.

**A session that never got a prompt leaves nothing behind.** A session that
exits with no `turn_started` and no `repository_code_offered` in its log
deletes its own directory, unless its `session_started` has `forked_from`
and its process started: a rewind's new session is kept, because the old
session's `rewound` points at it, and so is a new session a
`change_workspace` started, because the old session's `moved` points at it.

**`close` ends the session whoever else is attached.** It accepts no more
prompts, finishes the turn in flight, then any running jobs (`docs/tools.md`,
"Background jobs"), and exits. With `now`, it starts a shutdown instead
("Shutdown"), and is accepted also after `close`.

One rule covers every case that matters. A GUI that dies mid-turn closes its
connection, and the session finishes the turn. A phone that loses its
connection mid-turn loses no work. A delegated run is spawned with its prompt
supplied, so it runs until the model's final answer, twenty minutes if it
takes twenty minutes; its caller's turn ending changes nothing.

There is no detach command. A client leaves by closing its connection. How the
terminal leaves, and how it stops one session, is `docs/tui.md`, "Quit".

**A request re-raised on resume keeps its `request_id`.** A `reply` sent
through the hub to a session that exited on a pending request makes the hub
resume the session, then deliver the reply. A late reply still cannot
authorise a different action, because a different action is a different
request.

**A pending approval, question or repository offer does not keep a session
alive past the idle delay** (an offer: `docs/events.md`, "Repository code").
A session message waiting to join the turn does keep it alive: the session is
not idle while one waits. An approval or question wait then ends only on its
answer, a cancel or `close`; a repository offer's wait, which comes before
the turn starts and so cannot be cancelled, ends only on its answer or
`close`. Each of these runs the message.
When the delay passes with any of them pending, the session exits, and
`fiber_exited` names the request it stopped on, the approval or question when
an offer is pending too. Resuming the session raises
the request again and the turn goes on from there. `fiber ask --resume` on such
a session has no one to answer, so it refuses the request, lets the model finish
the turn, and then runs its prompt as the next turn; the prompt waits behind that
turn. The hub lists such a session as waiting on the person, from `recent.jsonl` (`docs/state.md`).
Three cases have no one to wait for, and there escalation is a block as
`docs/permissions.md` ("Headless") describes: a session started by
`fiber ask`, a supervised session, and a session that has been sent `close`.
In all three, and in every delegate, an `ask_user` question ends the turn
instead, and the driver resumes or prompts the session with the answers
(`docs/tools.md`, "Asking the person").

**A pending elicitation waits within its call's timeout.** An MCP call is in
flight, so the session stays alive for it, and no longer than the call's
timeout (`docs/mcp.md`, "Calls").

**A prompt arriving mid-turn is rejected `busy` and starts nothing.** Steering
is the mid-turn channel. Fiber holds no prompt queue that no durable event
describes; the admission-ordered steering queue is the only queue.

**Cancellation targets the turn, not the process.** What it does is the
concurrency section of `docs/architecture.md` and adds nothing here.

**Exit codes: 0 success, 1 failure, 2 usage, 129 SIGHUP, 130 SIGINT, 143
SIGTERM.** Usage is Fiber called wrongly: a bad flag, no prompt, no tty.
`fiber ask` exits 1 when its turn failed; a session the hub
started exits 1 only when the process itself failed (`docs/errors.md`, "What a caller gets").
What a signal guarantees before the process goes is "Shutdown".

## What a caller gets back

Nothing on this door is a second format. `docs/events.md`: "Filter a
non-interactive run's stdout to durable lines carrying its own `session_id` and
you have `events.jsonl`, byte for byte."

- **The verdict** is `fiber_exited`, the last line, which copies the final
  message's text so a one-shot caller reads one line and is done.
- **Questions** are `fiber_exited.questions`, when the model asked with
  `ask_user`. The run exits 0, and the caller resumes the session with the
  answers as its prompt (`docs/tools.md`, "Asking the person").
- **Finished or died** is whether `fiber_exited` is there at all. A
  `fiber_started` with no matching `fiber_exited` means the process died.
- **A failure before any session exists**, such as invalid configuration or a
  missing credential, still ends stdout with a `fiber_exited` line carrying the
  error, with no `session_id` (`docs/errors.md`, "Before a session exists").
- **Progress** is the ephemeral lines. They carry no `seq` and never reach the
  log.

Two consequences for the door: **stdout carries no terminal escape codes and
no tty is required**, because either would break that byte-for-byte equality.

## Processes

Settled by
[Process architecture: core, TUI and shared services](https://github.com/aakshintala/fiber/issues/81)
and [Control center](https://github.com/aakshintala/fiber/issues/256); the
rationale and the rejected layouts are
[ADR 0009](adr/0009-each-session-is-one-process.md).

- **Every session is one process**, running a command that hosts a session in
  that process: the internal `session` command, in-process `ask`, or the case
  runner's `extension-case` child. The hub starts one for a client; a parent
  starts one for each delegate. Each session starts its own MCP servers
  and extensions, so nothing is shared between sessions
  (`docs/mcp.md`, `docs/extensions.md`).
- **No session has a pipe driver.** Every driver is a client over the
  session's socket. `fiber ask`'s stdout is a watcher.
- **A delegate is a child process of its parent's keeper.** The parent
  is an ordinary client over the delegate's socket. The keeper creates a Unix
  socketpair for the delegate's stdin lifeline. It sends no delegate input on
  that socketpair, but answers the delegate's fixed peer query from the live
  session-control connection; a valid reply is still checked against the
  delegate's current parent pid. End of file or a read error means the keeper
  is gone, and the delegate shuts down ("Shutdown"). A dropped socket
  connection is only a client leaving; the parent reconnects.
- **An image child is a short-lived process, one per image or PDF.** The session
  starts it by running `fiber` again with an internal command, not a door,
  so the child always matches its parent's version. The session process
  runs no image code; the child reads the header too
  (`docs/model-routing.md`, "Image limits"). The same child, run with `pdf`,
  counts a PDF's pages and cuts a page range (`docs/tools.md`, "read").
  Run with `--png`, the same child reads the named file's JPEG, PNG, GIF
  or WebP bytes and writes one PNG to standard output, exiting 0. A JPEG
  or WebP over 50 megapixels is refused from the header, and an image the
  child cannot decode fails with the decoder's reason on standard error:
  both exit 1. A standard-output write failure exits 3, and bad usage
  exits 2. The terminal runs it as `fiber image --png /dev/stdin` with
  the stored JPEG or WebP bytes on stdin for inline display on Kitty.
  Spawning a child that does
  nothing takes 1.7 ms on macOS, measured with the probe in
  `research/image-limits/README.md`.
- **The terminal is its own process, a client of the hub.** It has a `full`
  connection to the session on screen and a `summary` connection to each
  session it has opened, stopped or closed, through the hub. It shows every
  other live session from the hub's feed. It draws what arrives and has no path to state the stream
  does not carry. A terminal crash, or an error in a TUI extension, cannot
  interrupt a session's work.
- **Every running session listens on a local socket** at
  `~/.fiber/run/<session_id>` (`docs/state.md`), reachable only by the account
  that owns Fiber home. Being that account is the authentication. The hub, a
  delegate's parent and session messages use it; every other client reaches it
  through the hub. The process holding the session's lock owns the socket: it
  removes any old one before binding, and nothing else ever removes one.
- **Resuming a session that is still running attaches to it.** A session log
  has one writer at a time (`docs/events.md`), so a resume never opens a
  second one. Resuming a session whose keeper holds its lock takes the
  handover (`docs/tools.md`, "The keeper"). A
  `full` connection folds the log by `seq` first, then streams.
- **A client attaches across versions only when it can read the stream.** A
  session, and its keeper (`docs/tools.md`, "The keeper"), keep the binary
  they started with through `fiber update`. A client
  reads the session's `schema_version` from `fiber_started`; an additive
  difference is fine (`docs/events.md`, "Versioning"), and on a breaking one
  the client says which version the session runs and declines with
  `session_held`, so the person can close it or let it exit. A resume that
  finds the session's keeper at a version it cannot read declines the same
  way, naming the keeper's version, and works once the keeper exits.
  An additive change (a new kind, a new optional field, or a new value in an
  open set, `docs/events.md`, "Versioning") never bumps `schema_version`, so a
  different integer means breaking.

The socket is the only path into a running session. The terminal, a parent
session, a GUI and a phone through the hub are the same kind of client, as map
premise 5 requires.

## Shutdown

Settled by
[Shutdown: what SIGTERM has to guarantee](https://github.com/aakshintala/fiber/issues/34);
that ticket's resolution holds the rationale and the rejected alternatives.
What reference agents do, and what a crash leaves behind, are
`research/shutdown/`.

A shutdown is Fiber stopping because a signal, or a `close` with `now`,
told it to. It is bounded, it
stops everything the session started, and it asks nobody anything. Exiting
because the work ran out ("Lifecycle") and `close` without `now` are not shutdowns: both
wait for jobs without a cap. A supervisor that wants the work finished sends
`close` without `now`; when its patience runs out, it sends `close` with `now`,
or SIGTERM.

**Three signals, one path.** SIGTERM, SIGINT and a real SIGHUP each start a
shutdown. They differ only in the exit code: 143, 130 and 129. A second
SIGTERM or SIGINT during a shutdown skips the grace period below: every
process group still alive gets SIGKILL at once, and Fiber writes what it
knows and exits.

When a delegate's lifeline reaches EOF, the reader marks it closed before it
handles SIGHUP. The delegate still exits 129, but its own `fiber_exited.error`
carries `session_ended`. A real SIGHUP does not set this cause.

A `close` with `now` takes the same path with exit code 0: the door answers
it, then starts the shutdown a first signal would. A shutdown that already
started keeps its code: a `close` with `now` after a signal changes nothing,
and a repeat does nothing. A SIGTERM or SIGINT after it is a second signal.

**What happens, all at once:**

- The model request's socket is closed.
- Every running tool call's process group, every job's and every delegate's
  gets SIGTERM. A group still alive 800 ms later gets SIGKILL, and Fiber
  reads its output for at most 2 s more: the sequence in `docs/tools.md`
  ("Stopping a command"). Groups are signalled together, never one after
  another. Six groups that ignore SIGTERM took 0.81 s in parallel and 4.85 s
  in sequence (macOS arm64, `research/shutdown/probe5_nested_kill_cost.py`).
- Every extension callback in flight ends, and every `host.exec` process
  group it started gets SIGTERM with the rest: a group still alive 800 ms
  later gets SIGKILL, as a tool call's does.
- Startup Git commands, including `git worktree add` and its hooks, run among
  the startup reads and stop with them. Other Git commands are short local
  reads in their own process group; shutdown does not signal them, so they may
  finish or fail after Fiber exits. The separate group also means terminal
  Ctrl-C does not reach a running Git command.
- A delegate is a session process, and SIGTERM starts its own shutdown.
  Its parent waits for it to exit, up to the bound, rather than sending
  SIGKILL at 800 ms, so the delegate stops its own commands and writes its
  own `fiber_exited`. Depth is capped at 2 (`docs/delegates.md`) and every
  process forwards the signal before doing anything else, so every level of
  a tree counts down from almost the same moment.
- Each MCP call in flight gets `notifications/cancelled` and ends `failed`
  with code `mcp_cancel_requested`, as on a cancelled turn (`docs/mcp.md`,
  "Calls"); a pending elicitation goes with its call. Then each stdio
  server's stdin is closed. Each server runs in its own process session and
  process group, and its process group gets SIGTERM, then SIGKILL 800 ms
  later. A server still starting gets the same if Fiber has its process back
  from the start within 800 ms of the stop. After that Fiber gives the start
  up, and kills a process that comes back later without SIGTERM.
- A credential command a `model` or `credential` switch is reading gets SIGKILL, and the
  switch is rejected `closing`. On a foreground entry path (`fiber models`,
  `fiber refresh-model-lists`, the terminal picker) it gets SIGKILL again until its
  group is empty, within the shutdown bound: the entry point exits once every such
  group is empty, or at the bound.
- No model request is made, no ending notice is given, and no hook runs.
  Because no `after_tool` hook runs to redact it, a call cancelled by shutdown
  completes with no content and no artifact.

**What is written.** The turn in flight ends as the cancel key ends it
(`docs/architecture.md`, "Cancellation"): each tool call completes
`cancelled` once its group is empty, each job `cancelled`, a compaction in
flight `cancelled`, and the turn `turn_completed { outcome: interrupted }`. Two
things differ from a cancel: a pending approval, question or repository offer stays pending, so
resuming raises it again (below), and queued steering messages start no turn. They
were never logged, so they are gone. A question `ask_user` raised stays
pending only when no later call of its step is still without a result;
otherwise it ends as on a cancel, with `interaction_resolved` by `fiber` and
`declined: true`, so the later calls' results are written in order. An extension's pending `host.ask` is the
exception: its asker lives in a Lua VM that does not survive the exit, so
`fiber_exited` follows an `interaction_resolved` with `declined: true` and `by`
`fiber` for each of them, and resuming raises nothing. A request already answered when the signal
arrives was not pending: its answer stands, and a call it allowed completes
`cancelled` without running.
Nothing is written for a call before it has stopped. Each `host.exec` run that an ended callback started writes its `extension_exec` once its group is empty, before `fiber_exited`. Then `fiber_exited`
with the exit code and no final message, the socket is unlinked, the lock is
released, and the process exits.

A session waiting on an approval, a question or a repository offer when the signal arrives has nothing running
(`docs/architecture.md`: "Permission decisions are made in order, before any
of them runs"). It stops its jobs and exits with `suspended_on` naming the
request, as it does when the idle delay passes ("Lifecycle"), and resuming
raises the request again.

A signal that arrives before Fiber starts writing `fiber_started` exits with the code
and writes no durable event; one that arrives while it is being written takes effect once it is written, as the started process's shutdown. An ephemeral `clients` line already sent to a
client that attached stays sent. A signal that arrives before Fiber starts writing `fiber_started` also writes one diagnostic line (`docs/state.md`, "What each part holds").
Once `fiber_started` is written,
`fiber_exited` always is, unless the process dies or reaches its kill point.

**The bound is 5 seconds** from the signal to exit, per process. The
command stage is at most 2.8 s (800 ms grace plus 2 s drain), the levels of
a tree run concurrently, and the rest is margin. It sits under the
supervisors Fiber runs under: Docker sends SIGKILL 10 s after SIGTERM,
Kubernetes 30 s, systemd 90 s (each one's documented default, not measured).
At 4.9 s, every group still alive gets SIGKILL, one diagnostic line with code `timeout` goes to the process's own diagnostic log (`docs/state.md`, "What each part holds"), with at most 100 ms allowed for it, and the process exits with the same code, writing
nothing more: the loop may be stuck holding the log, so no other thread
writes to it. The log ends as a process that died leaves it, with no
`fiber_exited`, and a resume reads it as it reads any such log: a call left
open has an unknown outcome and is never re-run, and a job left open is
the keeper's, as after a crash. A child started in the instant before the
bound fires may outlive Fiber.

**What a crash leaves.** A crash, a SIGKILL, or a supervisor that gives up
before the bound leaves the session's keeper running (`docs/tools.md`, "The
keeper"). The keeper stops each command that was still a tool call, keeps
every job and delegate running, and writes each one's end into the
session's log. A resumed session takes the log back from the keeper and gets
every job's real result. Fiber never signals a process by a recorded process
group or start time, because neither can prove the process is still the one
recorded: it reaches its jobs only through the keeper.

A delegate whose parent died carries on and finishes its task, and its
own log is complete. The resumed parent reads that delegate's log, writes its
`delegate_finished` if the keeper wrote its end, and writes any
`usage_recorded` lines it is missing (`docs/loop.md`, "Spending budget").

If the keeper itself dies, a command whose output goes to a pipe the keeper
held dies at its next write, and any other command keeps running unwatched
(macOS arm64, `research/shutdown/crash-cleanup.md`). A delegate stops within
the shutdown bound, because its lifeline closes (`docs/delegates.md`,
"Lifetime"). Each command it leaves completes `orphaned` on resume. A delegate
whose own log has a matching exit is settled from that exit instead, as
`cancelled` with `session_ended`, and is `orphaned` only otherwise
(`docs/events.md`, "Resume"; `docs/delegates.md`, "Results").

**The terminal and the hub.** Closing the terminal closes its connections,
and each session follows "Lifecycle". Stopping the hub ends its relays, and
each session sees its clients leave. Neither stops a session.

On SIGTERM, SIGINT or SIGHUP the hub sends each websocket a close message
saying it is stopping, closes its local connections and exits. It does not
drain, because it holds no session. A client reconnects and resends, with the
same id, each session command it had no answer for; a session that already
accepted one rejects the copy `duplicate_command` ("The command line"). A
hub command with no answer is not resent: in the terminal it settles as "No
answer before the connection was lost." and its text returns to the draft.

## The hub

Every client reaches sessions through the hub, the local terminal included.

- **The hub holds no session.** It lists sessions, starts and resumes them
  (never a delegate, which resumes only through its parent:
  `docs/delegates.md`), and relays every client connection to a session's socket.
  A session is running when its socket accepts a connection and its lock is
  held. A held lock whose holder label starts with `keeper ` is the keeper
  holding a crashed session. A lock nobody holds is a log to resume, whatever
  its text says. Its crash or its restart drops client connections and ends
  no session. Clients reconnect.
- **It finds every running session by a socket that accepts a connection.** Each running session has
  a socket at `run/<session_id>`, whoever started it, a `fiber ask` run
  included. The hub reads `run/` when it starts and watches it for new
  sockets, so it also finds sessions that were running before it restarted.
- **It serves one feed.** The hub holds a `summary` connection to every
  running session and serves each client the latest `session_status` of every
  running or waiting top-level session, across all projects. Before it passes
  a `close` to a session, the hub connects to it if it has not yet, so an
  accepted `close` is followed by that session's `session_left`, however soon
  the session exits. If it cannot connect, it does not pass the `close` on, and
  rejects it `io_failed`. When a session's
  socket closes, the hub sends `session_left` with `how`: `exited` when the
  log ends in `fiber_exited`, `rewound` or `moved`, otherwise `crashed`. A
  session whose directory is gone, because it was never prompted, is `exited`,
  and the hub follows with `session_deleted`, so no client lists a row that
  cannot be opened. A process
  that died cannot add itself to `recent.jsonl`, so the hub appends the
  crashed session's row (`docs/state.md`). A crashed session stays in the
  feed, with its last `session_status`, until it is resumed or a client sends
  `dismiss`. Exited sessions
  come from a paged query over `recent.jsonl`, filterable by project, newest
  first (`docs/state.md`). Delegates are never in the feed or in that query;
  a client shows a delegate when the person opens its parent. A `dismiss`
  sends no line to clients already subscribed: a client showing the session
  drops it at its next subscription. When a session is deleted or archived,
  the hub sends `session_deleted` or `session_archived` with its
  `session_id` and `project` (`docs/events.md`, "The envelope"), so every
  subscribed client drops its row and re-asks that project's counts.
- **Only its start scan records a refusing socket as a crash.** At start,
  an eligible non-keeper session whose socket refuses connections is
  recorded as crashed and its stale socket is removed. Later scans leave a
  refusing socket in place and retry it, because a resumed session may not
  have bound its socket yet.
- **It starts sessions with the internal session command**, in the workspace
  the client names. Whoever starts a session generates its id and passes it
  on that command's line, so the starter knows the id before the process
  runs and nothing is read back.
- **A client starts it** when none is running. That hub listens on its local
  socket only and exits once no client has been connected for
  `hub.idle_exit_ms` (`docs/configuration.md`). `fiber stop` stops
  it, after every session and keeper ("Commands and flags"). SIGTERM to the
  hub's process stops the hub alone ("Shutdown"). A second on-demand
  `fiber hub serve` for the same home exits successfully while the first
  holds the run lock; it leaves the owner's socket and sessions alone.
- **At start it raises its open-file soft limit to the hard limit** (capped at
  `kern.maxfilesperproc` on macOS), so sessions and tool commands inherit more
  than a login service's 256.
- **`fiber hub install` registers it as a login service** (launchd on macOS,
  systemd on Linux) that never exits for being idle. If a client-started hub
  holds the run lock, the installed hub waits for it to exit before binding.
  With `--port`, it also listens on that port of `127.0.0.1`, and on no other
  address. `fiber update` restarts it through the service manager (`docs/releasing.md`).
  Each `launchctl` or `systemctl` command that install, uninstall and
  restart run is given 10 s; past that its process group is killed and the
  command fails, naming the manager program.
  The service is named after Fiber home's path, at
  `~/Library/LaunchAgents/<name>.plist` on macOS and
  `~/.config/systemd/user/<name>.service` on Linux, so each Fiber home has
  its own.
  On Linux, install checks linger with `loginctl show-user $USER -p Linger`.
  When linger is off, it still installs and warns that the hub and its sessions
  stop when this user's last login session ends. Run `loginctl enable-linger`
  to keep them running. Fiber does not enable linger because that changes a
  system setting outside Fiber.
- **The hub runs as the account that owns Fiber home** and is trusted as a
  session is. On its local socket, being that account is the authentication.
  Every connection to its port presents a device token, because any process
  on the machine can reach `127.0.0.1`, a proxy included.
- **Fiber does no TLS and ships no relay service.** The person wraps the port
  the way they choose: `tailscale serve`, which gives it an HTTPS name on the
  tailnet; a reverse proxy; or `ssh -L`.
- **A remote client has exactly the terminal's powers.** It receives the same
  event stream and sends the same driver commands.
- **Hubs never talk to each other.** A client may hold connections to several
  hubs ("Several hubs").

The port accepts 32 remote connections at once, including clients that have not
authenticated. The 33rd receives `hub_hello`, a `command_rejected` with code
`busy`, and a websocket close with code 1008 (`busy`). Each connection may have
at most 4,096 unanswered commands; when another command would exceed that
limit, the hub refuses it with `busy`, closes the connection (websockets use
code 1008, `busy`), and logs `client_rate_limited`. This bounds queued work
while allowing self-clocked commands to continue regardless of hub speed. A
command starts counting when the hub reads it and stops once its answer has been
written to the client: an acknowledgement, a rejection, a relayed answer from
the session, or `indeterminate`. An accepted `subscribe` or `feed` is the
exception: it keeps one slot as that subscription until it is replaced, so a
later accepted `subscribe` for the same session, or a later accepted `feed` on
the connection, replaces it and the pair counts once. A `stream_closed` written
for the session also releases a `subscribe` slot.

Settled by
[Remote access: what the hub speaks](https://github.com/aakshintala/fiber/issues/86).

### What the hub speaks

The hub speaks the same lines as a session's socket: one JSON object per line,
with the event envelope of `docs/events.md` and the command line of "Driver
commands". Locally the lines travel over `run/hub` (`docs/state.md`). On the
port each line is one websocket text message, and a client holds one
websocket for everything it does.

- **The hub speaks first.** Every connection opens with a `hub_hello` line
  carrying the hub's `schema_version`, its Fiber version and, when the build
  knows it, its commit (`docs/events.md`, "The envelope"). A client that cannot
  read that version says which one the hub runs and disconnects, as it does
  for a session ("Processes"). The terminal also compares the hub's Fiber
  version and commit with its own: when the versions differ, or both carry a
  commit and the commits differ, it shows one notice per connection naming
  both, each as `fiber --version` writes it, and saying how to stop the hub:
  `fiber stop` restarts it on the next launch for a hub on this machine, and
  `fiber stop --hub <name>` stops a listed hub (`docs/tui.md`, "Notices"). It stays connected when it can read the hub's
  `schema_version`.
- **A command with a `session_id` is for that session, except `fork`, which is
  for the hub.** The hub passes other commands to the session's socket and
  passes back what the session sends, starting the session first when it has
  exited, as "Lifecycle" describes. A `fork` names its source session in
  `session_id` and is handled by the hub. A session never knows whether a line
  came over a websocket. Events already name their session, so one connection
  carries several sessions' streams.
- **Commands keep their order.** The hub passes one connection's commands to
  a session in the order it read them, including commands it re-routes to a
  resumed session after a `closing` answer, and the session's
  acknowledgements come back in that order. A command the session answers
  when it ends, such as `shell`, is acknowledged then, so the order holds
  for acknowledgements as the session sends them. The re-route rests on a
  guarantee on the session's side: every line a session reads gets exactly
  one answer on its connection before the session shuts it. The answer is
  the command's own, or `indeterminate` when the close grace cut it. The two
  tables below name every state a relayed command and its session pass
  through, every allowed move, and what the client receives on each; the
  rest of this section states what those moves imply. The close waits up to
  2 seconds for the commands it is running; one still running then is
  answered `indeterminate` and never replayed, and a client that stops
  reading is cut. The session stops waiting for a command still running at
  the grace, which ends when the process exits, and writes one `timeout`
  line to its diagnostic log (`docs/state.md`, "What each part holds") for
  each connection it stopped waiting for. The hub's relay threads read
  continuously, so the hub never meets that grace.

**A relayed command passes through these states.** `Read`: the hub read it
from the client connection. `Writing`: a live write in flight from `Read`,
`Queued`, or an already-rerouted command staying `Rerouted`. `Written`: the
whole line reached the session socket, and the hub waits for its answer. `Partial`: the write failed after the session may have
read a byte. `Queued`: held unsent on a retiring relay, never read by a session.
`Rerouted`: handed to the resumed session, the one permitted re-route. Two
terminal states end it: `Answered` sends exactly one line, and `Dropped` sends none.

| State before | Event | State after | What the client receives |
|---|---|---|---|
| — | the hub reads a command with a `session_id` | Read | nothing yet |
| Read or Writing | the session's relay is live and takes the whole line | Written | nothing yet |
| Read | the relay is retiring and its thread is alive | Queued | nothing yet |
| Read | no relay is published and the session connects or resumes | Written | nothing yet |
| Read or Queued | no relay is published and the open is refused | Answered | one `command_rejected` with the refusal's code |
| Read or Writing | the write fails before the session could read a byte | Queued | nothing yet; delivered once to the resumed session |
| Read, Queued or Writing | the write fails after the session may have read a byte; a whole JSON body without its line feed counts | Partial | one `command_rejected indeterminate`; never delivered again, unless an acknowledgement consumed `Writing` first, which is forwarded instead and the late write result changes nothing |
| Written after `close`, while the session still reads | the session ends | Rerouted | nothing yet; the resumed session ends it with one `closing` |
| Written after the session stopped reading | the clean exit | Rerouted | delivered once to the resumed session, in read order |
| Written or Writing | the session answers accepted, rejected, or `closing` while still closing | Answered | the acknowledgement; a `closing` answer here is never stranded, never `indeterminate` |
| Read or Queued | the session's relay is live and starts the write | Writing | nothing yet |
| Read, Queued or Writing | the session answers `closing` after the exited window: the hub confirms delivery | Written | nothing yet; the existing `Written -> Rerouted` claim below then hands the command once to the resumed session, suppressing the old answer |
| Written | the session answers `closing` after the exited window | Rerouted | nothing yet; delivered once to the resumed session |
| Written | the session answers `indeterminate` | Answered | the `indeterminate` rejection; never replayed |
| Written, in the exit window | the session shuts its connection | Answered | exactly one answer before shutdown: its own, or `indeterminate` when the close grace cut it |
| Written | the session exits cleanly without answering | Rerouted | nothing yet; delivered once to the resumed session, in read order; already rerouted once, then one `command_rejected closing` |
| Written | the session crashes without answering | Answered | one `command_rejected indeterminate`; never delivered again |
| Written | the session is rewound or moved without answering | Dropped | nothing; the transition already answered it |
| Written | the relay's thread never starts, or its admission is refused, after the write | Answered | one `command_rejected` with the refusal's code; never written again |
| Written, Queued, Partial or Rerouted | the client disconnects | Dropped | nothing |
| Queued | the retiring relay passes it on: after the handover ahead is answered when exiting, at its end when dead | Written on the next relay | nothing yet |
| Queued | the relay ends with no entry left | Dropped | nothing |
| Partial | the relay ends, however the session ended | Answered | one `command_rejected indeterminate`; never delivered again |
| Rerouted | the resumed session answers | Answered | the acknowledgement |
| Rerouted | the resumed session also ends without answering, or answers `closing` | Answered | one `command_rejected closing` |

**A session behind a relayed command passes through these states.**
`Running`: its socket accepts connections. `Closing`: it stops reading and
answers each command it read exactly once. `Exited`: its log ends in
`fiber_exited`. `Resumed`: a new process runs the session. `Moved` and
`Rewound`: its log ends in `moved` or `rewound` and names the next session.
`Crashed`: its log ends in none of the three and its socket refuses.

| State before | Event | State after | What the client receives |
|---|---|---|---|
| Running | the hub writes a command and the session reads it | Running | the session's answer, in command order |
| Running | `close` without `now` | Closing | the turn in flight finishes; every command read gets exactly one answer |
| Closing | the session ends a command it read without answering | Exited | one `closing` for it |
| Running | the session shuts one relayed connection while running on | Running | `stream_closed` after every line the session sent; each command it left unanswered gets one `indeterminate`; the kept subscription is dropped, so the next command is `not_subscribed` |
| Running or Closing | the process dies with none of `fiber_exited`, `rewound` or `moved` ending the log | Crashed | each sent, unanswered command gets one `indeterminate` and is never delivered again; queued commands pass on |
| Closing | the log ends in `fiber_exited` | Exited | each sent, unanswered command goes once to the resumed session, in read order |
| Exited | the hub resumes the session | Resumed | the resumed session's answer, or one `closing` when it ends without answering |
| Running | an accepted `rewind` or `change_workspace` names the next session | Moved or Rewound | nothing for the commands left behind; the transition's own acknowledgement answered them. A child that fails to start at move time is retried once when the old process exits: the relay-end follow and the feed callback share one claim, so together they make at most one attempt, even when that attempt fails |
| Moved or Rewound | the recorded child runs | Resumed | the child runs in place of the old; the old process releases its lock before the workspace is deleted |
| Running or Closing | SIGTERM arrives while an MCP server starts | Crashed, then shutdown | the hub reaches the shutdown terminal state with no session log left behind |
| Running or Closing | the hub shuts down | shutdown | a command in the finish window is answered before the session exits, or never sent after teardown |
| — | the connection ends before `hub_hello` | — | the client reconnects; no command completes |
- **A session that closes a relayed connection ends that subscription.** When
  a running session closes the connection the hub relays for a client, the hub
  sends that client `stream_closed` (`docs/events.md`) after every line the
  session sent on it, then rejects each command it sent that the session left
  unanswered `indeterminate`, and keeps no subscription for that session: the client's
  next command for it is rejected `not_subscribed` until it subscribes again.
  The connection's other sessions are untouched. The hub reads end of file on
  a relayed connection as the session closing it while running only when the
  relay never saw the session exiting, the session's log ends in neither
  `fiber_exited`, `rewound` nor `moved`, and `run/<session_id>` still accepts a
  connection. A clean exit removes the socket before it shuts its
  connections, and a crash leaves a socket that refuses, so either one is an
  exit and sends no `stream_closed`. A session that crashes and is resumed by
  another client before the hub checks its socket can give the client
  `stream_closed` for the session that ended; the client subscribes again and
  no line repeats. When a delegate exits before its fold reaches `last_seq`,
  the hub sends the rest of the fold from the run's log. An unreadable log, a
  gap before `last_seq`, or a log that ends before `last_seq` sends the readable
  prefix, then `stream_closed`.
- **A command without one is for the hub.** These are the hub's commands,
  along with `fork`, which names its source session in `session_id`:

| Hub command | `args` | What it does |
|---|---|---|
| `authenticate` | `token` (string) | On the port, the first command: presents a device token ("Remote clients"). |
| `pair` | `code` (string) | On the port, instead of `authenticate`: exchanges a pairing code for a device token, returned in the acknowledgement. |
| `feed` | none | Subscribes the connection to the feed: the latest `session_status` of every running or waiting top-level session, and every change after it, then a `session_left` line (`docs/events.md`) when one ends, and a `session_deleted` or `session_archived` line when one is deleted or archived. Crashed sessions not yet dismissed come first: each one's last `session_status`, then its `session_left`. When 1,024 feed lines are queued for a connection that has not read them, the hub closes the connection; the client reconnects and sends `feed` again, which resyncs it. |
| `dismiss` | `session` (string) | Drops a crashed session from the feed, for every client; its log stays, and it can still be resumed from `recent`. Rejected `stale_request` unless the session is crashed. |
| `recent` | `before` (string, optional), `project` (string, optional), `archived` (boolean, optional) | Answers with a page of exited sessions from `recent.jsonl`, newest first, skipping delegates, whose row's `status` carries `parent` (`docs/state.md`), and archived sessions, or with `archived` true only archived ones ("Archiving"), and `total`, the number of rows the pages list for `project` (every project when absent), whatever `before` and the page hold. `project` is the project's key, the name of its `projects/<key>/` directory. Asked with none of `before`, `project` or `archived` true, the answer also carries `archived_projects`, the keys of the projects with archived sessions, so a client learns of a project that has no other row. Asked with `project`, the answer also carries `first_started`, the earliest `started` among the project's rows, archived or not and whatever the page holds, absent when no row has a status, so a client orders projects without loading every page. The hub answers one connection's `recent` commands in order, apart from its other commands, so a later command does not wait behind them. |
| `sessions` | `project` (string, optional), `active` (boolean, optional), `archived` (boolean, optional) | Answers once with the latest `session_status` of every running top-level session and the `recent.jsonl` row of every exited one, newest first, delegates skipped, each session once. With `active` true, each entry carries `active`: the `ts` of the session log's last line, its opening `ts` when the last line has none, or `null` when neither can be read. Without it, no session log is opened. `project` keeps only that project's sessions, as for `recent`, and `archived` (boolean, optional) chooses archived sessions as it does there. A hub that has just started answers once it has read `run/` and each session it found there has sent its `session_status` or closed; a session that stays silent holds it for at most one rescan past the read. A session started since the hub last read `run/` can be missing, as it is from the feed. |
| `start` | `workspace` (string), `model` (string, optional), `overrides` (array of strings, optional), `worktree` (boolean, optional), `continues` (string, optional), `content` (optional), `supervised` (boolean, optional) | Starts a session in the workspace, any absolute path, and answers with its `session_id`. With `supervised` true, the session is driven by a program, a supervisor outside Fiber, and `session_started` records it: it follows the delegate rules (`docs/permissions.md`, "Supervised sessions") and stays top-level, in the feed. Each of `overrides` is a `key=value` passed to the session as `-c` ("Commands and flags"). With `worktree` true, the session runs in a new worktree of the workspace ("Isolation"). With `continues` naming a session id, the session runs in that session's worktree instead of a new one, and the workspace must be that worktree's path ("Isolation"). An unknown session, a missing log, or a removed worktree refuses `session_not_found`; `continues` with `worktree` true, a named session with no worktree, and a workspace that is not the worktree refuse `invalid_arguments`. With `content`, the hub sends it as the session's first prompt after answering: once the session has accepted a `full` `subscribe` for the new session from the connection that sent `start`, at once when that connection closes first, or 1 second after the answer when neither has happened. A client that subscribes `full` when it reads the answer is connected when the session takes the prompt, so it can answer the repository's offer (`docs/extensions.md`, "Code a repository ships"); for a connection that never subscribes `full`, such as a script's, the session takes the prompt after the bound, and it decides with nobody to answer unless another `full` client is connected by then. A `content` that does not fit `prompt`'s `args` is rejected `invalid_arguments` before any session starts. A rejection of the first prompt after the answer is logged, not answered: the hub writes the session id, the `start` command id and the code to `logs/hub.log`, and no client is told. |
| `fork` | `workspace` (absolute string); `session_id` names the source | Starts a new session in the selected workspace, continuing the source session's history, and answers with the child's `session_id`. The source stays unchanged. |
| `archive` | `session` (string) | Archives an exited session ("Archiving"). Refused `session_held` while another process holds the session's lock. An archived session is accepted, and its log is not written again; when its newest `recent.jsonl` row lacks `archived`, as after an archive that failed partway, that row is appended again with `archived` true. Every archived session is told to every feed subscriber as `session_archived`, carrying its `session_id` and `project` (`docs/events.md`, "The envelope"). A retry that writes nothing still tells every feed subscriber. |
| `import` | `source` (string, optional), `claude-code` or `codex`; absent means both sources | Runs the same one-time import `fiber import` runs (`docs/configuration.md`, "Importing"), and reports the same imported and left-behind lists. |
| `delete` | `session` (string), `cascade` (boolean, optional), `expect` (array of strings, optional), `dry_run` (boolean, optional) | Deletes an exited session ("Deleting and pruning"). With `cascade`, `expect` is the sessions the person confirmed; the delete is rejected `stale_request` when the sessions it would remove differ. With `dry_run`, it answers `sessions`, the ids it would remove, `held`, those of them that another process holds right now, and `names`, an object from id to name or first prompt for those that have one (omitted when none does), and deletes nothing. A real delete refused `session_held` also carries `held`, the busy ids in check order. On a rejection, this field appears only on that delete refusal. Its `message` stays ``Session `<id>` is held by another process.``, with `<id>` replaced by the first held id. If a later lock probe fails, the refusal is `io_failed` and nothing is deleted. Every removed session is told to every feed subscriber as `session_deleted`, carrying its `session_id` and `project` (`docs/events.md`, "The envelope"). With `cascade`, the lines arrive in removal order, each dependent before the session it continues. |
| `prune` | `older_than` (string, optional), `cascade` (boolean, optional), `force` (boolean, optional), `dry_run` (boolean, optional), `expect` (object, optional) | Prunes the hub's own machine across every project ("Deleting and pruning"). A `prune` dry run answers `lines`, the lines prune would print, `would_free`, the space it would free, and `items`, the sessions (`{id, cascade}`), worktree paths, pinned content hashes and diagnostic paths it would remove; a confirmed run answers `freed`, the space freed, `total`, and `failures`, one entry per item that failed after execution began. The client sends the dry run's `items` back as `expect`, and the hub rejects the prune `stale_request` when what it would remove differs, deleting nothing. |
| `prompt_history` | `project` (string), `before` (integer, optional) | Answers with a page of the project's prompt history, newest first (`docs/state.md`). `project` is the project's key, as for `recent`. |
| `read_file` | `session` (string), `path` (string, relative to the session directory, as the log names the file, such as `artifacts/i_3f2a.png`) | Answers with one file from the session's `artifacts/` ("A session's files"). |
| `directories` | `path` (string, absolute, or starting with `~/` for the hub's home) | Answers with the names of the subdirectories `path` holds, sorted, one level only, and the absolute path it listed, `~/` expanded, so a client can start a session in a path it typed from `~/`. A path that is not a readable directory answers an empty list; a relative path is rejected `invalid_arguments`. The terminal's workspace picker completes a typed path with it (`docs/tui.md`, "Home"). |
| `search_files` | `workspace` (absolute string), `text` (string), `fresh` (boolean, optional) | Searches the hub's files, answering `rows` (at most 50 strings) or `error` (string), as the file panel does. |
| `device_login` | `name` (string) | Runs the provider's device-code login on the hub, answering `url` and `code` (strings). |
| `device_login_result` | none | Answers with `path` (string, relative to the hub's Fiber home) once that connection's login has stored its credential, or rejects with its failure. |
| `device_login_cancel` | none | Cancels that connection's login and answers once nothing more can be stored. No result. |
| `configure` | `operation` (string), plus that operation's arguments below | Reads or writes configuration on the hub's machine. Sent without `session_id`. |
| `read_config` | `workspace` (absolute string), `path` (string) | Reads a configuration view's file as UTF-8 `text` with a content `version`. A missing file answers empty text and version `missing`. |
| `write_config` | `workspace` (absolute string), `path`, `text`, `version` (strings) | Writes the text only while the file still has that version; otherwise rejects `stale_request` without writing. Parses no text. |
| `read_workspace_file` | `workspace` (absolute string), `path` (string) | Reads one workspace file as UTF-8 `text` with a content `version`. A missing file answers empty text and version `missing`. |
| `write_workspace_file` | `workspace` (absolute string), `path`, `text`, `version` (strings) | Writes the text only while the file still has that version; otherwise rejects `stale_request` without writing. Parses no text. |
| `status` | none | Answers with `running`, `fiber_version`, `clients` and `variables`, once the hub's first login-shell capture has ended (`docs/events.md`, "`command_accepted`"). |
| `refresh` | none | Rebuilds the hub's environment, as `fiber hub refresh` does. |
| `stop` | `sessions` (boolean, optional) | Ends the hub as SIGTERM does. With `sessions` true, first shuts down every running session and keeper the hub finds in `run/`, each session through its own shutdown (`close` with `now`) and each keeper by its stop (`docs/tools.md`, "The keeper"), bounded. It then sends each connection everything a stopped session sent, its `fiber_exited` included, before it closes the connection and exits, waiting at most 2 seconds for a client that has stopped reading. Any authenticated connection may send it. |
| `stop_keepers` | `keepers` (array of session ids, nonempty) | Stops each named keeper through its stop, bounded, and answers how many confirmed, without closing any session and without exiting the hub. An unknown key, a wrong type, an explicit null, or an empty array is refused `invalid_arguments`. A keeper that answers the probe is left running and reported; one whose socket is gone is skipped. |
| `placeholder_env` | `names` (array of strings) | Answers with the hub's captured values for the named placeholders, absent names omitted, so the list and the session agree (`docs/model-routing.md`, "Model discovery"). |
| `pairing_code` | `device` (string) | Answers with a new pairing code for that device, as `fiber hub pair` prints. |
| `devices` | none | Answers with the paired devices. |
| `revoke` | `device` (string) | Revokes the device's token, which may be the asking client's own, and closes its live connections. |

Each is answered with one `command_accepted` or `command_rejected`, as a
session's commands are. A client offers the workspaces of recent sessions
first when it asks where to start one, and lists directories with
`directories`.

For terminal-created sessions, the Home screen's Auto or Yolo choice is sent
explicitly in `start.overrides` as `reviewer.enabled=true` or `false`. A `fork`
uses the source session's recorded reviewer mode.

`search_files` runs both file-panel modes (`docs/tui.md`, "Keys") on
the hub's machine. `~/` starts at the hub's home; `../` starts at `workspace`.
The connection's search worker lists git's tracked files on its first
workspace query and reuses that listing. `fresh: true` or a different
workspace replaces it. The listing ends when the connection closes or a
query replaces it. A client sends `fresh: true` when it opens a new panel.
A newer query cancels the older walk and answers it `stale_request`, even
when several queued queries were skipped. A skipped query still applies
its `fresh` and workspace change. Other hub commands do not wait behind a
walk. A base that cannot be read or a failed git listing answers `error`,
not a rejection.

A connection holds at most one device login. A new `device_login` cancels
the previous one first, and disconnecting cancels it too. Each command gets
one answer: `device_login` when the provider shows the URL and code,
`device_login_result` when it ends, and `device_login_cancel` after cancel
returns. An already ended login answers its result at once. A result or
cancel with no login, or a second waiting result command, is rejected
`stale_request`. Failure before a code is shown rejects `device_login`;
a provider that opens a browser instead is rejected `authentication_failed`,
saying it has no device-code form. Unknown arguments, wrong types and
explicit `null` on these commands or `search_files` are `invalid_arguments`.
A search worker or login thread that cannot start rejects its command
`io_failed`; a later search can try again.

The `configure` operations below use the hub's Fiber home and the project of
`workspace` on that machine. Every `workspace` is absolute. Arguments are
required unless marked optional; unknown keys, wrong types and explicit
`null` are rejected `invalid_arguments`.

| Operation | Arguments besides `operation` | Result |
|---|---|---|
| `settings` | `workspace` (string); optional `overrides` (array of strings) | `rows`, the setting rows described below; client-owned `keys`, `tui`, `hub.default` and `hubs.*` rows are omitted. `overrides` are the run's `-c` arguments as `key=value`, in the order given: the last for a key wins and its row reads `-c` with no `file`. Omitting it means none; an explicit `null`, a non-array or a non-string member is `invalid_arguments` |
| `search_backends` | `workspace` (string) | `backends`, the installed search backend names for the workspace, sorted; `Default` is not included |
| `set` | `workspace`, `layer`, `key`, `text` (strings) | `file` (string) and `warnings` (array of strings); `layer` is `global`, `project` or `repository`; a client-owned key is rejected `invalid_arguments` without writing |
| `reset` | `workspace`, `layer`, `key`, `expected` (strings) | `file` (string) and `warnings` (array of strings); removes `key` from that layer's file so the value below applies, only when the file still holds `expected`, JSON text, compared under the file's lock. A layer that sets nothing succeeds without writing; a changed value is `stale_request` and nothing is written; `expected` that is not JSON, a key the layer may not hold and a client-owned key are `invalid_arguments` or the check's own refusal, without writing |
| `global_file` | none | `file` (string), the hub's global configuration file |
| `rules` | `workspace` (string) | `global` and `project`, each with `file` and either `rows` or `error`; a row holds `line` (integer), `text` (string) and `rule` (the standing rule object from `docs/configuration.md`) |
| `revoke` | `workspace`, `scope`, `text` (strings), `line` (integer) | `revoked`, either `removed` or `stale`; `scope` is `global` or `project` |
| `login_targets` | none | `targets`, objects with `name` and `kind` (`key`, `browser` or `secret`) |
| `store_key` | `name`, `key` (strings), `label` (string, optional) | `path` (string, relative to Fiber home) and `replaced` (boolean), as `fiber login` stores it; the key is never returned or logged |
| `reviewer_models` | `name` (string), `label` (string, optional) | `models` (array of strings), optional `selected` (string), and `notices` (array of strings), from the hub's installed provider; an absent label uses the configured credential |
| `models` | `workspace` (string), `refresh` (string, optional: `cached`, `stale` or `every`; default `cached`) | `models`, `notices`, `lists`, `installable` and `left_out`, the hub's installed models as the terminal's picker lists them: a `models` element holds `reference`, `provider`, `id`, optional `name`, `levels`, optional `default_level` and `configured`, `roles`, `is_new` (boolean, true while the model carries the new-model mark), and optional `price` (`micros_per_mtok`, `input`, `output`, `tiers`); a `lists` element holds `provider`, optional `updated_ms` and `stale`; a `notices` element holds `code`, `message` and optional `extension`, naming the extension the notice concerns, absent when it groups items from more than one extension; `installable` (array of strings) names each first-party provider no installed extension declares, sorted; a `left_out` element holds `provider`, `extension`, `file`, `setting`, `login` and `models` for one provider and setting whose placeholder has no value, in provider then setting order, where `file` is the declaring extension's global configuration file, relative to Fiber home; a `left_out` model holds `id` and optional `name`; `cached` starts no extension, `stale` and `every` refresh the lists first (with and without the age check) |
| `install_provider` | `workspace`, `provider` (strings) | `installed` and `summary` (arrays of strings) and `login` (array of objects): the first-party package serving `provider` installed as `fiber extension install` installs it, without asking; `installed` names each extension put in place, `summary` holds the lines "What an install shows" gives (`docs/extensions.md`), and `login` holds an object per provider it registered whose key is missing (`provider`) or could not be read (`provider` and `error`, string), for `fiber login <name>`; the configuration of `workspace` must load, or nothing is fetched; a provider no first-party package serves is rejected `invalid_arguments`, and a failed install installs nothing and is rejected with its code |
| `blocking_hooks` | `workspace` (absolute string), `overrides` (array of strings, optional; absent means empty) | `names` (array of strings): sorted blocking hook names from the merged, repository-filtered configuration with the exact ordered overrides; empty when the hooks package is installed, even disabled or unloadable, or the filtered gate has no named blockers; configuration and listing errors retain their code and message |
| `install_hooks` | none | empty result (`{}`): installs `hooks` globally into the hub's home as unflagged `fiber extension install hooks`, without asking; a failed plan or commit installs nothing and retains its original error code and message |
| `set_reviewer` | `name`, `id` (strings) | no result |
| `gaps` | `name` (string) | `gaps` (array of objects): one presence gap per entry, each with `name` (string) and `env` (string or null, the declared environment variable); the hub's installed provider answers (`docs/model-routing.md`, "A per-account host") |
| `save_host` | `name`, `key`, `value` (strings) | optional `masked` (string): the project settings file hiding the saved value, when a project-layer empty masks it; saves globally (`docs/configuration.md`, "Extension settings") |
| `reviewer_notes` | `workspace` (string) | `global` and `project`, each with `file`, `text` and `version` (strings), the layer's own `reviewer.context`, empty when unset; `version` is the string `absent` when the file does not exist |
| `save_reviewer_notes` | `workspace` (string), `global` and `project` (each optional: `version` and `text`, strings, plus optional `read_only`, an object mapping `"<command> [<subcommand>]"` to its flags array) | `saved` (`written` or `stale`); on `written`, `files` (array: `file`, `saved` (boolean), `error` (error, optional), one per sent layer, global first); `stale` writes nothing; each file is written as `docs/state.md` "Concurrent access" says, and a sync failure after its rename is saved with an error; a refused entry reports the existing `config_invalid` code naming the entry, while a misshapen layer stays `invalid_arguments` |
| `tool_switches` | `workspace` (string) | `groups`, objects with `group`, `project` and `everywhere`; `group` is one of `{"mcp":"name"}` or `{"extension":"name"}`; each layer holds `disabled` (array of strings) and optional `enabled` (array of strings) |
| `switch_tool` | `workspace`, `tool`, `scope` (strings), `group` (object as above), `on` (boolean) | no result; `scope` is `project` or `everywhere` |
| `skills_disabled` | `workspace` (string) | `project` and `everywhere` (arrays of strings) |
| `switch_skill` | `workspace`, `name`, `scope` (strings), `on` (boolean) | no result; `scope` is `project` or `everywhere` |
| `skill_text` | `path` (string) | `text` (string), as the local skill view reads it |

A setting row holds `key`, `layer` and `shown` (strings), and `file` (string)
when that layer has one. `shown` is `unset`, `value`, `redacted` or `union`.
`value` and `redacted` carry `value` (string); `union` carries `names`
(`[name, layer]` pairs) and `own` (`[layer, json]` pairs).
`scope` is `any` (with `repo`, a boolean), `global_only`, `repo_only` or
`person_files`. Values are JSON text, not decoded values.

A row also holds `label` and `description` (strings, from the schema), `tab`
when the schema gives the key one (`appearance`, `notifications`, `models`,
`permissions`, `sessions` or `advanced`), and `control`, an object whose
`kind` is `boolean`, `number`, `text`, `fixed`, `model`, `theme`,
`string_list`, `repository_extensions` or `json`. Only `fixed` carries
`choices`, an array of strings in the schema's order; no other kind has the
field. An unknown `tab` or `kind`, a missing field or a malformed `choices`
fails the whole reply, never a subset of its rows. The control is derived
from the type `fiber config set` checks, so the view holds no type table of
its own.

`keys` and every `tui.*` key belong to the terminal that draws, including
`/keys`, `/settings` rows for those keys and the theme picker. They stay in
the client's Fiber home. The hub serves neither `save_keys`, themes nor
`LoginShow`, which draws a login URL and code on the client.

`read_config` and `write_config` are the Ctrl+G commands, not arbitrary file
access. Their `path` must lexically equal the global, project or repository
`config.json`, the global or project `rules`, or be an absolute path named
`SKILL.md`. Both refuse text over 64 KiB with `too_large`, without cutting
it. Non-UTF-8 files fail `io_failed`, naming the path. Versions are 16-digit
lowercase hexadecimal content hashes, or `missing`. For configuration and
rules, the write holds `<path>.lock` across reading, comparing and writing;
skill files leave no lock file. A stale write says the path changed since
it was read. A matching write stores even invalid configuration or rules:
the client rereads the view to show its error. `read_file` remains limited
to session artifacts.

`read_workspace_file` and `write_workspace_file` read and write one file under `workspace`, an absolute path the client names. The Changed files view sends its session's workspace. `path` must resolve, symbolic links included, inside `workspace`, otherwise `invalid_arguments`. A non-regular file or a relative `workspace` is rejected `invalid_arguments`. Both refuse text over 10 MiB with `too_large`, without cutting it. Non-UTF-8 files fail `io_failed`, naming the path. Versions are 16-digit lowercase hexadecimal content hashes, or `missing`. The write lands only while the file still has the read version, else `stale_request` with nothing written; a write at `missing` creates the file. No lock file is left in the workspace, so racing matching-version writes last-writer-wins.

### Remote clients

- **Pairing gives each client its own device token.** `fiber hub pair
  <device>`, run on the hub's machine, prints a short code, and in a terminal
  a QR code that carries the pairing code, plus the address given with
  `--address`; a paired client asks for one with `pairing_code`. A client sends
  the code with `pair` within 10 minutes and receives a device token named
  after the device. The code then stops working. A wrong, used or old code is
  rejected `pairing_failed`. After a successful `pair` the connection stays open,
  authenticated as that device.
  A device name is 1 to 64 ASCII letters, digits, dots, hyphens or underscores,
  does not start with a dot, and is not `local` in any capitalization.
  A name already paired is refused until revoked, and a second code for a name
  replaces the first.
  A listener allows 60 failed `pair` attempts in any sliding 60-second window.
  Once 60 failures are in that window, the listener refuses another attempt
  as `pairing_failed` and closes the connection. A throttled attempt and an expired
  code get the same answer and close as a wrong code. The hub allows at most 32
  pending pairing codes. A request to mint another code is refused
  `invalid_arguments` with `Too many pending pairing codes: use or revoke one first.`
- **A device token is presented, never placed in a URL.** A remote
  connection's first command is `authenticate` or `pair`. Anything else, or
  a token the hub does not hold, is answered `unauthenticated` and the
  connection is closed. A URL ends up in logs and history; a first message
  does not.
- **The hub keeps only a hash of each token,** in `hub/devices/<device>`
  (`docs/state.md`), so a copy of Fiber home holds no usable token.
  `fiber hub token revoke <device>` deletes the records holding its token and
  closes every live connection that presented that token.
  Revoking a device removes every record holding its token, including hand-made copies.
  Revoking a name not paired is refused `not_found`.
  Revoking a device voids the codes it minted.
  A failed directory sync after the unlink or rename, the commit point, is a
  warning in the log and the change stands.
  A record whose name the pairing rule would refuse still authenticates;
  remove it by deleting its file.
- **A browser is held to an origin list.** A websocket opened by a web page
  carries the page's origin, and the hub accepts it only when the origin is in
  `hub.allowed_origins` (`docs/configuration.md`). Without the list, any page
  the person visits could reach a hub on their tailnet. A connection with no
  origin, from a program rather than a page, is not affected.
- **A forwarded local socket needs no token.** A person who reaches the hub's
  machine over SSH can forward `run/hub` to their own machine
  (`ssh -L /tmp/fiber-hub.sock:/home/me/.fiber/run/hub host`) and add it as a
  `unix:` address. Only their account can open either end, so being that
  account stays the authentication.
- **A session-owned process gets no pairing code on the local socket.** The
  hub refuses `pairing_code` with `from_session` when the kernel walk places
  the connection inside a session (`docs/permissions.md`, "Sessions on the
  sockets"). Websocket and port behavior is unchanged: a paired client
  holding a device token reaches `pairing_code` as before.
- **Any paired client manages devices, and every change is announced.**
  `pairing_code`, `devices` and `revoke` are answered on the port as on the
  local socket. Limiting them to the hub's machine would stop no one holding a
  token, since a device token is already a shell on the hub's account and a
  session's shell reaches the local socket; only a shell call that
  successfully runs confined cannot reach Fiber's local socket
  (`docs/sandbox.md`). The sandbox denies all sockets on Linux and on
  macOS. An unavailable-sandbox fallback retains today's socket access. It
  would only
  stop a person whose one device is a phone from adding a second. Detection is the control
  instead. Each pairing and each revocation is written to the hub's
  diagnostic log (`docs/state.md`, "What each part holds") and sent to every
  connected client as a `device_changed` line (`docs/events.md`, "The
  envelope"), so a device paired by someone else is seen.
- **The first device is paired on the hub's machine.** Where the hub is
  deployed, `fiber hub pair` mints the first code: by hand, or from a deploy
  script or a cloud console. The same local door is the way back in after a
  stolen token revokes a person's devices. On Linux, systemd linger must be on
  or the hub and its sessions stop when the user's last login session ends.
  Run `loginctl enable-linger` on the hub's machine; Fiber does not enable it.

After reconnecting, a client must subscribe again to each session. A `full`
subscription replays the session's durable log before live events. Ephemeral
text deltas are not stored, so a client that reconnects mid-response misses
earlier deltas and receives the completed reply when `text_completed` lines
are written.

A client that stops reading blocks its own output relay. The hub disconnects
it when backpressure fills instead of queueing output without bound. The
4,096-command limit is separate: it counts requests still waiting for answers
and the slots that accepted `subscribe` and `feed` commands keep, not replies
a client has not read. A slow reader fills the bounded output queue and is
disconnected, not refused as `busy`.

Unauthenticated clients count toward the port's 32-connection limit. The
33rd receives `hub_hello`, a `command_rejected` with code `busy`, then
websocket close code 1008 (`busy`). The first unauthenticated WebSocket text
message is limited to 65,536 payload bytes across fragments; a larger message
closes the connection with code 1009.

The hub's websocket close codes are 1000 when it ends a connection normally,
1001 when a signal stops the hub, 1002 for a protocol error, 1003 for a binary
message, 1007 for text that is not UTF-8, 1008 for `unauthenticated`,
`pairing_failed` or `busy` (the close reason says which), 1009 for a message over
the cap and 1011 for a failure inside the hub. A close the client sends is
answered with its own code.

### Several hubs

A client keeps its own list of hubs: a name and an address each, in
`hubs."<name>".address` (`docs/configuration.md`), with the device token in
`credentials/hubs/<name>` (`docs/state.md`). `fiber hub add` and
`fiber hub remove` change the list, `hub.default` names the one used without
`--hub`, and with no default a client uses the local hub, starting it when
none is running.

Hubs never talk to each other, and nothing is shared between them. A client
may hold a connection to several hubs at once. A session id is unique only
within its hub, so a client always keeps a session's id together with the hub
it came from. How a client shows several hubs is that client's design.

### A session's files

`read_file` reads one file under the session's `artifacts/`, such as an HTML
page or an image the agent wrote, so a client renders it over the connection
it already authenticated, and nothing is ever public. The answer carries the
file's bytes in base64 and its media type. The media type comes from the
file name's extension; one Fiber does not know is `application/octet-stream`.

- **`artifacts/` is the only root.** The path is resolved, symbolic links
  included, and must stay inside the session's `artifacts/`; otherwise the
  command is rejected `invalid_arguments`. A missing file is `not_found`, and
  a file over 10 MiB is `too_large`.
- **Rendering an agent's HTML safely is the client's job.** The page was
  written by the model, so its scripts deserve the model's trust, no more. A
  web client puts the bytes in a frame with `sandbox="allow-scripts"` and
  without `allow-same-origin`, so the page has an opaque origin and cannot
  read the client's token or storage, and gives it a content security policy
  that blocks network requests (`connect-src 'none'`, no external scripts or
  images). Scripts, such as a chart's, still run.

### Attention

The hub tells every authenticated client when a session needs the person. It
sends an `attention` line (`docs/events.md`, "The envelope") naming the
top-level session, with a `reason` of `waiting` or `finished` and, when it
waits, the one-line summary from `session_status`. It sends one when a
session's `session_status` turns to `waiting`, and when a turn ends and the
session turns `idle`, except in a supervised session, which sends no
`finished` line: its supervisor reads the turn's end from the event stream.

When 1,024 attention lines are queued for a connection that has not read
them, the hub closes the connection, as it does for the feed.

Attention covers the transitions the hub sees, so it is best effort. The hub
can miss one in four cases. A session drops `session_status` lines for a hub
that falls too far behind. The hub reads only the last 64 KiB of a session's
log when it first sees the session idle, so it misses a turn that ended
further back. A session that closes right after a turn ends may exit before
the hub sees it `idle`, and then no `finished` line is sent. It also skips a
turn whose end is stamped before the hub started, which can happen to a recent
turn when the wall clock is set back. The feed has the same exposure, and the session's next status change corrects both.

Delivering it to a device that is not connected, through Apple's or Google's
push service, Web Push, ntfy or anything else, happens outside the hub: a
client or an extension that holds a connection does it. The hub holds no push
credential.

### A session's environment

Every session the hub starts gets the same environment, built by the hub,
whichever client asked for the session, local or remote. The hub ignores the
environment it inherited: an installed hub inherits the service manager's
bare one, and a hub a terminal started inherits that terminal's.

- **The hub captures the person's login shell when it starts.** It runs
  `$SHELL` as an interactive login shell, from an environment holding only
  `HOME`, `USER` and `SHELL`, and takes the variables that shell ends with.
  `SHELL` is set even under launchd and systemd, so the hub finds the shell
  without being told. A `SHELL` that is unset, empty or not an absolute
  path is a failed capture. The result, with `FIBER_HOME` set to the hub's
  own home, is every session's environment, so the `PATH` the person's
  startup files build reaches every command, whether or not they `export` it.
- **The capture sees what a fresh login terminal sees.** zsh reads all its
  startup files. An interactive login bash reads the first of
  `~/.bash_profile`, `~/.bash_login` and `~/.profile`, and reads `~/.bashrc`
  only when that file sources it.
- **The capture has 10 seconds.** If the shell fails or runs out of time, the
  hub uses the environment it inherited instead, with `FIBER_HOME` set the
  same way. `fiber doctor` says so, and
  every session started from it says so when it starts.
- **A session's environment is fixed when the session starts.** The hub builds
  a baseline from its login-shell capture, then overlays the `start` request's
  `env` pairs. `FIBER_SESSION_ID` is set after those pairs, so it always names
  the session. A tool installed into a directory already on `PATH` is found
  without a rebuild. A changed `PATH` in a startup file reaches new sessions
  after `fiber hub refresh` rebuilds the hub's environment.
- **A resume uses a fresh baseline and restores the saved pairs.** The hub's
  environment at resume is the baseline; the original `session_started.env`
  pairs overlay it, then `FIBER_SESSION_ID` is set last.
- **A delegate gets its parent's environment**, and a session started by
  `fiber ask` gets its caller's.
- **Every command a session's tools run for it—shell calls, background and
  detached jobs, and monitors—gets `FIBER_SESSION_ID` set after the client
  pairs, replacing any inherited value.** A delegate's tools get the
  delegate's own id.
- **Fiber reads no per-directory environment**, such as direnv's `.envrc`.
  A tool that reads its own per-directory file, such as Bazel's `.bazelrc`,
  works unchanged, because a command runs in its working directory.
- **`start.env` applies only to model-shell command children.** Each item is a
  `NAME=value` string split at its first `=`; empty values are allowed. A
  missing `=`, empty name, NUL in a name or value, or duplicate name rejects
  the whole start with `invalid_arguments`. The refusal names a duplicate
  variable when relevant but never echoes a value or raw pair. The list affects
  foreground, background, detached and monitored shell commands, not the hub,
  provider requests, driver shell or MCP server processes.
- **The log records the client pairs in plain text.** `session_started.env`
  stores the exact ordered list for resume. Do not use it for secrets.
- **The log records the variables without their secrets.** `session_started`
  carries `variables`: the `PATH`, the names of the other variables, never
  their values, and whether the login-shell capture succeeded
  (`docs/events.md`). None of it enters the opening message, so it never
  touches the prompt cache.

## Isolation

Fiber accepts a workspace path, runs in it, and records it on
`session_started`. A session keeps that workspace for its whole life: moving
to another folder starts a new session that continues this one
(`change_workspace` above), and no command changes a running session's
workspace. Fiber creates a worktree when one is asked for: by a
delegate's `isolation: worktree` (`docs/delegates.md`), by the terminal's
"new worktree" switch (`docs/tui.md`, "Home"), or by `fiber ask --worktree`.
All three use the same rules (`docs/delegates.md`, "Worktrees"): a new branch
from the workspace's HEAD in a worktree under
`~/.fiber/projects/<key>/worktrees/<id>`, removed at the end when it holds
nothing uncommitted and no commits beyond its base, kept otherwise. A session that ends `rewound` keeps its worktree whatever it holds: the session that continues it runs there, records the same `worktree`, and never removes it either; `fiber sessions prune` removes it later. A session that ends `moved` keeps its worktree whatever it holds too: the session that continues it runs in the new workspace, and `fiber sessions prune` removes the old worktree later. The session a `start` `continues` names keeps its worktree the same way: the new session runs in that worktree, records the same `worktree`, and never removes it either. A resume whose worktree was removed makes it again at the same path and branch before `fiber_started`: on the branch at its tip when the branch survives, or as a new branch from the repository's current HEAD when it is gone too. It ends the worktree by the same rules. When the repository is gone, the resume is rejected the same way. A worktree's lock file, `~/.fiber/projects/<key>/worktrees/<id>.lock`, is held shared by every process that runs in a worktree it did not just create and by a delegate's parent from before it makes the worktree until the child's `session_started` proves it holds its own share. If startup fails before that event, the parent keeps its share through child exit. The file is held exclusively while a resume checks for the worktree and makes it again, and taken exclusively without waiting by an end-of-run removal, which keeps the worktree when another process holds it; the file stays whenever its worktree stays, and goes only when a whole removal succeeds, so a dirty, never-shared worktree keeps one too, and `fiber sessions prune` leaves lock files alone. Prune takes the same exclusive non-waiting hold before inspection and removal, skipping a worktree whose lock is held, even with `--force`. Outside a
git repository a delegate's `isolation: worktree` fails with
`invalid_arguments`, and `fiber ask --worktree` is a usage error. The session
records the worktree on `session_started` (`docs/events.md`). The `worktree`
module creates and removes worktrees, for delegates, sessions and
`fiber sessions prune` (`docs/architecture.md`). Fiber runs the `git` program; no
git library is linked in. `git worktree add` runs the repository's hooks, so
a `post-checkout` hook can set up the new tree. Every other git command the
`worktree` module runs, including those of `fiber sessions prune`, runs with
the repository's hooks off (`-c core.hooksPath=/dev/null`), so removing a
worktree can't hang on a hook. Every git command the `worktree` module runs, `git worktree add`
included, gets 120 seconds. Past that, Fiber kills the command's process group
and the step fails with the command named, so a stuck hook or `git` fails one
delegate start, session end or prune instead of holding it. A removal cut
short leaves its worktree and lock file for `fiber sessions prune` to finish. Every git `fiber sessions prune` runs, discovery
and worktree reads alike, carries the scrubbed environment as well:
`core.fsmonitor` off (`-c core.fsmonitor=false`), `GIT_OPTIONAL_LOCKS` and
`GIT_TERMINAL_PROMPT` pinned to `0`, and `GIT_DIR`, `GIT_WORK_TREE`,
`GIT_COMMON_DIR` and `GIT_INDEX_FILE` removed, so a redirected environment
cannot move the prune to another repository. A supervisor that wants its own tree still makes it
and passes the path.

## Archiving

Archiving takes an exited session off home's exited rows and the rail and
keeps everything on disk. `fiber sessions archive <id>`, the ✕ or Backspace on
an exited row of the terminal's session list, and `/archive` archive one
session (`docs/tui.md`, "The session list"):

- **It goes through the hub**, as delete does, and starts a hub when none is
  running. The hub takes the session's lock, appends `archived` to its log
  (`docs/events.md`), and appends the session's `recent.jsonl` row again
  with `archived` true (`docs/state.md`). A session whose lock another process
  holds, a running one included, is refused `session_held`. Nothing else
  changes: sessions that point at it, its artifacts and a kept worktree stay
  as they are.
- **Opening it undoes it.** A session is archived while its log's last
  `archived` line comes after its last `fiber_started`, so resuming it, from
  any client, unarchives it; its exit appends a row without `archived`. So
  nothing asks first.
- **Lists leave it out.** `recent`, `sessions` and `fiber sessions` skip
  archived sessions unless asked for them with `archived`, or `--archived`
  on the command line. Delete and prune treat an archived session as any
  exited one.
- **The terminal's `/archive` stops first.** It closes the session on screen
  and waits for exit evidence as `/delete` does, with the delegates that shut
  down with it, then sends `archive` for that one session. A stop the hub
  refuses archives nothing.
- **The hub also archives on its own** when it answers `recent` or
  `sessions`, with or without `archived`, before it answers, so the answer
  and its `total` already count these as archived:
  - an exited session whose workspace no longer exists, whether or not it
    could be made again. Opening it resumes it, which makes a recorded
    Fiber worktree again and unarchives it, or opens it read only
    ("Lifecycle"). It costs one `stat` per exited row not yet archived
    in the project asked for; an archived row is not checked again.
  - in each project, every exited session past the `session.keep_exited`
    most recent (`docs/configuration.md`), 10 by default; 0 keeps them
    all. Live sessions do not count. Delegates do not count; archiving a session by any route archives its delegates with it.

  It archives as `archive` does and asks nothing. A session whose lock
  another process holds is skipped and tried again at the next answer.
- **With `--hub`, the id resolves on that hub,** as for `sessions delete`.

## Deleting and pruning

Nothing in Fiber deletes a session, its artifacts or a kept worktree on its
own, except a session that never got a prompt, which deletes its own
directory as it exits ("Lifecycle"). A person does, with the commands here. An idle Fiber does no work, so
there is no sweep to run, and a session log is the only record of its session
([ADR 0001](adr/0001-session-log-is-the-only-state-of-record.md)), so deleting
one cannot be undone.

**Deleting a session.** `fiber sessions delete <id>`, and the delete key on
the terminal's session list (`docs/tui.md`, "The session list"), delete one
session. Answering no at the question deletes nothing and exits 1, as a
declined `fiber extension remove` does (`docs/user/extensions.md`):

- **It goes through the hub**, as every other client action on a session does,
  so a remote client deletes exactly as the terminal does; the command starts

- **It goes through the hub**, as every other client action on a session does,
  so a remote client deletes exactly as the terminal does; the command starts
  a hub when none is running. The hub drops the session's row from its feed.
- **A running session is refused** with `session_held`, as is any session
  whose lock another process holds; the refusal lists every held session in
  `held` (`docs/errors.md`).
  A session whose log ends in `fiber_exited` is the exception while its process
  is still shutting down: the real delete tries its lock again every 100 ms,
  for up to the 5-second shutdown bound for the whole set, and refuses
  `session_held` only once the bound has passed. A dry run never waits.
- The terminal's `/delete` asks before stopping. After confirmation, it sends
  each live session in the confirmed set `close` with `now` (`Shutdown`). It
  then waits for fresh `session_left` `exited` evidence only for held sessions
  the feed represents (delegates are absent from the feed and shut down with
  their parent). It sends one delete with the exact set as `expect` on the
  current connection. It does not retry or reconnect. The Hub's `session_held`
  refusal is the backstop for any lock
  still held. That refusal checks the whole set before removing anything; a
  later filesystem error can still leave a partially removed set. If a
  session becomes held, only this delete refusal carries `held` ids: the
  terminal shows the first id's display name and counts the rest. Its message
  stays the existing single-session wording. An absent or empty `held` field
  uses that wording too; see `held` (`docs/errors.md`).
- **A session that other sessions point at is refused** with
  `session_has_dependents`, and the message lists them. A fork, a rewind and
  a workspace move each point at the session they continue (`forked_from` on their
  `session_started`; `docs/delegates.md`, "Forks"; `docs/events.md`,
  "Rewind", "Change workspace"). `--cascade` deletes them too, and whatever points at them; it is
  refused if any of them is held. A delegate started with `delegate_spawn` is not a dependent, so `--cascade` leaves it; one started with `delegate_fork` has `forked_from` and is one. Finding them reads the first line of each
  session log and follows `moved.workspace` for a child in another project.
- **When `expect` is supplied, a cascade removes only the sessions the person confirmed.** A client sends them in `delete`'s `expect` ("The hub"): the session and everything `--cascade` adds. When the sessions the hub would remove differ, such as a fork made while the question was open, the delete is rejected `stale_request`, the message names the sessions it would remove now, and nothing is deleted. `fiber sessions delete --hub` and `fiber sessions prune --hub` without `--yes` send the set their dry run named; otherwise the command line sends no `expect`.
- **Delete is permanent.** It removes the session directory, including its log
  and artifacts. There is no trash. If a filesystem error interrupts removal
  after Fiber unlinks `events.jsonl`, run `fiber sessions delete <id>` again.
  The hub can find the remaining real directory without its log. The log treats
  a missing event file as already removed. A partial cascade failure's
  `io_failed` message names the sessions already removed and the session whose
  removal failed. The terminal asks first, naming the session and everything
  `--cascade` adds. On the command line, `--yes` confirms.
  Without it, Fiber lists what it would delete and asks. With no terminal, Fiber
  returns a usage error. Answering no prints `nothing deleted`, deletes nothing
  and exits 1, as a declined `fiber extension remove` does.
- **With `--hub`, the id resolves on that hub.** The command matches it
  against that hub's `sessions` answer, across every project, as
  `fiber resume --hub` does, then sends that hub `delete`. Without `--yes`
  it first sends a dry run, prints the answered set and asks, then sends
  `delete` with that exact set as `expect`; with `--yes` it sends one
  `delete` with no `expect`. `--cascade` works as it does locally.
- **A kept worktree the session made stays.** Pruning removes worktrees.
- **`recent.jsonl` keeps the session's row.** Nothing rewrites that file, and
  readers skip a row whose session directory is gone (`docs/state.md`,
  "What each part holds").

**Exporting a session.** `fiber sessions export <id> [<path>]` copies the
session's `events.jsonl` and `artifacts/` into a directory, `./<id>/` by
default. A path that already exists is refused, naming it; nothing is merged
or overwritten. A running session's export holds the lines written so far. The
export copies a symbolic link as a link and never reads through it. Its top
directory is created with mode 0700; files keep their modes. The export is the
log as recorded: text a hook redacted before it was logged is
redacted, and nothing else is (`docs/extensions.md`, "Hooks"). What the person
does with it is theirs. Another format, such as Markdown or HTML, or further
redaction, is an extension command (`docs/extensions.md`, "Commands and
screens"). An extension reads the log as any program can.

**Pruning.** `fiber sessions prune` deletes old sessions and kept worktrees
that hold nothing to lose:

- **Sessions.** With `--older-than <duration>`, such as `30d`, it deletes
  every exited session whose last line is older than that, each by the rules
  for deleting one. A session that a session it is not deleting points at is
  skipped and listed, unless `--cascade` is given. Without `--older-than` it
  deletes no session.
- **Worktrees.** It lists each kept worktree under the project's `worktrees/`
  with its branch, whether it has uncommitted changes, and its age. It
  removes a worktree and its branch only when nothing is uncommitted and every
  commit on the branch is also on another branch or a remote. Uncommitted
  follows git: tracked changes, and untracked files that are not ignored.
  Ignored files are not changes, so a worktree holding only those is removed,
  and its line in prune's list names their total size and top-level paths,
  such as "target/ 3.1 GiB, .env". Any other worktree is skipped, and its line names
  what removing it would lose: uncommitted files, commits found nowhere else,
  or both. `--force` removes it anyway. A worktree a running session works in
  is never removed, even with `--force`: prune skips a worktree whose lock
  is held, and its line says "in use".
- **Pinned copies.** It removes each copy in `pinned/` of this repository's
  code that no worktree's files match any more (`docs/extensions.md`, "Code a
  repository ships"). A server copy is judged exactly as an extension copy
  is: it is a candidate when at least one project record at
  `projects/<key>/servers/<content-hash>` names it and every naming record's
  project is in scope, and it is kept when no project record names it. The worktrees that count are the repository's
  `git worktree list`. The copy's approval record stays, so the same version
  checked out again is not offered again; its copy is made again from the
  worktree.
- **Diagnostic logs and crash files.** It deletes the old ones, as the hub
  does when it starts (`docs/state.md`, "What each part holds").
- **What it frees.** `--dry-run` prints what prune would delete and the space
  it would free, and deletes nothing. Otherwise prune prints the same list,
  asks as delete does (`--yes` confirms), deletes, and prints the space freed.
- **Exit code with `--cascade`.** A set holding a session another process has
  is listed as refused. `--dry-run` still exits 0. A real run that is confirmed
  deletes the rest, reports each refused session and exits 1.
- **With `--hub`, the hub prunes its own machine.** The command asks that
  hub to prune, and the hub runs everything above on its machine across
  every project, with the same flags. Without `--yes` the command first asks
  for the dry run, prints it and asks; the confirmation stays with the
  client. The dry run answers the lines prune would print, the space it
  would free, and the items it would remove. The client sends those items
  back as `expect`, and the hub rejects the prune `stale_request` when what
  it would remove differs, deleting nothing. It prints the space freed and
  each failure as a local prune does.

## The delegation supervisor is external

Fiber ships no MCP server for delegating to Fiber, and the supervisor that manages several
outstanding delegations to Fiber lives outside Fiber. A session's own
delegates are `docs/delegates.md`. The rationale is
[ADR 0005](adr/0005-the-delegation-supervisor-is-external.md). Fiber is an
MCP client, consuming MCP servers, and that is `docs/mcp.md`.

What Fiber owes the delegation slot instead is a hub a supervisor can drive
as a client ("Two doors"), and that is the whole of it:

- start a supervised session with no tty, through the hub's `start`, in a
  workspace path it is given rather than one it makes, and answer with the
  session id,
- take its prompts, steering, cancelling and replies as driver commands
  ("Driver commands"),
- serve a documented, versioned event stream to a client that subscribes
  (`docs/events.md`),
- end the session on `close`, with `fiber_exited` as the verdict
  ("Lifecycle", "What a caller gets back").

Everything a supervisor does beyond that — tracking several jobs, waiting on
any or all of them, running a verification gate afterwards, reporting a git
change set — is orchestration that is identical for any agent binary, and a
supervisor that knows only about Fiber is worth less than one that does not.

## Related

- The terminal's own shape: `docs/tui.md`
- Comparisons with other tools, and the owner's usage, behind this area's rules: [research/reference-comparisons/README.md](../research/reference-comparisons/README.md)
