# Permissions

Fiber judges each tool call by what it does, then applies the session's reviewer mode. Read [Permissions and approvals](../permissions.md) for the full policy.

## Choose a reviewer mode

The terminal's session-start screen offers Auto and Yolo. It defaults to the effective `reviewer.enabled` setting, and the terminal sends your choice explicitly when it starts the session.

Auto sends calls that reach reviewer fallback to the reviewer. Yolo allows those calls without a reviewer. Both modes keep credential denies, standing denies, standing asks and earlier permission checks in force.

A session keeps the mode it started with. `fiber resume`, `fiber ask --resume` and a delegate resume restore that mode from the session log. Resume-time configuration, `-c reviewer.enabled=...` and `--yolo` do not change it.

A delegate inherits its parent's mode unless `delegate_spawn` or `delegate_fork` sets the optional `reviewer` value to `"auto"` or `"yolo"`. Omission inherits. Choosing `"yolo"` from an answerable auto session asks the person to approve the call. An unanswerable session gets the existing denial instead.

## Mandatory person approval

A tool can require a person to approve a specific call. This rule is stricter than reviewer mode, fast paths, session grants and standing allows. The reviewer and `host.drive` cannot answer it, and the approval cannot be saved as a session grant or standing rule.

In an answerable session with no client attached, the request stays pending; Fiber does not approve it automatically. An unanswerable session, such as one started by `fiber ask` or a delegate, writes the existing denial instead. A person's refusal fails the call. If an answerable session exits while the request is pending, Fiber raises it again when the session resumes.

## Allow or deny a command for good

Standing rules live in two files in Fiber home: `rules` for every project and `projects/<key>/rules` for one. A repository cannot ship one. Each line is one JSON object. These allow commands starting with `npm test` and deny `git push`:

```json
{"decision":"allow","tool":"shell","prefix":"npm test"}
{"decision":"deny","tool":"shell","prefix":"git push"}
```

`decision` is `allow`, `ask` or `deny`. A file or line Fiber cannot read denies calls until you fix it. Type `/rules` to see your rules. See [Standing rules](../configuration.md#standing-rules) and [what a rule matches](../permissions.md#what-a-rule-matches).

## The sandbox

The sandbox is off by default. When it is on and available, on Linux or macOS, it confines shell calls: they can write only the workspace, the temp directory and paths you grant, and cannot open sockets, so they have no network. Turn it on for all sessions, or for the running one:

```sh
fiber config set sandbox.enabled true
```

```text
/sandbox on
```

A confined call normally runs without review. The model can ask to run a call unconfined; that call is judged as with the sandbox off, so Auto sends it to the reviewer if no rule or earlier check decides it, and Yolo runs it without review.

Where the sandbox cannot be applied, such as an old Linux kernel, you can still turn the setting on, but no call is confined: Fiber says so once and judges calls as with the sandbox off. See [the OS sandbox](../sandbox.md).
