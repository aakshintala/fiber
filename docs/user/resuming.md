# Resuming a session

## Find a session

To list sessions from the terminal, run `fiber sessions`. To search past and running sessions, run `fiber sessions search <text>`. To browse in the terminal, run `fiber resume` with no id to open home at the session list. Select a session row and press Enter; Fiber resumes it if it has exited.

See [The session list](../tui.md#the-session-list), [session commands](../invocation.md#commands-and-flags), and the [command reference](commands.md).

## Resume a session

Run `fiber resume <id>` to open a session in the terminal. Use its full id or a prefix unique among the project's sessions. Run `fiber continue` to open the most recent session in the project. To send one prompt to an existing session, run `fiber ask --resume <id> "<prompt>"`.

In the terminal, select an exited row and press Enter to resume it. Use `/resume` to go home with the first exited row focused.

See [Lifecycle](../invocation.md#lifecycle), [The session list](../tui.md#the-session-list), and [slash commands](../tui.md#slash-commands).

## Keep the model and thinking level

When a resume starts a process, Fiber restores the accepted starting `-c`
settings from the session's first `session_started` event after loading the
current configuration files. Explicit `-c` values and `--model` on
`fiber ask --resume` apply later for that process; they do not replace the
saved starting list. If the session is still running, Fiber attaches to it
and ignores those new values.

The model, thinking level, credential and reviewer mode keep their own
lifecycle rules. Fiber does not restore them from the saved `-c` list.

If Fiber refuses a saved non-sandbox setting, it skips that setting and adds
a `config_invalid` notice that names the key but not its value. If Fiber
refuses a saved `sandbox.*` setting, resume fails with `config_invalid`.
An explicit resume-time value for the same parsed key replaces the saved
value before validation.

See [Choosing the model](../model-routing.md#choosing-the-model),
[Lifecycle](../invocation.md#lifecycle), and
[configuration layers](../configuration.md#layers).

## Change the model or thinking level

In the terminal, use `/model` or `/thinking` to change the model or its thinking level. Before the change applies, Fiber tells you that it rebuilds the prompt cache.

See [Switching model](../prompt-cache.md#switching-model) and [slash commands](../tui.md#slash-commands).

## Resume from another folder

Run `fiber resume <id>` or `fiber continue` from any folder in the same repository or one of its worktrees. Fiber treats those folders as one project and keeps each session in its recorded workspace, so starting from another folder does not move the session.

If a session's workspace is gone and cannot be restored, Fiber opens it read-only. Choose Fork to continue and pick another workspace.

See [Projects](../state.md#projects) and [The session list](../tui.md#the-session-list) for project scope and the Fork to continue picker.
