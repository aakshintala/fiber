# Running Fiber headless

Use this page when a script or a CI job runs Fiber, with no terminal and no person to answer. Each section links to the doc that holds the rule.

## Install with no terminal

Run the install script from a shell with no terminal. It asks nothing: it installs to the default directory, leaves `PATH` alone with a warning, and runs `fiber setup`, which does only what its flags say ([Installing](../releasing.md#installing), [Commands and flags](../invocation.md#commands-and-flags)). Answer each question with a flag instead: `--dir`, `--path` or `--no-path`, `--no-setup`, and everything after a second `--` goes to `fiber setup`.

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- --dir ~/bin --no-path -- --provider openrouter --no-hub
```

The other install options are on [Installing Fiber](install.md).

## Set up permissions for a headless session

When the reviewer is enabled, calls that match no fast path, session grant or standing rule go to the reviewer after earlier permission checks. Without a reviewer model, Fiber blocks such a call. A run that keeps being blocked ends `failed` with code `blocked` ([How it runs](../permissions.md#how-it-runs), [Headless](../permissions.md#headless)). The stream carries one `notice` with code `no_model`; the log records `decided_by: no_reviewer`.

Choose how Fiber should handle calls that would otherwise reach the reviewer:

- Set a reviewer model: `fiber setup --reviewer-model <provider/model>`. Which source wins is [How it runs](../permissions.md#how-it-runs); the setting is in [Configuration](../configuration.md).
- Write a standing allow rule for the calls the job needs ([Remembering a decision](../permissions.md#remembering-a-decision), file format in [Standing rules](../configuration.md#standing-rules)). A session grant is gone when its session ends, so a new headless session starts with none to lean on. A resumed session keeps the grants already in its log.
- Turn off the reviewer for one run with `fiber ask --yolo`. This is shorthand for `-c reviewer.enabled=false` and skips only the reviewer step. Credential denials, standing denials and standing asks still apply, and the sandbox remains in force ([The order a call is judged in](../permissions.md#the-order-a-call-is-judged-in), [Sandbox](../sandbox.md)).

## Choose a model

`fiber ask --model <model>` picks the model for that run ([Commands and flags](../invocation.md#commands-and-flags), [Choosing the model](../model-routing.md#choosing-the-model)). There is no per-run base URL flag. `fiber models` lists what you can name. It works even when [`fiber doctor`](doctor.md) says no default model is chosen.

Proxy variables in the client's environment reach `fiber ask`. A session started by the hub instead uses the hub's environment, not the client's; see [A session's environment](../invocation.md#a-sessions-environment) and [proxies](../dependencies.md#proxies).

## Close standard input

With no prompt argument, `fiber ask` takes its prompt from standard input and reads until it closes. A CI job that leaves standard input open therefore waits. Pass the prompt as an argument, which never reads standard input, or give it input that ends:

```sh
fiber ask < brief.md
```

With a terminal as standard input and no prompt, it is a usage error. See [getting a prompt in](../invocation.md#getting-a-prompt-in).

## Ask, then ask again

Every line `fiber ask` prints is one JSON object. The `session_id` is on every session line, and the last line is `fiber_exited`, whose `payload.text` is the final answer ([The envelope](../events.md#the-envelope), [`fiber_exited`](../events.md#fiber_exited)).

```sh
model=provider/model   # replace with a name from `fiber models`
first=$(fiber ask --model "$model" "Name the longest file in this repo." | tee run1.jsonl | tail -1)
echo "$first" | jq -r .payload.text

id=$(head -1 run1.jsonl | jq -r .session_id)
fiber ask --resume "$id" "How many lines does it have?" | tail -1 | jq -r .payload.text
```

The first line of the first run carries the `session_id`; pass it to `--resume` for the second turn. A failure before any session exists prints a `fiber_exited` with no `session_id` ([What a caller gets back](../invocation.md#what-a-caller-gets-back)). `--model` on `--resume` applies only when the resume starts the session's process ([Lifecycle](../invocation.md#lifecycle)). See also [Resuming a session](resuming.md).
