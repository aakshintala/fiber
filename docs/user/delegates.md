# Delegate part of a task

## Start a delegate

Ask Fiber to hand off part of a task. Use `delegate_spawn` to start a delegate, or `delegate_fork` to start one from the current conversation. Fiber returns a receipt with the delegate ID and output path.

See [delegate tools](../delegates.md#the-tools) for the available tools and their arguments.

## Watch a delegate

Ask Fiber to use the `jobs` tool with the `list` action to see its jobs. Use the `wait` action to wait for a delegate to finish.

See [background jobs](../tools.md#background-jobs) for how to list and wait for jobs.

## Read the result

When a delegate finishes, Fiber wakes your session and sends its final message. The full message is saved at `artifacts/final.md` in the delegate's session directory. If the result is cut off, ask Fiber to read that file for the rest.

See [delegate results](../delegates.md#results) for how Fiber returns the final message and file path.
