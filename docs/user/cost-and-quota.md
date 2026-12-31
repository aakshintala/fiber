# Cost and quota

A subscription bills nothing per call. Fiber still logs each subscription call with `subscription`, so you see what the work would cost on an API key, kept apart from money billed per token — and `budget.usd` never counts those calls. The exact rule is [Cost](../model-routing.md) and [Spending budget](../loop.md).

## Set a spending limit

`budget.usd` is the most a session may spend in US dollars billed per token, its delegates included. There is no limit unless you set one.

```sh
fiber config set budget.usd 5
fiber ask -c budget.usd=5 "Fix the failing test."
```

The first command sets it in the global configuration, the second for one run. `/usage` shows what is left.

Once spending reaches the limit, Fiber sends no further model request. A request already in flight finishes, so spending can pass the limit; if its reply calls no tools, the turn can complete normally. When Fiber refuses a request, it stops running delegates and the turn fails with code `budget_exceeded`; the terminal shows "The session reached its spending budget of $5.00 (budget.usd)." A delegate whose spending takes the session to the limit also stops the running delegates at once.

## Continue with a higher limit

What the session already spent still counts, so set a limit above it.

- In a running terminal session, run `fiber config set budget.usd 10`, type `/reload`, then send your prompt again. A limit you started the session with through `-c` still wins over the file.
- For a session that has exited, pass the limit on the resume:

```sh
fiber ask --resume <id> -c budget.usd=10 "Continue."
```

That `-c` value lasts for this process only; a later resume restores the one the session started with. See [Spending budget](../loop.md#spending-budget) and [Resuming a session](resuming.md#keep-the-model-and-thinking-level).

## What each provider reports

Where quota comes from, and what the model sees, is [Quota](../model-routing.md) and [Provider quota](../tools.md). In 1.0.0, ChatGPT/codex reports percent used for its primary and secondary windows, with reset times. OpenCode Go (`opencode-go`) reports percent used for its rolling, weekly and monthly windows, also with reset times; OpenCode Zen and muse report no quota. OpenRouter reports remaining credit and its limit for a key with a limit; a key without one reports no quota.

When a window crosses `quota.notice_at` percent used (default 80), one line naming the provider, credential label and window goes into the model's next turn input. It includes the reset time when the provider reports one. `quota.notice_at` is a number; `fiber config set` checks no range, so a value such as 300 is accepted.

## Seeing it yourself

`/quota` opens the quota view and fetches every label's quota ([Swapped views](../tui.md)). The same answer is available to drivers as the `quota` command, which answers from the cache without `fetch` and refetches every label with `fetch: true` ([What each command does](../invocation.md)).
