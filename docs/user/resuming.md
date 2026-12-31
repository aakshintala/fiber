# Resuming a session

## Find a session

To list sessions from the terminal, run `fiber sessions`. To search past and running sessions, run `fiber sessions search <text>`. To browse in the terminal, run `fiber resume` with no id to open home at the session list. Select a session row and press Enter; Fiber resumes it if it has exited.

See [The session list](../tui.md#the-session-list), [session commands](../invocation.md#commands-and-flags), and the [command reference](commands.md).

## Older sessions leave the list

The list keeps only each project's newest `session.keep_exited` exited sessions (10 by default). Older ones are archived, not deleted. So is a session whose workspace no longer exists.

Run `fiber sessions --archived` to see them (add `--all` for every project), and `fiber resume <id>` to reopen one. To keep more, or all with `0`:

```sh
fiber config set session.keep_exited 0
```

The hub reads this when it starts, so it applies the next time the hub starts. See [Archiving sessions](archiving.md) and [Archiving](../invocation.md#archiving).

## Resume a session

Run `fiber resume <id>` to open a session in the terminal. Use its full id or a prefix unique among the project's sessions. Run `fiber continue` to open the most recent session in the project. To send one prompt to an existing session, run `fiber ask --resume <id> "<prompt>"`. A label selected with `--credential` on resume stays with the session for later resumes ([Which credential a session uses](../model-routing.md#which-credential-a-session-uses)).

In the terminal, select an exited row and press Enter to resume it. Use `/resume` to go home with the first exited row focused.

See [Lifecycle](../invocation.md#lifecycle), [The session list](../tui.md#the-session-list), and [slash commands](../tui.md#slash-commands).

## Keep the model and thinking level

When a resume starts a process, Fiber restores accepted starting `-c`
settings from the session's first `session_started` event after loading the
current configuration files. Fiber records only starting settings it applied:
an ignored key still gets a `config_key_ignored` notice but is not saved. For
an object-form setting, Fiber omits only ignored members and keeps accepted
ones. Explicit `-c` values and `--model` on `fiber ask --resume` apply later
for that process; they do not rewrite the saved list. If the session is still
running, Fiber attaches to it and ignores those new values.

The model, thinking level, credential and reviewer mode keep their own
lifecycle rules. Fiber does not restore them from the saved `-c` list.

If Fiber ignores or refuses a saved `sandbox.*` setting, resume fails with
`config_invalid` and names the key, never its value. An explicit
resume-time value for the same parsed sandbox key replaces the saved value
before validation. Fiber skips any other saved key it ignores or refuses and
adds a `config_invalid` notice with the key but not its value.

Rewind, workspace move and top-level fork use the same rule. A continuation
fails before it creates a child session if a saved `sandbox.*` key is ignored
or refused, and the source stays unchanged. A child session records the
inherited settings without skipped values. A delegate does not copy the source
settings.

See [Choosing the model](../model-routing.md#choosing-the-model),
[Lifecycle](../invocation.md#lifecycle), and
[configuration layers](../configuration.md#layers).

## Change the model or thinking level

In the terminal, use `/model` or `/thinking` to change the model or its thinking level. Before the change applies, Fiber tells you that it rebuilds the prompt cache. Changing only the thinking level on `codex/gpt-6.1-sol` keeps the cache, so Fiber says nothing. This was measured on `gpt-6.1-sol` with one switch, low to medium.

See [Switching model](../prompt-cache.md#switching-model) and [slash commands](../tui.md#slash-commands).

## Resume from another folder

Run `fiber resume <id>` or `fiber continue` from any folder in the same repository or one of its worktrees. Fiber treats those folders as one project and keeps each session in its recorded workspace, so starting from another folder does not move the session.

If a session's workspace is gone and cannot be restored, Fiber opens it read-only. Choose Fork to continue and pick another workspace. A session whose plain directory or repository is gone is opened from Home, because `fiber resume <id>` looks only in the current project.

See [Projects](../state.md#projects) and [The session list](../tui.md#the-session-list) for project scope and the Fork to continue picker.
