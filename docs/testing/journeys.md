# What people do in Fiber

Each line is something a person does with Fiber, and what goes wrong for them
if it breaks. The list decides what gets a start-to-finish test, and how
thoroughly. "People" includes scripts and other agents running `fiber ask`.

Colours, spacing, scrolling feel and exact wording are not listed, unless the
wording tells someone something untrue.

## Real harm if it breaks

Test every odd case we can think of.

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

## You're stuck if it breaks

One start-to-finish test each.

- **Install, set up and start Fiber.** If it breaks: you can't begin.
- **Send a message and get an answer.** If it breaks: nothing works.
- **Interrupt or redirect it mid-answer.** If it breaks: it carries on doing the wrong thing.
- **Have it read, edit and run things.** If it breaks: it can't do the job.
- **Run it from a script with `fiber ask`.** If it breaks: scripts and agents stop.
- **Leave a command running in the background.** If it breaks: it's lost, or never stops.
- **Hand part of the work to another agent.** If it breaks: the work stalls, or money is wasted.
- **Move between sessions, or find an old one.** If it breaks: you can't get back to your work.
- **Choose a model or thinking level.** If it breaks: you're stuck on the wrong one.
- **Change a setting.** If it breaks: it's ignored.
- **Add an extension, skill or MCP server.** If it breaks: your tools are missing.
- **Paste a picture or attach a file.** If it breaks: the agent never sees it.
- **Bring settings over from Claude Code or Codex.** If it breaks: you start from scratch.
- **Use Fiber on another machine.** If it breaks: you can't reach it.
- **Run `fiber doctor` or send feedback.** If it breaks: you can't find out what's wrong.
