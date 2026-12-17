# Permissions

Fiber judges each tool call by what it does, not only by its command text. It allows calls that match a safe condition, session grant or standing rule. Otherwise, the reviewer decides and may ask you after repeated blocks or a failure. A credential deny or matching standing deny or ask takes precedence. Read [Permissions and approvals](../permissions.md) for the full policy.

For one run, add `-c reviewer.enabled=false`, such as `fiber ask -c reviewer.enabled=false "run the task"`. This setting skips reviewer calls and allows calls that reach the reviewer fallback, including calls marked `always_reviewed`. It does not bypass credential denies, standing denies or standing asks. The default is `true`, and repositories cannot set this person-only key.
