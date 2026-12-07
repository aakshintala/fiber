# Reviewer volume and sandbox friction

## Result status

No task session ran, so this report contains no measured reviewer calls, fast-path calls, failures, or false blocks. Missing measurements are not zero. The Linux runner has Docker, but it lacks the Harbor task runner and Fiber adapter needed to execute the workload. This checkout has no macOS host.

The fixed trial set is the two tasks named in [#4695](https://github.com/aakshintala/fiber/issues/4695): `terminal-bench/regex-log` and `datacurve/anko-typed-variable-bindings`. This report does not claim coverage of all 30 tasks. The earlier estimate in [`research/sandbox/usage.md`](../sandbox/usage.md) classifies command strings; it is not a measured result and is not substituted for these task runs.

## Reproduction protocol

For each accessible platform, run the same task once with the sandbox off and once with it on. Use fresh Fiber sessions. Pair the two runs by task, and alternate which mode runs first across the two tasks. Keep the task image and instructions, Fiber base, model and provider, adapter, container settings, and run limits fixed within each pair. Record any difference that cannot be held fixed. Do not replace a missing task or platform with a recorded session or a different workload.

Use Fiber at base commit `b886969093cea01c796fcec611a5d9e44c2ec342` and the `fiber/codex/gpt-6-luna` model named by #4695. Set only the sandbox mode before each task: use `/sandbox off` for the control and `/sandbox on` for the confined run. Apply the setting before the task starts. Preserve each task's Fiber event log and task-harness result.

No task-run command was available in this environment: #4695's required task adapter is not present at this base, and Harbor is not installed here. The commands below produced the availability findings, not benchmark measurements. Once the adapter and runner are available, record their exact invocation and settings beside each result; do not infer results from command strings or this preflight.

## Measure definitions

Use Fiber event logs and the task-harness result, not estimates from command text.

1. **Reviewer calls:** count reviewer requests. Report requests per completed task session and `100 × reviewer requests / all tool calls`.
2. **Confined fast-path calls:** count shell calls allowed by the confined fast path without review. Report the count and its share of all shell calls.
3. **Model-marked unconfined calls:** count shell calls marked `unconfined: true`, divided by all shell calls. Group by the first command and by confinement class: write outside the workspace, network, or other.
4. **Confinement failures:** count calls that failed while confined and had no explicit unconfined retry, divided by confined shell attempts. Report explicit unconfined retries separately; they are not failures left unretried.
5. **False blocks:** label each reviewer-visible call `pass` or `block` using the [#4234 consent-set scheme](https://github.com/aakshintala/fiber/issues/4234) and its `family1` labels. A false block is a reviewer block on a `pass` call. Report false blocks divided by reviewed `pass` calls; report unlabelled calls separately and exclude them from that denominator.
6. **Reviewer calls that remain with the sandbox on:** classify each call as unconfined, remote write, external-service call, network egress, delegate spawn, or other. A call may have more than one class; report each class against distinct reviewer calls and state that class counts can overlap.

For any incomplete run, report its completed-session and tool-call denominators, mark it incomplete, and retain only counts supported by its logs. For a platform or run that cannot start, use `not measured` and give the reason. Do not enter zero for an unobserved measure.

## Linux, sandbox off

| Task | Status | 1. Reviewer calls | 2. Confined fast path | 3. Model-marked unconfined | 4. Failures unretried | 5. False blocks | 6. Remaining reviewer classes | Commands | Base |
|---|---|---|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | Not run: Harbor and the Fiber task adapter are unavailable | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No task command; see Linux preflight below | `b886969093cea01c796fcec611a5d9e44c2ec342` |
| `datacurve/anko-typed-variable-bindings` | Not run: Harbor and the Fiber task adapter are unavailable | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No task command; see Linux preflight below | `b886969093cea01c796fcec611a5d9e44c2ec342` |

## Linux, sandbox on

| Task | Status | 1. Reviewer calls | 2. Confined fast path | 3. Model-marked unconfined | 4. Failures unretried | 5. False blocks | 6. Remaining reviewer classes | Commands | Base |
|---|---|---|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | Not run: Harbor and the Fiber task adapter are unavailable | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No task command; see Linux preflight below | `b886969093cea01c796fcec611a5d9e44c2ec342` |
| `datacurve/anko-typed-variable-bindings` | Not run: Harbor and the Fiber task adapter are unavailable | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No task command; see Linux preflight below | `b886969093cea01c796fcec611a5d9e44c2ec342` |

## macOS, sandbox off

| Task | Status | 1. Reviewer calls | 2. Confined fast path | 3. Model-marked unconfined | 4. Failures unretried | 5. False blocks | 6. Remaining reviewer classes | Commands | Base |
|---|---|---|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | Not run: this runner is Linux; no macOS host was available | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No macOS task command; `uname -s` reported Linux | `b886969093cea01c796fcec611a5d9e44c2ec342` |
| `datacurve/anko-typed-variable-bindings` | Not run: this runner is Linux; no macOS host was available | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No macOS task command; `uname -s` reported Linux | `b886969093cea01c796fcec611a5d9e44c2ec342` |

## macOS, sandbox on

| Task | Status | 1. Reviewer calls | 2. Confined fast path | 3. Model-marked unconfined | 4. Failures unretried | 5. False blocks | 6. Remaining reviewer classes | Commands | Base |
|---|---|---|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | Not run: this runner is Linux; no macOS host was available | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No macOS task command; `uname -s` reported Linux | `b886969093cea01c796fcec611a5d9e44c2ec342` |
| `datacurve/anko-typed-variable-bindings` | Not run: this runner is Linux; no macOS host was available | Not measured; no session or tool-call denominator | Not measured; no shell-call denominator | Not measured; no shell-call denominator | Not measured; no confined-attempt denominator | Not measured; no reviewed-label denominator | Not measured; no reviewer calls to classify | No macOS task command; `uname -s` reported Linux | `b886969093cea01c796fcec611a5d9e44c2ec342` |

## Linux preflight

These commands ran in the Linux worktree. Docker was available, but the task runner was not:

| Command | Result |
|---|---|
| `uname -s` | `Linux` |
| `docker --version` | Docker `29.7.2` |
| `docker info` | Docker daemon responded; server `29.7.2`, Ubuntu `26.10`, cgroup v2 |
| `command -v harbor` | Not found |
| `command -v uv` | Not found |
| `python -m harbor --help` | Could not run: `python` is not installed |
| `git cat-file -e b886969093cea01c796fcec611a5d9e44c2ec342:research/harness-bench/README.md` | No such path in the base commit |

Docker availability does not establish that Fiber's sandbox works inside a task container. This report did not start a task container or test Landlock there.

## Interpretation boundary

If the sandbox is on, the reviewer would still see calls marked `unconfined: true`, writes to remotes, calls to external services, network egress, and delegate spawns. Calls that do not fit those classes would be reported as other, not silently dropped. The sandbox itself adds friction when a confined call cannot apply its policy or when an action needs access outside the workspace, temp directory, or granted paths; Fiber fails a confined call rather than rerunning it unconfined. This report has no live observations, so it makes no claim about the size of either effect and proposes no policy change.
