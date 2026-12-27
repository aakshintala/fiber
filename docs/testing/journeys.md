# What people do in Fiber

Each line is something a person does with Fiber, and what goes wrong for them
if it breaks. The list decides what gets a start-to-finish test, and how
thoroughly. "People" includes scripts and other agents running `fiber ask`.
Where something can be done in the terminal, on the command line or from another
device, each of those needs covering.

Colours, spacing, scrolling feel and exact wording are not listed, unless the
wording tells someone something untrue.

A start-to-finish test drives the real program, not its parts: a screen test
for the terminal (`docs/testing.md`, "Journeys"), or a binary-level test
(`docs/testing.md`, "Levels") for the command line, `fiber ask` and another
device. It walks one path from start to end and checks what the person or
script is told at each step.

## Real harm if it breaks

Test every odd case we can think of, each at the fastest level that can show
it, which is usually a small test. Start-to-finish tests prove the parts are
connected. Small tests that guard against this harm stay.

- **Approve or refuse a command.** If it breaks: a command you refused runs.
- **Let Fiber review commands for you, or turn that off with `--yolo`.** If it breaks: something dangerous runs unasked, or the wrong mode is on.
- **Keep it inside the sandbox.** If it breaks: it changes files it shouldn't touch.
- **Open a repository you haven't approved.** If it breaks: its scripts run without your say.
- **Sign in and out, or switch accounts.** If it breaks: a key leaks, or the wrong account pays.
- **Quit, crash or lose power, then resume.** If it breaks: work is lost.
- **Rewind, fork, clear or compact a session.** If it breaks: history is lost, or the agent forgets what you told it.
- **Delete, archive or prune sessions.** If it breaks: the wrong ones go.
- **Work in a separate worktree.** If it breaks: uncommitted changes are lost.
- **Update Fiber.** If it breaks: old sessions won't open.
- **Pair another device, or remove one.** If it breaks: a stranger gets in.
- **Read what Fiber tells you: command results, session state, cost, model, what's saved.** If it breaks: you act on something false.
- **Trust it with your Fiber keys and logins.** If it breaks: the agent reads one, or it ends up in a log.
- **Interrupt, redirect or stop it.** If it breaks: it carries on with something you stopped, or stops the wrong program.
- **Leave a command running in the background.** If it breaks: it never stops, or its result is lost.
- **Run it from a script with `fiber ask`.** If it breaks: the script is told it worked when it didn't, or something runs that needed your approval.
- **Hand part of the work to another agent.** If it breaks: money is wasted, or that agent does something you hadn't allowed.
- **Let it use an extension or MCP server.** If it breaks: a call skips the checks it should get.
- **Have it edit your files.** If it breaks: a file is damaged.
- **Set a spending limit.** If it breaks: it spends past it.
- **Leave it working when the network or model provider fails.** If it breaks: work quietly stops, or it retries forever.

## You're stuck if it breaks

One start-to-finish test for each way the thing can be done: in the terminal,
on the command line, through `fiber ask` and from another device, as the
opening paragraph says.

- **Install, set up and start Fiber.** If it breaks: you can't begin.
- **Send a message and get an answer.** If it breaks: nothing works.
- **Have it read files, run commands and look things up on the web.** If it breaks: it can't do the job.
- **Move between sessions, or find an old one.** If it breaks: you can't get back to your work.
- **Choose a model or thinking level.** If it breaks: you're stuck on the wrong one.
- **Change a setting.** If it breaks: it's ignored.
- **Add, update or remove an extension, skill or MCP server, and log in to one.** If it breaks: your tools are missing.
- **Write and test your own extension.** If it breaks: you can't build on Fiber.
- **Give it standing instructions, such as `AGENTS.md`.** If it breaks: it ignores them.
- **See why a command was allowed or blocked.** If it breaks: you can't tell what to change.
- **Export a session.** If it breaks: you can't share or keep it.
- **Keep Fiber's hub running in the background.** If it breaks: other devices can't connect.
- **Paste a picture or attach a file.** If it breaks: the agent never sees it.
- **Bring settings over from Claude Code or Codex.** If it breaks: you start from scratch.
- **Use Fiber on another machine.** If it breaks: you can't reach it.
- **Run `fiber doctor` or send feedback.** If it breaks: you can't find out what's wrong.
