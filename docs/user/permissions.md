# Permissions

Fiber judges each tool call by what it does, then applies the session's reviewer mode. Read [Permissions and approvals](../permissions.md) for the full policy.

## Choose a reviewer mode

The terminal's session-start screen offers Auto and Yolo. It defaults to the effective `reviewer.enabled` setting, and the terminal sends your choice explicitly when it starts the session.

Auto sends calls that reach reviewer fallback to the reviewer. Yolo allows those calls without a reviewer. Both modes keep credential denies, standing denies, standing asks and earlier permission checks in force.

A session keeps the mode it started with. `fiber resume`, `fiber ask --resume` and a delegate resume restore that mode from the session log. Resume-time configuration, `-c reviewer.enabled=...` and `--yolo` do not change it.

A delegate inherits its parent's mode unless `delegate_spawn` or `delegate_fork` sets the optional `reviewer` value to `"auto"` or `"yolo"`. Omission inherits. Choosing `"yolo"` from an auto session asks the person to approve the call.

## Mandatory person approval

A tool can require a person to approve a specific call. This rule is stricter than reviewer mode, fast paths, session grants and standing allows. The reviewer and `host.drive` cannot answer it, and the approval cannot be saved as a session grant or standing rule.

If no person is attached, the request stays pending rather than receiving an automatic answer. A person's refusal fails the call. If the session exits while the request is pending, Fiber raises it again when the session resumes.
