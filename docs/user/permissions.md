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
