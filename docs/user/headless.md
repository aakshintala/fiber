# Running Fiber headless

Use this page when a script or a CI job runs Fiber, with no terminal and no person to answer. Each section links to the doc that holds the rule.

## Install with no terminal

Run the install script from a shell with no terminal. It asks nothing: it installs to the default directory, leaves `PATH` alone with a warning, and runs `fiber setup`, which does only what its flags say ([Installing](../releasing.md#installing), [Commands and flags](../invocation.md#commands-and-flags)). Answer each question with a flag instead: `--dir`, `--path` or `--no-path`, `--no-setup`, and everything after a second `--` goes to `fiber setup`.

```sh
curl -fsSL https://github.com/aakshintala/fiber/releases/latest/download/install.sh | sh -s -- --dir ~/bin --no-path -- --provider openrouter --no-hub
```

The other install options are on [Installing Fiber](install.md).

## Give it a reviewer model, or standing rules

A call that is not on a fast path, a session grant or a standing rule goes to the reviewer. With no reviewer model it is blocked, and a run that keeps being blocked ends `failed` with code `blocked` ([How it runs](../permissions.md#how-it-runs), [Headless](../permissions.md#headless)). The stream carries one `notice` with code `no_model`, and the log records `decided_by: no_reviewer`.

Either of these prevents that:

- Set a reviewer model: `fiber setup --reviewer-model <provider/model>`. Which source wins is [How it runs](../permissions.md#how-it-runs); the setting is in [Configuration](../configuration.md).
- Write a standing allow rule for the calls the job needs ([Remembering a decision](../permissions.md#remembering-a-decision), file format in [Standing rules](../configuration.md#standing-rules)). A session grant is gone when its session ends, so a new headless session starts with none to lean on. A resumed session keeps the grants already in its log.

## Choose a model

`fiber ask --model <model>` picks the model for that run ([Commands and flags](../invocation.md#commands-and-flags), [Choosing the model](../model-routing.md#choosing-the-model)). `fiber models` lists what you can name. It works even when [`fiber doctor`](doctor.md) says no default model is chosen.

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
