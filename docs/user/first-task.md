# A first task

Running `fiber` with nothing set up opens sign-in, then the model picker (`docs/tui.md`, "First run"). With no provider extension installed there is nothing to sign in to, so sign-in does not open: `fiber` opens the model picker with no models listed. A normal install includes the first-party providers, so this case comes up only after they are removed; see [The model picker with no provider installed](extensions.md#the-model-picker-with-no-provider-installed). Once past that, `fiber` opens the terminal on home: the session list, the input box at the bottom, and the chip row with the workspace, the model and the thinking level. Typing a prompt and pressing Enter starts a session in the chosen workspace. What each part of home does is [Home](../tui.md).

Pick the model first if you have one in mind: the model chip opens the model picker. `fiber models` lists the installed providers' models from the command line, with the configured default marked.

Small and concrete wins the first time: ask for a summary of the repository, or for one small change with its tests.

## One-shot runs

`fiber ask "review the diff on this branch"` runs one session of one turn and prints its events to stdout. `fiber ask --resume <id>` sends a prompt to an existing session. The whole command line is [Commands and flags](../invocation.md).

## Coming back

`fiber resume` opens a session in the terminal, resuming it if it has exited. `fiber continue` opens the most recent session in the project. With no id, `fiber resume` opens home at the session list.

## What 1.0.0 does not do

Fiber has no plan mode, todo list or file undo. To undo a file change, use git: commit before the session, then keep or revert the diff.

## Long commands

A shell command still running after 30 seconds moves to the background as a job. It is not killed, and Fiber carries on while it runs. A command that was not started in the background still stops at its timeout, 10 minutes unless the model sets another. See [Moving to the background](../tools.md#moving-to-the-background) and [Timeout](../tools.md#timeout).
