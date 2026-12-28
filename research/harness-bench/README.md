# Harness benchmark

## Current results

The earlier Harbor setup notes below predate the completed #5795 and #5821 runs. See [Harbor results for #5795](results-full-2026-12.md) and [DeepSWE Pier results for #5821](results-deepswe-2026-12.md). The Pier procedure appears at the end of this README.

This directory also contains earlier Harbor adapters and results. The tool-setup kit below is a separate experiment.

## Tool-setup eval kit

`run.sh` works through every model, harness, tool setup, task and run:

```sh
bash research/harness-bench/run.sh --models codex/gpt-6-luna,openai/gpt-6-sol \
  --harnesses pi,fiber --setups all-tools,bash-only,code-mode-only \
  --tasks install-token,ticket-refactor,fold-search,review-docs --runs 3 --out eval-results
```

The kit has been run live once, on one task; see [First live run](#first-live-run) for what it showed and what it did not test. The earlier results above are not results from this kit. Its tests use fakes and hand-written logs, and need no Docker, Harbor or pi: `python3 research/harness-bench/test_eval_kit.py`, `python3 research/harness-bench/test_eval_harnesses.py` and `python3 research/harness-bench/test_eval_tasks.py`.

The two variables of interest are **model** and **tool setup**; compare setups within a harness and task, across repeated runs. The four small task snapshots come from Fiber tickets: `install-token` (#6084, bug fix), `ticket-refactor` (#6382, refactor), `fold-search` (#6504, search-heavy documentation correction), and `review-docs` (#6485, multi-file edit). They contain the relevant files at the ticket's starting revision rather than a full Fiber checkout. Each visible check is separate from its hidden verifier; a visible pass stops follow-ups but does not guarantee a hidden pass.

- `--harnesses` takes a comma-separated list; without it both `pi` and `fiber` run. `--runs` defaults to 3; fewer than 3 finished runs cannot be compared reliably because they give too little evidence of run-to-run variation, and the summary marks them too few to compare.
- The providers are one table in `eval_kit.py`: `codex` (subscription login), `openai` (`OPENAI_API_KEY`) and `anthropic` (`ANTHROPIC_API_KEY`). A cell gets only its provider's key and may reach only its provider's API host. An argument that holds a key's value is refused, as is a Claude subscription token in `ANTHROPIC_API_KEY`.
- `eval_protocol.py` holds the stopping rule: at most 3 `Keep going.` turns, sent while the visible check's newest result is not a pass. Every task's check is the command `eval-check`, which prints `EVAL_CHECK: PASS` or `EVAL_CHECK: FAIL` on every exit. The line counts only from a call that runs `eval-check`: a shell command where it is a command, not an argument or quoted text. For a code mode script, Fiber's log records the script's inner calls, so the line counts only when one of them is a shell call that runs `eval-check`; a string given to `print` runs nothing. pi's session log is read only for the model's own calls and records no inner calls, so there a code mode script's quoted string counts by the shell rule, and `print("eval-check")` in a pi script ends the run. Where the quoted-string rule applies, a Lua script's long `[[...]]` string counts and a comment does not.
- `--out` holds one file per finished cell and `results.md`. A rerun skips finished cells and retries failed ones.

### Harnesses and tool setups

A cell is one Harbor trial (`harbor run -p <task copy> --agent eval_harbor:<agent>`). The kit refuses to start, naming what is missing, unless `docker` and `harbor` are on `PATH` and each harness has what it needs: for `fiber`, `FIBER_BIN_DIR` holding the static `fiber` and `fiber-keeper` built from this tree; for `codex/` models, the harness's own login on the host (`pi auth login openai-codex`, `fiber login codex`).

| Setup | pi 1.11.0, `settings.json` | Fiber |
|---|---|---|
| `all-tools` | none written: `read`, `bash`, `edit`, `write`, and code mode off, as pi ships | a fresh install: every first-party extension under `providers/` and `extensions/`, `codemode` included, and one setting, `reviewer.model`, set to the provider package's own `reviewer_model` with the provider prefix (`codex/gpt-6-luna`, `openai/gpt-6-luna`, `anthropic/claude-sonnet-5-5`), so the visible check's reviewer is on even when it is the model under test (`docs/permissions.md`, "The reviewer"; `docs/extensions.md`, "A fresh install") |
| `bash-only` | `{"defaultTools": ["bash"]}` | the `all-tools` install and settings, plus `tools_default` `"off"`, `tools.shell.mode` `"on"` and `tools.codemode.mode` `"off"` |
| `code-mode-only` | `{"defaultTools": ["+codemode"], "codemode": {"mode": "only"}}` | the `all-tools` install and settings, plus `tools_default` `"script_only"` |

Fiber's settings are tool modes in the container's global `config.json` (`docs/tools.md`, "Which tools the model sees"), with no extension, patch or hook. `tools_default` covers built-in tools only, so `bash-only` switches off the `codemode` extension's tool by name. In `code-mode-only`, `codemode` stays on and its scripts call the script-only built-ins.

pi's settings were confirmed in the package of the pinned version, `@earendil-works/pi-coding-agent@1.11.0`: `docs/settings.md`, "Tools" (`defaultTools`: plain names replace the defaults, `+name` adds; `codemode.mode: "only"` hides the other tools from the model), `docs/cli.md`, "Enable codemode" (`codemode` is off by default), and `docs/codemode.md`, "Call tools" (scripts still call the hidden tools).

An unsupported cell starts no container and is not a failure. `results.md` shows it as `unsupported` with the reason, with no counts, outside every pass count and mean.

**Declared tools** are read from what the harness logged, never from the settings above. A cell whose tools cannot be read says `unavailable`. A restricted cell that declared any other tool raises, so it is not saved as finished and a rerun tries it again.

- Fiber: the names in every `preamble_built` event's `tools`, "each tool as sent" (`docs/events.md`).
- pi: the session file's system messages (`toolsAdded`, `toolsRemoved`), taken at each model reply (`docs/session-format.md`). That is pi's active set, which in `only` mode still holds the hidden tools: pi drops their declarations from the request and writes them into the logged `codemode` prompt section (`dist/core/agent-session.js`, `dist/extensions/codemode/tool.js`). The kit takes the tools that section declares out of the set.

**Logins.** `openai` and `anthropic` keys come from `OPENAI_API_KEY` and `ANTHROPIC_API_KEY` for both harnesses, never from a stored credential. The key is uploaded as a file that the harness's command sources, so it is in no argument. For `codex`, pi gets an `auth.json` holding only the `openai-codex` entry, and Fiber the one stored `codex` credential and its label. The logins are removed from the container before the hidden tests run, and their values are withheld from every log kept under `--out`. Only the provider's API host is reachable while the agent runs, so a Codex token that needs refreshing cannot be refreshed there; neither that nor the effect of an in-container refresh on the host's login has been checked.

**Running and counting.** pi takes one `pi --print --mode json` process per turn, `--continue` after the first, with `PI_OFFLINE=1` and `--no-approve` so a task repository's own settings change nothing. Fiber takes `fiber ask`, then `fiber ask --resume <id>`, with the defaults plus the reviewer model the kit sets (see the `all-tools` row) and the setup's tool modes: the reviewer is on, so its model calls are in Fiber's requests and tokens. The kit names the reviewer because a package default equal to the session's model selects no reviewer, which left the visible check unable to run. Tool calls count the model's own calls, not the calls a script made. Input tokens are those neither read from nor written to the cache; cache writes are not reported.

### Adding a provider

Add one `Provider` row to `PROVIDERS` in `eval_kit.py`: the environment variable that holds its API key (or `None` for the harness's subscription login), its API host, and the model name each harness takes, with `{model}` standing for the name after the slash in `--models`. Each harness adapter must be able to log in to the new provider from that key: add its variable to `KEY_ENVS` in `eval_container.py` and to `KEY_ENV` in `eval_pi.py` and `eval_fiber.py`. A Claude subscription login is never used.

### Cost per cell

A cell is one model, harness, setup, task and run, so the number of cells is those five counts multiplied together. The first live run measured requests, input, cached and output tokens, tool calls, agent time and whether the agent ended done for five cells on one task, one run each, shown below. Its weekly OpenAI allowance reading, shown in whole percents, did not move across the first four cells or the rerun, so that run gives no allowance cost per cell.

### First live run

Task `install-token`, model `codex/gpt-6-luna`, one run per cell, kit at `dfadbbeb9898`, Linux with Docker and Harbor, pi 1.11.0, one Codex sign-in per harness kept only for evals. The Fiber cell was then rerun once at `1dce16a3191c` (Fiber 1.1.1), same task, model and setup. All five cells passed the hidden tests.

| Harness, setup | Input | Cached | Output | Requests | Tool calls | Agent time | Ended done |
|---|---|---|---|---|---|---|---|
| Fiber, all-tools (before t-2191) | 8,637 | 67,952 | 1,547 | 10 | 6 | 47 s | no, 3 keep-going turns |
| Fiber, all-tools (rerun, after t-2191) | 12,515 | 18,986 | 632 | 6 | 3 | 23.6 s | yes |
| pi, all-tools | 5,451 | 15,222 | 434 | 5 | 4 | 18.2 s | yes |
| pi, bash-only | 6,155 | 4,179 | 516 | 4 | 3 | 19.9 s | yes |
| pi, code-mode-only | 6,309 | 14,034 | 397 | 4 | 3 | 17.2 s | yes |

- The first Fiber cell is not comparable with pi's: no permission reviewer was selected, so the visible check was refused and the extra turns inflated its figures. t-2191 fixed this after the run. In the rerun the reviewer was asked once, about the visible check, and allowed it; there were no keep-going turns. Use the rerun as Fiber's figures and keep the first as the pre-fix run.
- Fiber's requests and tokens include its reviewer's model calls; pi has no reviewer. One run per cell is too few to compare the harnesses or setups.
- Neither the first four cells nor the rerun moved the weekly OpenAI allowance reading, which is shown in whole percents.
- The two Fiber setups `bash-only` and `code-mode-only` were not run, so they are not in this table.
- Container start-up and sign-in inside a container worked. The network limit was not itself tested, and neither was a token refresh inside a container.
- The earlier results above are not results from this kit.

### Reading the results

`results.md` has a row for each finished cell, then a summary line for each model, harness, setup and task. A summary line shows passes over finished runs, then each measure as mean (min-max) across those runs; `unavailable` means at least one run did not report it. The spread from min to max is how much the same cell varies between runs: when two lines' ranges overlap, do not read the difference between their means as an effect. A line marked `too few runs to compare` has fewer than 3 finished runs. Compare setups within one harness: pi and Fiber have different tool lists.

## Scope and selected tasks

The bullets below record the earlier two-task setup in issue #4697. The full-run scope for #5795 follows them.

The later comparison covers the two public tasks selected in issue #4697:

- `terminal-bench/regex-log`
- `datacurve/anko-typed-variable-bindings`

This work prepares Harbor only. It does not build a Pier adapter or run any task. The wider 30-task FrontierHarness Eval v1.0 run is later work, after Codex quota allows.

### Full Harbor run for #5795

This run covers the 21 Terminal-Bench tasks assigned to Harbor in FrontierHarness Eval v1.0. Each task runs three times per arm:

- `terminal-bench/build-cython-ext`
- `terminal-bench/chess-best-move`
- `terminal-bench/code-from-image`
- `terminal-bench/constraints-scheduling`
- `terminal-bench/db-wal-recovery`
- `terminal-bench/dna-insert`
- `terminal-bench/extract-elf`
- `terminal-bench/gcode-to-text`
- `terminal-bench/git-leak-recovery`
- `terminal-bench/kv-store-grpc`
- `terminal-bench/largest-eigenval`
- `terminal-bench/log-summary-date-ranges`
- `terminal-bench/merge-diff-arc-agi-task`
- `terminal-bench/modernize-scientific-stack`
- `terminal-bench/multi-source-data-merger`
- `terminal-bench/openssl-selfsigned-cert`
- `terminal-bench/polyglot-c-py`
- `terminal-bench/regex-log`
- `terminal-bench/sanitize-git-repo`
- `terminal-bench/sqlite-db-truncate`
- `terminal-bench/vulnerable-secret`

The list comes from `benchmark.json` in FrontierHarness Eval v1.0 at frozen reference `e837a70bd6beb4e72eeeda62dd06e3bd34f6cb63`. The nine DeepSWE tasks belong to #5821 and run through Pier, not these Harbor adapters.

## Pinned environment

| Component | Version or value |
|---|---|
| Harbor | `0.28.0` |
| uv | `0.13.13` |
| Python | `3.14.8` |
| Docker | `29.7.2` |
| Fiber base | `3d893a5a5c201362a6f93738b8f49e20c7cbbc43` |
| Fiber model | `codex/gpt-6-luna` |
| Model endpoint | `https://chatgpt.com/backend-api/codex` |

The Harbor version's options model was checked in its installed source. In Harbor v0.28.0, the built-in Codex agent defines `CodexOptions` in `harbor/agents/installed/codex.py:142-175` and assigns it as `options_model` at line 438. Harbor checks for a declared model in `harbor/server/options.py:36-42`, reports its absence in `harbor/cli/agents.py:81-85`, and calls `options_schema()` at lines 81-84. Config validation checks the model at `harbor/cli/config_validation.py:56-62`. The Fiber adapter declares the matching option fields and defaults. The isolated unit test checks that shape without importing Harbor.

## Fiber agent adapter

Harbor loads `research/harness-bench/fiber_agent.py` as `fiber_agent:FiberAgent`. The adapter sends the task instruction to the uploaded `/tmp/fiber-bin/fiber ask --model codex/gpt-6-luna -` and fails the Harbor run when Fiber exits unsuccessfully. It does not approve requests on a person's behalf. An escalation without a connected person blocks under Fiber's unattended escalation rule.

For the Fiber trial, the adapter performs a per-task copy of the host's stored codex entry (`$FIBER_HOME/credentials/codex/<label>`, label read from the host's global `config.json` at `providers."codex".credential`, with no default): `setup()` uploads that one host file with Harbor's `environment.upload_file` to the container staging path `/tmp/fiber-secrets/codex/<label>`, chowns it to the agent uid:gid and applies mode 600 through `environment.exec` as root, then moves it to the container's `~/.fiber/credentials/codex/<label>` at which `fiber ask` reads it (a move, never a symlink: Fiber refuses symlinked credentials). `setup()` also uploads the branch-built static `fiber` and `fiber-keeper` binaries from the `FIBER_BIN_DIR` dir to `/tmp/fiber-bin/` (mode 755 each) and calls that container path, so the trial tests this branch's tree; a missing or symlinked leaf refuses host-side, naming the dir and leaf, before any upload or exec. Setup uploads this tree's `providers/codex` dir from `FIBER_CODEX_EXTENSION_SRC` to `/tmp/fiber-ext/codex` with `environment.upload_dir` and installs it with the uploaded binary. Setup stages the container `config.json` naming the resolved label at `providers."codex".credential`, uploads the host `<fiber home>/config.json.upload` staging file to `/tmp/fiber-config/config.json`, and moves it to `~/.fiber/config.json` (mode 644), so the label never appears in a command, log, or error. Setup ends with the guarded repo-local git identity: when the exec cwd is inside a work tree it sets `user.name "bench"` and `user.email "bench@example.invalid"` there, otherwise it skips silently. Both arms start with that identity (the codex arm through `codex_agent:CodexBenchIdentity`, which runs the same helper after its parent setup), so neither arm spends turns on a missing git author identity. `run()` redirects the `fiber ask` event stream to `/tmp/fiber-events/events.jsonl` and downloads it to the host `events_output` path that `read_usage.py` reads, redirects ask's stderr to `/tmp/fiber-events/ask.stderr` and always downloads it beside the events output, and raises with the redacted last lines of that capture on a non-zero exit (the label replaced by a fixed marker). Setup prepares the container directories (mode 700), re-applies the copy modes, and refuses to start `fiber ask` until every uploaded entry verifies. `run()` opens with the allowlist probe (the uploaded binary's `--version` plus bash `/dev/tcp` HTTP HEAD replies from `chatgpt.com`, with `example.com` as the must-reply-empty control): the regex-log image has no python3, curl, or wget, so the probe uses only the already-present binary plus bash. The probe checks HTTP replies rather than bare connects because Harbor's egress sidecar transparently proxies every TCP connect, so a connect-only check succeeds for every host under any policy; only the reply bytes (an `HTTP/` reply from the allowlist host and an empty reply from the control host, judged without the exit code) isolate the agent network. Only there does the probe test the agent's real network: Harbor runs `setup()` under the agent environment baseline but applies the agent-phase network around `run()` (`harbor/trial/trial.py::_run_agent_phase` with `phase_policy=plan.agent_phase`). The copies die with their disposable container and change no image. Trial steps below stay pending.

The adapter does not log in, read credential contents, mount files, or change network settings. The owner must provide the existing Fiber subscription login locally before any trial. Keep credentials on the switchyard box; do not place them in this repository, a task image, or a hosted runtime. The per-task codex copy above is the only credential exposure the trial uses.

## Network and sandbox settings

Some Terminal-Bench tasks allow internet (regex-log does), so the trial enforces no-internet itself instead of relying on the task: each arm-task pair runs from a local task copy whose `task.toml` adds the `[agent]` phase override, allowlisting only that arm's model host during the agent phase (`network_mode = "allowlist"`, `allowed_hosts = ["chatgpt.com"]` for both arms today). Harbor v0.28.0 resolves that `[agent]` table as the agent-phase override (`harbor/models/task/config.py::AgentConfig`, extending `PhaseNetworkPolicyConfig`) and merges the explicit policy into the agent phase (`harbor/trial/network_policy.py::resolve_trial_network_plan`); setup and the verifier keep each task's own network because the copy changes no `[environment]` or `[verifier]` table. Do not add a wildcard, IP range, or other host. The exception is for Fiber's and Codex CLI's shared model service at `https://chatgpt.com/backend-api/codex`; it is not permission for ordinary task workloads to use the internet. Connectivity has not been checked.

Run both harnesses with their sandbox enabled first. If Docker's seccomp profile prevents Landlock inside the task container, run both harnesses with sandboxing disabled and record the reason. This parity check has not been run.

For the #5795 full run, skip the sandbox-on-first probe. That separate measurement belongs to [#4697](https://github.com/aakshintala/fiber/issues/4697). RULING-5795-1 requires both arms to run with the sandbox off; record that off/off parity in the full-run results.

## Token usage

`read_usage.py` reads Fiber's JSONL event log. It selects `usage_recorded` events, keeps the latest event for each `generation_id`, then sums `input`, `cache_read`, and `output` from the retained events. Missing or malformed token counts print as `unavailable`, not zero. Fiber defines one `usage_recorded` event per model call and the token fields in `docs/events.md:940-961`; the latest-per-generation fold is defined in `docs/events.md` under “Usage and notices.”

Run the reader on a saved event log with:

```sh
python3 research/harness-bench/read_usage.py PATH_TO_EVENTS.jsonl
```

The committed sample has two records for one generation, where the second corrects the first, plus one independent generation. Its expected output is:

```text
input: 32
cache_read: 5
output: 9
```

## Trial steps

The steps below document the earlier two-task trial. For #5795, use the full-run procedure below; it covers the 21 listed tasks with three samples per arm and checks quota before each cell.

Do not run these steps until the owner approves Harbor copying `~/.codex/auth.json` into each task container and completes the local logins. This change did not run a login, probe, or trial.

At trial time Harbor's built-in Codex agent copies ~/.codex/auth.json into each task container (mode 600). The copy goes away with the container. This behavior is in Harbor v0.28.0's `harbor/agents/installed/codex.py`.

1. [pending the owner's answer on the auth.json copy (yard console, from surveyor) and the owner's Codex logins] Log in locally with `fiber login codex` and `codex login`.
2. [pending the owner's answer on the auth.json copy (yard console, from surveyor) and the owner's Codex logins] Download each registry task once, then materialize one local task copy per arm-task pair with the `[agent]` override (the trial-time scheme in `run_trials.sh`):

   ```sh
   base=/tmp/fiber-4695-tasks
   "$HOME/.local/bin/harbor" task download terminal-bench/regex-log -o "$base/registry" --overwrite
   "$HOME/.local/bin/harbor" task download datacurve/anko-typed-variable-bindings -o "$base/registry" --overwrite
   ```

   then per pair copy `$base/registry/<task>` to `$base/<task>-<arm>`, add the `[agent]` override allowlisting only that arm's host, and run `harbor run -p <copy> --agent <arm-agent>`.
3. [pending the owner's answer on the auth.json copy (yard console, from surveyor) and the owner's Codex logins] Dry-run one arm-task pair per arm: the adapter's HTTP HEAD probe must see an `HTTP/` reply from `chatgpt.com` and an empty reply from `example.com`, and abort otherwise before any model call. The dry run also catches a step-level `[agent]` shadow, since the probe's control reply aborts before any model call.
4. [pending the owner's answer on the auth.json copy (yard console, from surveyor) and the owner's Codex logins] From the repository root, run `bash research/harness-bench/run_trials.sh` to run both tasks through Fiber and Harbor's built-in Codex agent, one `harbor run -p <copy>` per arm-task pair against a local copy whose `task.toml` carries that arm's `[agent]` override. The script sets no `[environment]`/`[verifier]` network key and passes no environment/verifier/`--allow-agent-host` flag, so setup and the verifier keep each task's own network.
5. [pending the owner's answer on the auth.json copy (yard console, from surveyor) and the owner's Codex logins] After each complete trial, record its pass or fail result, token counts, wall time, and arm-task allowlist in the tables below. For Fiber's token counts, run `python3 research/harness-bench/read_usage.py PATH_TO_EVENTS.jsonl`. Do not infer results from incomplete runs.

### Full run for #5795

After the required local logins and a live quota check, switchyard runs `bash research/harness-bench/run_trials.sh`. Set `BENCH_QUOTA_BIN` to the quota script before starting. The runner creates `expected-cells.tsv` for the 126 expected cells and checks quota before every pending Harbor cell. A successful cell is removed from the manifest, so a rerun skips completed cells. At 39% or lower it exits 75 (`EX_TEMPFAIL`) with the remaining manifest retained. A missing or unparsable Weekly line, or a failed quota command, exits nonzero with the remaining manifest retained. Run both arms with the sandbox off. Do not publish a cross-arm comparison until all 126 cells have terminal records.

Note for switchyard's Codex steps: Harbor's built-in codex arm uploads `auth.json` only when `CODEX_FORCE_AUTH_JSON=1` or `CODEX_AUTH_JSON_PATH` is set (`harbor/agents/installed/codex.py:2158-2159`), so set one of them when running the Codex steps in `run_trials.sh`.

The trial runner uses Harbor v0.28.0's `harbor task download -o`, `harbor run -p`, and `--agent` options (`harbor/cli/tasks.py::download`, `harbor/cli/jobs.py::start`, `harbor/cli/main.py::run` alias for `harbor job start`), as defined in the installed Harbor source.

The agent import path syntax is documented by Harbor's `harbor/cli/agents.py:48-53`; trial configuration is read from Harbor's `harbor/cli/trials.py:76-83`. These source references describe the installed Harbor v0.28.0 implementation. No Harbor command, probe, or trial was run while preparing this README.

## Results

All results remain pending owner card `1207-sur-d8ac`. Empty cells are intentional; this change has no measurements.

### Fiber through Harbor

| Task | Allowlist | Pass or fail | Input tokens | Cached input tokens | Output tokens | Wall time |
|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | `chatgpt.com` | pending | pending | pending | pending | pending |
| `datacurve/anko-typed-variable-bindings` | `chatgpt.com` | pending | pending | pending | pending | pending |

### Codex CLI through Harbor

| Task | Allowlist | Pass or fail | Input tokens | Cached input tokens | Output tokens | Wall time |
|---|---|---|---|---|---|---|
| `terminal-bench/regex-log` | `chatgpt.com` | pending | pending | pending | pending | pending |
| `datacurve/anko-typed-variable-bindings` | `chatgpt.com` | pending | pending | pending | pending | pending |

## Pier run for #5821

The #5821 comparison runs the 9 DeepSWE tasks through Pier 0.3.1. Each cell uses the pinned task directory under `$HOME/src/ref/deep-swe/tasks`; Pier reads its image from that task's `task.toml`. The completed results are in [DeepSWE results for #5821](results-deepswe-2026-12.md).

Run the 54 cells from the repository root with the existing local Codex subscription login. Do not use API keys or Runta:

```sh
BENCH_QUOTA_BIN="$HOME/.agents/bin/quota" \
DEEPSWE_TASKS_DIR="$HOME/src/ref/deep-swe/tasks" \
bash research/harness-bench/run_pier_trials.sh
```

Both arms run with the sandbox off. Task and verifier commands have no internet; Pier lets only the agent reach `chatgpt.com` through its filtered proxy. The runner checks the quota before each pending cell. At 39% or lower, it exits 75 and keeps the expected-cell manifest so the run can resume. It moves incomplete attempts aside and counts a cell only when it has one terminal verifier result.
