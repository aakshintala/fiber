# System prompt

What the model is told before the conversation starts, and where each part
comes from. This is what is true now. It is settled by
[System prompt: what it holds and what feeds it](https://github.com/aakshintala/fiber/issues/114);
that ticket's resolution holds the rationale and the rejected alternatives.

Vocabulary is `GLOSSARY.md`: preamble, opening message, session log, workspace,
compaction. The cache rules this page follows are `docs/prompt-cache.md`.

## Two parts

What varies by project or by day is kept out of the system prompt:

- The **system prompt** holds Fiber's instructions, the tools' guidelines,
  the model's name and addendum, extension texts and the person's own
  additions. It is part of the
  preamble, so it is built only at start, resume, `reload`, `/sandbox` and a model switch.
- The **opening message** holds the environment, the project's instruction
  files, extension sections and the skills listing. It is the first message of the conversation,
  written to the session log once and rendered from the log after that.

A request is therefore the system prompt and tools, then the opening message,
then the rest of the conversation.

Because the opening message lives in the log, a resume never reads the files
again, and the bytes the provider cached still match. Anything that changes
later, whether during a session or between two runs of it, reaches the model as
a message appended at the end ("When something changes"). What reference agents do is in
[research/system-prompt/reference-agents.md](../research/system-prompt/reference-agents.md).

## The system prompt

Built from these parts, in this order, joined by a blank line:

1. Fiber's text, `crates/loop/prompt/system.md`, or the person's `SYSTEM.md`
   in its place.
2. The guidelines of every tool declared in full, in tool-name order, then the
   script-only section ("Script-only tools").
3. The session section: the model line, the docs line, the unattended line
   when nobody can answer, and the model's addendum from provider data, if it
   has one.
4. Each extension's prompt text, in extension-name order.
5. The person's `APPEND_SYSTEM.md`.

The same inputs give the same bytes. Every part is read at a preamble build and
at no other time, except extension texts, which are read when extensions load:
at start, resume and `reload`.

### The person's files

A person replaces or extends the system prompt with files in Fiber home:

| File | Effect |
|---|---|
| `SYSTEM.md` | Replaces Fiber's text. An empty or whitespace-only file counts as absent. Tool guidelines, the session section and extension texts still follow. |
| `APPEND_SYSTEM.md` | Appended at the end. |

Each can sit at the top of Fiber home or under `projects/<key>/`
(`docs/state.md`). A per-project file wins over the global file of the same
name; the two are not combined. A repository cannot replace or extend the
system prompt.

An edit to one of these files takes effect at the next preamble build: a
resume, a `reload` or a model switch. It is never appended mid-session. The
cache miss that follows is one the person started, and the rebuild is logged
(`preamble_built`).

### Fiber's text

Fiber's text says who the model is, how instruction files bind it, and how its
context restarts at a compaction. The model is an expert software engineer working
inside Fiber; it is not Fiber. Its work includes discussing, brainstorming and
planning with the person, not only changing files. The opening line is adapted
from pi's (MIT license).

Fiber's text also says when to write to the person during a turn. Before a
long stretch of work, such as several calls or a slow command, the model says
in a sentence or two what it is about to do and why. It writes again when it
finishes a stage, when it finds something that changes the plan, and before
the next long stretch. The person sees every call as it runs, so the model
writes about the work, not about each call. This holds in every project
because it is how Fiber's conversation reads: each such reply also ends a tool
group (`docs/tui.md`, "Tool groups and the ledger").

Preferences about how to work, such as testing, commit habits and reply style,
are left to instruction files. Fiber's text states only what holds in every
project.

### The docs line

One line tells the model where Fiber's own documentation is, so a question
about Fiber is answered from the installed docs and not from memory. It names
`docs/` in Fiber home: `user/` for using Fiber, and the rest for how Fiber
works, including the extension API. The model reads them with its ordinary
file tools when a question is about Fiber itself.

The path is fixed for the session, so the line never changes the preamble.
When `docs/` is missing from Fiber home, as for a binary copied without the
installer, the line names the website instead (`/fiber/nightly/` for a
nightly build; `docs/ci.md`, "The user docs site"), and `fiber doctor` says the
docs are not installed (`docs/invocation.md`, "Commands and flags"). The installed docs
match the installed version (`docs/releasing.md`). They can describe
behaviour the binary does not have yet, because the docs are written before
the code that follows them.

### Tool guidelines

A tool may declare guideline lines alongside its description
(`docs/tools.md`, "What a tool declares"). The system prompt carries them for
every tool declared in full, under a heading naming the tool, so guidance that
spans calls sits in one place: for example, to read files with `read` rather
than the shell, and to put every change to a file in one `edit`. A deferred
tool's guidelines are left out, because the model has not seen the tool.

The guidelines travel with the tool, not with the system prompt: `loop` never
names a tool (`docs/architecture.md`), and an extension that replaces a
built-in by name brings its own guidelines. The built-in tools' guidelines are
`crates/tools/prompt/guidelines.md`, one `##` section per tool.

The tool set and its guidelines are fixed when the preamble is built; tools
that are off contribute no guidelines.

### Unattended sessions

In a session started by `fiber ask`, nobody answers during the run. There the
session section adds a line telling the model to work through to the end on its
own judgment, to state its assumptions in its final reply, and to ask with
`ask_user` only when it cannot go on without an answer, because asking ends
the run and the caller answers by resuming. A session a
person or a driver can answer carries no such line. When a `fiber ask` session
is later resumed in the terminal, the preamble is rebuilt without it.

When `ask_user` is off or script-only, the unattended line drops its final
sentence.

### Script-only tools

When at least one tool is script-only and a tool that runs scripts is declared
(`docs/tools.md`, "Which tools the model sees"), one short section follows the
tool guidelines: the script-only names, sorted and separated by commas, and how
a script looks one up with `host.tool_info`. It holds names only, no
descriptions. Its text without the names is at most 250 bytes.

### The model's addendum

Provider data may give a model an addendum: text appended after the model line,
for what that model needs to be told and others do not
(`docs/model-routing.md`). One prompt serves every model; the addendum is the
only variation. A model switch already rebuilds the preamble, so an addendum
costs no extra cache miss.

### Extension texts

An extension's manifest may name a prompt file in its package
(`prompt` in `extension.json`, `docs/configuration.md`). Its text goes in the
system prompt under a heading naming the extension. This is how an extension
gives standing guidance across its tools, such as which to call first, that
must survive a compaction. A tool's own description stays in its tool definition.

An extension with a prompt file is read at session start, without starting
a VM (`docs/extensions.md`, "Loading, and cost when nothing is
loaded"). A named prompt file that is missing or outside the package fails
the extension's load. A hook never changes the system
prompt.

## The opening message

Built from `crates/loop/prompt/opening.md`. It says it comes from Fiber, not
the person, and holds, in order:

1. The environment.
2. The instruction files.
3. The extension sections.
4. The skills listing.
5. Any added folders.

It is written at session start and again after every completed compaction, and
logged as `opening_message`.

### Environment

- the date in the session's local time zone, without the time; `TZ` is
  honored as it is by the session machine's `date` command
- the operating system and architecture
- the shell
- the workspace
- whether the workspace is in a git repository, and the current branch
- the path of the session log

Git state stops at the branch. A status snapshot and recent commits go stale as
soon as anything changes, and `git status` is slow in a large monorepo.

### Instruction files

Fiber reads these files, in this order:

1. `AGENTS.md` at the top of Fiber home.
2. In a git repository, each directory from the repository's top level down to
   the workspace. Outside git, the workspace alone.

With `instructions.global` set to false (`docs/configuration.md`), Fiber
leaves out the first: it is not read at the opening, at a compaction or at a
turn start. The repository's files are read as before, and `opening_message`
records `global_instructions_omitted`. For one run, pass
`-c instructions.global=false`, or the same string in the hub's `start`
`overrides`. The run keeps the same Fiber home, so it uses the same login, and
its delegates leave the file out too. A session that already sent the file and
is resumed with the setting false keeps what the model was given, and still
sends later changes to it until a compaction.

In each directory Fiber reads `AGENTS.md`, or `CLAUDE.md` when there is no
`AGENTS.md`. A `CLAUDE.md` whose only content points at `AGENTS.md` is
therefore never read. `@path` imports are not followed.

Every file is sent in full, under its path, whatever its size — except a
subdirectory file over 32 KiB, which is sent as a stub ("Subdirectory
files"). The system
prompt tells the model the precedence rules:

- a file applies to its own directory and everything below it
- where files disagree, the deeper file wins, and the global file loses to
  every project file
- the person's own messages win over every file

A repository's instruction files are read without asking, including in a
fresh clone. They are text the model reads, like a README. What guards the
machine is the permission decision on every call (`docs/permissions.md`), not
which files were loaded.

The evidence is in
[research/system-prompt/instruction-files.md](../research/system-prompt/instruction-files.md).

### Extension sections

An extension's manifest may name files in its two data directories whose text
goes in the opening message (`opening` in `extension.json`,
`docs/configuration.md`). This is how an extension gives standing context
that changes between sessions, such as the memory indexes (`docs/memory.md`).
Text that never changes belongs in its prompt file ("Extension texts").

Fiber reads the files as it reads instruction files: each is sent in full,
under its path, after the instruction files. Each enabled extension with a
file present gets a section under a heading naming it, in extension-name
order. Within a section the machine directory's files come first, then the
project's, each in the order the manifest lists them.

- A missing file sends nothing, and an extension none of whose files exist
  has no section.
- An extension that is disabled for the project or removed has no section.
- No extension code runs to build a section, so a section cannot fail a
  session start.
- Nothing from a section enters the system prompt.

The manifest may also give the section a byte budget. When the section's files
together are over it, Fiber ends the section with one line giving their size
against the budget and telling the model to prune them. The same line is
appended to the result of a call by this session whose declared effects
include `writes` on one of the section's files while they are over budget,
such as a `write` or an `edit`. The loop reads the effect, never the tool's
name. Under budget, with no
budget, or for a call that touches none of the files, there is no line. A shell
edit is not seen when it happens; the next build reports it. The files are
never cut. The person cannot change the budget.

### Subdirectory files

A directory below the workspace or an added folder may have its own `AGENTS.md` or `CLAUDE.md`, as
in a monorepo. Fiber sends one the first time a tool call's declared paths
(`docs/tools.md`) fall under its directory. It is appended as its own message,
once per context. After a compaction it is sent again only when a call touches
that directory again.

A subdirectory file over 32 KiB (32768 bytes) is sent as a stub instead of
its full text: its path, its size in bytes, its headings (every line starting
with `#`, in file order), and an instruction to read it before working in
that directory. Files at or under 32 KiB are sent in full, as is every
top-level file whatever its size. A stubbed file stays stubbed for the
context: a later send of it carries the stub with the new size and headings,
never the full text. Each stub send is followed by a `notice` with code
`instructions_large` naming the path and size ("Size").

A call that declares no paths, such as a shell command Fiber cannot read,
never triggers a subdirectory file.

### Added folders

A folder added with `add_directory` (`docs/invocation.md`, "Driver commands")
joins the permission boundary and the subdirectory rules above, and loads
nothing else. No configuration layer, hook, MCP server, extension or skill is
loaded from it, and the folders below it are read only through "Subdirectory
files" above.

When a folder is added, Fiber appends a message naming it. The opening message
rebuilt at a compaction lists the folded added folders in first-event order
(`docs/events.md`, "`directory_added`"), so a compaction does not lose them. The
system prompt does not change.

### Skills listing

The skills listing is omitted when `skill` is off, or script-only with no tool
that runs scripts declared, as are added and removed skill lines. With `skill`
script-only and a script tool declared, they stay. Skill discovery for `/name` still works.

The skills listing comes after the extension sections and before any added
folders. It has one entry per skill the model may load, which leaves out a
skill switched off in `skills.disabled` ("Skills"): the skill's name, its
description and the path of its `SKILL.md`. Every name and every description
is sent in full. The model loads a skill with the `skill` tool
(`docs/tools.md`, "Skills").

### Skills

A skill is a directory holding a `SKILL.md` file: a header, then instructions
the model reads only when a task needs them. Fiber reads the
[Agent Skills](https://agentskills.io/specification) format:

- `name` and `description` are required.
- `license`, `compatibility`, `metadata` and `allowed-tools` are optional.
- `disable-model-invocation` and `argument-hint` are also read, the only fields
  outside the standard. pi and Claude Code both honour them, so a skill written
  for either works unchanged.
- Any other field is ignored.

A skill missing `name` or `description`, or whose header does not parse, is
left out, and a `notice` with code `skill_invalid` names its path.
An `argument-hint` written as a flow sequence, such as `[file]`, is shown as written.

Both the model and the person run skills. The model loads one from the
listing. The person types `/name`, optionally followed by arguments, and the
skill's text is expanded into their message. A skill with
`disable-model-invocation: true` is left out of the listing but keeps its
`/name`. `argument-hint` is shown beside the name in the terminal's `/` list.

A prompt template is what a person runs by `/name`: a skill with
`disable-model-invocation: true`, in the same format and the same directories
as every other skill. An MCP server's prompts appear in the same `/` list,
tagged with the server's name (`docs/mcp.md`).

Fiber finds skills in these places, read once at session start and checked again at each turn start ("Added and removed skills"):

| Source | Where |
|---|---|
| Repository | `.agents/skills/` at the top of the git repository, or in the workspace outside git |
| Personal | `~/.agents/skills/` |
| Extension | each installed extension's `skills/` and `prompts/` directories (`docs/extensions.md`, "What a package holds") |
| Built-in | `docs/skills/` in Fiber home, from the docs archive (`docs/releasing.md`), such as the recipe that recommends `cache.warm_cap` from the person's own sessions (`docs/prompt-cache.md`) |

Each place holds one directory per skill, at a fixed depth. Fiber never walks
the tree below it, so the cost does not grow with the repository.
`~/.agents/skills/` is the directory pi reads, so skills shared with pi and
Claude Code need no copy.

Fiber raises a `skill_dir_ignored` notice for a directory with `SKILL.md`
under `.fiber/skills/` or `skills/` in Fiber home. The notice names its path
and destination. Fiber groups several such directories into one notice and
raises it once per session while they remain. Fiber checks the Fiber-home
skills place only when the prompt inputs name it. Without that input, Fiber
does not inspect the place or raise a notice for it.

When two skills share a name, the more specific source wins: the repository,
then personal, then an extension, then built-in. One `skill_shadowed` notice
per pass names every shadowed skill with both paths. When a Repository skill
directory is the same canonical directory as a Personal one, Fiber reads it
once as Personal, not Repository.

The first-party `init` extension (`docs/extensions.md`, "A fresh install") ships
one prompt template, `init`, so `/init` works on a fresh install. It asks the
session's model to survey the workspace and write or improve the workspace's
instruction file (see "Instruction files"): `AGENTS.md` if present is improved;
otherwise an existing `CLAUDE.md` is improved in place; with neither, the model
writes `AGENTS.md`. The model makes the change with the ordinary `write` and
`edit` tools under the ordinary permission review. `init` is not a built-in
command. A person's own `init` skill or template wins under the precedence above.

An MCP server's prompt named like a skill is left out, whatever the skill's
source, and of two servers' prompts with one name, the server first in name
order wins. A name in `skills.disabled` switches off an MCP prompt of that
name too. An extension's command named like a skill or prompt template is left out of `commands` the same way; a driver can still run it with `command`. An MCP server's prompt named like an extension's command is left out too. One `skill_shadowed` notice per pass names every shadowed command with both paths.

With `docs/` missing from Fiber home, as for a binary copied without the
installer, there are no built-in skills.

A person can switch a skill off, for one project or everywhere, from the
terminal's `/skills` view. The view writes the skill's name to
`skills.disabled` in the project's or the global configuration
(`docs/configuration.md`). A repository cannot set that key. A switched-off
skill is left out of the listing, the `skill` tool refuses it, and `/name`
does not expand it. It still shows in `/skills`, marked off. This is how a
person turns off a repository's skill without editing the repository, or one
skill of an extension whose other skills and tools they keep.

A repository's skills load without asking, including in a fresh clone, like its
instruction files. They are text the model reads, and a repository can already
give the model instructions through `AGENTS.md`. What guards the machine is the
permission decision on every call (`docs/permissions.md`).

### Size

When the instruction text passes 10% of the model's context window, the build
is followed by a `notice` with code `instructions_large`, naming the largest
files and extension texts. Instruction text means the instruction files,
extension sections, extension texts, `SYSTEM.md` and `APPEND_SYSTEM.md`. The session runs anyway.
The 10% matches `tool_definitions_large` (`docs/tools.md`).

When a subdirectory file is sent as a stub ("Subdirectory files"), the send
is followed by a `notice` with the same code, naming the file's path and size
and saying a stub was sent.

Nothing is cut. A subdirectory stub is not a cut: its path, size, headings
and read instruction cross, and the full text stays one `read` away. A rules
file with its end cut off breaks rules its author
thought were in force.

The skills listing follows the same rule. When it passes 10% of the context
window, the build is followed by a `notice` with code `skills_large`, naming
the sources that add the most to it. The listing is never cut.

## When something changes

Nothing sent is ever edited. A change is appended.

### Instruction files

At each turn start, Fiber checks every instruction file it has sent in this
context, and the places a new one could appear (the directories from "Instruction
files", and every subdirectory already touched). An extension section's files
are checked the same way, each at the path its manifest names, and every rule
below applies to them. It compares size and
modification time, then content when those differ.

| Change | What the model is sent |
|---|---|
| Changed by a call in this session | Nothing. The model saw its own edit. |
| Changed from outside | A unified diff against the version the model was last given, or the full text when the diff is longer than the new file; a path already sent as a stub re-sends a stub ("Subdirectory files") |
| Deleted | One line saying its instructions no longer apply |
| Created | The full text for a top-level file or a subdirectory file at or under the cap; a larger subdirectory file is sent as a stub. A path already sent as a stub stays stubbed ("Subdirectory files") |

A change counts as the session's own when the file still matches what Fiber
recorded after the last call whose declared paths included it. Outside changes
are an editor, a `git pull` or another agent.

A chain of diffs lasts at most one context. A compaction writes a fresh opening
message from the current files, so the next context starts from full text.

The check runs only at turn start. An outside edit made during a turn reaches
the model at the next one.

### Added and removed skills

At each turn start, Fiber also checks the skill directories for skills added
or removed since the listing was last given. Each change is appended as one
line: an added skill's name and description, or a removed skill's name. The
opening message is never rebuilt for it.

Switching a skill off counts as removing it, and switching it back on as
adding it. The turn-start check reads `skills.disabled` with the skill
directories, so a switch made in `/skills` reaches the model at the next turn
start as one removed or added line, with no prompt-cache miss.

The same check replaces the `skills` answer the `/skills` view reads with
the rows its discovery found, so the view lists what the turn sees
(`docs/invocation.md`, "What each command does").

The check finds skills by the same rules as the listing ("Skills"). A skill
added with a missing `name` or `description`, or a header that does not parse,
is left out, and its `skill_invalid` notice is raised once, at the first turn
start that finds it. An added skill that outranks a listed skill of the same
name raises `skill_shadowed` naming both paths, and the `skill` tool loads the
winner from then on. The name is already listed, so no line is appended: the
model is given the winner's description on `reload` or after a compaction, as for
any changed description.

An edit to a skill's body needs nothing: the `skill` tool reads the file when
the skill is loaded. An edit to a description is not checked at turn start. It
reaches the model on `reload`, which sends each changed skill again as an added
line with its new description, or in the next opening message after a compaction.

### The date

When a turn starts on a later local date than the model was last given, Fiber appends
one line with the new date, using the session machine's time zone and honoring
`TZ`.

## After a compaction

A compaction writes a new `opening_message` from the current files and the current
date. The model then sees the system prompt and tools, the opening message,
the context `session_start` hooks add, the turn's input, the note, the jobs
line and the skills it had loaded (`docs/compaction.md`). The cache
already misses after the tools at a compaction, so the fresh message costs nothing
extra.

When the session has a reviewer, the person's earlier messages that still bind
come verbatim before the turn's input (`docs/compaction.md`, "What the model sees
after a compaction").

## Delegates, forks and rewinds

- A delegate that is a new session writes its own opening message, from its own
  workspace. Its identity and task follow in the next message, never in the
  system prompt (`docs/delegates.md`).
- A fork or a rewind inherits the opening message from the log, with any
  changes appended before its point, so its first request matches its parent's
  byte for byte.

## The texts

Every text Fiber sends the model is a Markdown file in the `loop`, `tools`,
`contract` or `provider` crate, compiled into the binary:

| File | Holds |
|---|---|
| `crates/contract/prompt/no-match.md` | the `tool_search` result when no deferred tool matched |
| `crates/contract/prompt/loaded.md` | an earlier `tool_search` result, listing the loaded tools as `{names}` |
| `crates/provider/prompt/image-left-out.md` | the image line when the model does not take images |
| `crates/provider/prompt/image-unreadable.md` | the image line when the stored file cannot be read, also for a PDF page |
| `crates/provider/prompt/pdf-left-out.md` | the PDF line when the model does not take images |
| `crates/provider/prompt/pdf-unreadable.md` | the PDF line when the stored file cannot be read |
| `crates/loop/prompt/system.md` | Fiber's system prompt text |
| `crates/tools/prompt/guidelines.md` | the built-in tools' guidelines, one `##` section per tool |
| `crates/loop/prompt/opening.md` | the opening message |
| `crates/loop/prompt/messages.md` | everything else, one `##` section each: the tools heading, the session section, docs line and unattended line, instruction file headers, the subdirectory stub, the extension section heading and budget line, the diff, deleted and date lines, the added and removed skill lines, the session message framing, the extension heading, the nudge, the compaction note request, the compaction jobs line, the moved-result line, the delegate's final message or that it wrote none, and its questions, the fork's task, the rewind summary request, the rewind note, the quota notice, and the cancelled search's result line |
| `crates/loop/prompt/reviewer.md` | the reviewer's instructions: a `shared` section, then one `##` section per stage, `first-pass` and `second-pass`, the `compaction` section with the selection request at a compaction and the `compaction-reask` section with the re-ask note when a selection reply does not read (`docs/permissions.md`, "The reviewer") |

In `messages.md`, a section's text runs from its `## name` line to the next
line starting `## `, with blank lines at either end removed. Placeholders are
`{name}`. A test pins every file's bytes, so an edit is a
deliberate, reviewed change to what every session caches.

The note request says what `docs/compaction.md` requires: a fresh agent continues
the work, and the note refers by path or URL instead of copying, keeps the
facts the person gave that may still be asked for, names the skills to load, leaves out secrets, and gives the session log's path. The
person's `/compact` instructions follow it. The nudge says how full the context
is, that a compaction keeps the work going, and the log's path. Its numbers come
from `context_nudged`.

The opening line is adapted from pi's. The rest is written for Fiber, and no
other text is copied from pi, codex, Claude Code, maki or the Zig tree.

## Recording

The kinds are in `docs/events.md`, "Preamble":

- `opening_message` holds the environment, each instruction file's path and
  content, each extension section with its extension, files and budget, and
  the skills listing, each entry with its name, description, path and source.
  The text is rendered from these fields.
- `skills_changed` records the skills added or removed at a turn start, as
  sent.
- `instruction_file` records one appended change: the path, the reason, the
  file's content now, and what was sent. The diff is rendered from this content
  and the content the model last had, both in the log.
- `date_changed` holds the date.

All four are durable, because the model saw them.

## Evidence

- [research/system-prompt/reference-agents.md](../research/system-prompt/reference-agents.md):
  how reference agents build their prompts, from primary sources.
- [research/system-prompt/instruction-files.md](../research/system-prompt/instruction-files.md):
  the owner's instruction files, their sizes, and how often they change.
- Comparisons with other tools, and the owner's usage, behind this area's rules: [research/reference-comparisons/README.md](../research/reference-comparisons/README.md)
