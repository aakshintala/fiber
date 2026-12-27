# Delegate part of a task

## Start a delegate

Ask Fiber to hand off part of a task. Use `delegate_spawn` to start a delegate, or `delegate_fork` to start one from the current conversation. Fiber returns a receipt with the delegate ID and output path.

See [delegate tools](../delegates.md#the-tools) for the available tools and their arguments.

## Watch a delegate

Ask Fiber to use the `jobs` tool with the `list` action to see its jobs. Use the `wait` action to wait for a delegate to finish.

See [background jobs](../tools.md#background-jobs) for how to list and wait for jobs.

To see them yourself in the terminal, type `/delegates`. It lists running and finished delegates; select one to open its view.

## Steer a delegate

In a running delegate's view, type a message and press Enter: it reaches the delegate at its next step boundary. Press Alt+I (⌥I) there to interrupt the delegate's current turn without stopping the delegate. A finished delegate's view is read-only; ask Fiber to send it a message, which resumes it.

See [the delegate's view](../tui.md#swapped-views) and [talking to a delegate](../delegates.md#talking-to-a-delegate).

## Read the result

When a delegate finishes, Fiber wakes your session and sends its final message. The full message is saved at `artifacts/final.md` in the delegate's session directory. If the result is cut off, ask Fiber to read that file for the rest.

If the report says the delegate wrote no final message, its run ended with no reply text, for example because its turn failed or it was stopped before replying. No result file is named. Open its view to see what it did, or ask Fiber to send it a message to resume it.

See [delegate results](../delegates.md#results) for how Fiber returns the final message and file path.
