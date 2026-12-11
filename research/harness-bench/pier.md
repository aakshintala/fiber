# Pier adapter contract for #5821

Pinned source: `datacurve-pier==0.3.1`, the `PIER_PIN` that FrontierHarness
Eval v1.0 installs at its frozen reference `e837a70b`
(`skills/frontierharness-eval/scripts/provision-golden-checkpoint.sh`,
`PIER_PIN="datacurve-pier==0.3.1"`; `pier --version` and
`pier run --help` are asserted in the same script). The wheel is public on
PyPI: `pip download datacurve-pier==0.3.1 --no-deps`. All `pier/...` paths
below are inside that wheel. Task and scoring references are the same
checkout (`benchmark.json`, `skills/frontierharness-eval/scripts/`).

## How an adapter is registered

Pier resolves the agent in `pier/agents/factory.py::AgentFactory`.
A builtin name (`pier/models/agent/name.py::AgentName`: `oracle`, `nop`,
`codex`, `claude-code`, `cursor-cli`, `gemini-cli`, `mini-swe-agent`,
`opencode`, ...) is taken only when `config.name` is a member of
`AgentName.values()`; any other name is rejected. A custom adapter is
registered by import path instead
(`AgentFactory.create_agent_from_import_path`, format
`'module.path:ClassName'`): the module must be importable in the process
that runs `pier` (install the adapter package or put it on `PYTHONPATH`).

The CLI is `pier run -p <task/dir> --agent-import-path <module:Class>
-m <model> --jobs-dir <dir>` (`pier/cli/jobs.py`: `-p/--path` is "Path to
a local task or dataset directory", `--agent-import-path` is "Import path
for custom agent"). Per-model runs repeat `-m`; agent kwargs and
environment arrive as `--ak key=value` and `--ae KEY=VALUE`
(`AgentConfig`: `name`, `import_path`, `model_name`, `kwargs`, `env`;
`factory.py::create_agent_from_config` prefers a valid builtin name,
else the import path). `-m codex/gpt-6-luna` splits into provider `codex`
and model `gpt-6-luna` for `AgentInfo.model_info`
(`pier/agents/base.py::BaseAgent._init_model_info`).

## What an adapter is given

`pier/agents/base.py::BaseAgent` is the whole contract:

- `name()` (static) and `version()` identify the arm in `AgentInfo`.
- `setup(environment)` runs once before the agent starts: upload
  credentials and binaries, write configs, set the repo-local git identity.
  `run(instruction, environment, context)` runs the task instruction and
  must populate `context` as the agent executes (a timeout still leaves a
  result). Pier passes `mcp_servers` and `skills_dir` from the task; only
  the oracle agent additionally receives `task_dir`, `trial_paths` and
  `agent_timeout_sec` (`pier/trial/execution.py::_create_agent`).
- The `BaseEnvironment` seam is `exec` (runs as `default_user` unless a
  `user` is passed), `upload_file`, `upload_dir` and `download_file`
  (`pier/environments/base.py`); exec commands are recorded, so an unknown
  command fails a fake the way `test_fiber_agent.py::FakeEnvironment`
  requires.
- `network_allowlist()` returns a `NetworkAllowlist` of exact or
  leading-dot domains (`pier/models/agent/network.py`); Pier feeds it to
  environment creation (`execution.py`: `network_allowlist=
  agent.network_allowlist()`).
- `install_spec()` optionally adds build-time installs, supported only for
  Dockerfile or prebuilt-image tasks, never compose tasks. Leave
  `SUPPORTS_ATIF` false (no trajectory format is owed) and
  `SUPPORTS_WINDOWS` false (DeepSWE tasks are Linux).

## What an adapter must return

Each trial dir under `--jobs-dir` holds `result.json`, the `TrialResult`
(`pier/models/trial/paths.py::TrialPaths.result_path`; host layout
`trial_dir/{agent,verifier,artifacts}/config.json/results.json/
trial.log`). The fields the run consumes:

- `agent_info`: name, version, `model_info` (provider + model).
- `agent_result`, an `AgentContext`
  (`pier/models/agent/context.py`): `n_input_tokens` (input including
  cache), `n_cache_tokens`, `n_output_tokens`, optional `cost_usd`, plus
  `peak_context_tokens`, `summarization_count`, `n_agent_steps`. The FHE
  scorer reads exactly these token fields and `agent_info`
  (`skills/frontierharness-eval/scripts/calculate-cost.py`: `usage()`
  over the result, `extract_usage_totals()` over the `agent/` dir as
  fallback, price via the frozen table, else the agent-reported cost).
- `verifier_result.rewards`: the scorer takes `rewards["reward"]`
  (else the mean of the values); `reward >= 1` with observed evidence is
  success, anything observed below is failure, anything else is
  `infra_invalid`. Verifier reward text lives at `/logs/verifier/
  reward.{txt,json}` (`EnvironmentPaths`).
- Timings (`environment_setup`, `agent_setup`, `agent_execution`,
  `verifier`) and `exception_info`; a nonzero agent exit must raise so the
  trial records infrastructure failure, never a wrong answer.

Token-fold precedent stays `read_usage.py`: latest event per
`generation_id`, missing counts print `unavailable`.

## How no-internet and sandbox-off are set

DeepSWE tasks declare `[agent] network_mode = "no-network"` (and the
verifier the same), e.g.
`tasks/arktype-json-schema-refs-dependencies/task.toml`
(`schema_version = "1.3"`, prebuilt `docker_image`, `timeout_sec`,
`base_commit_hash` pinning the repo revision, `artifacts =
["/logs/artifacts/model.patch"]`). Pier 0.3.1 rejects `allowlist` and
`allowed_hosts` at parse time (`pier/models/task/config.py`:
"allowlist ... is not supported by pier yet"), so the Harbor trick of a
local task copy with an `[agent]` allowlist override does not exist here.

Instead the adapter returns `NetworkAllowlist(domains=["chatgpt.com"])`
and Pier's Docker environment builds a filtered egress-proxy sidecar when
the task disallows internet but the allowlist is non-empty; the proxy env
is merged into agent setup/run commands only, never verifier or task
commands (`pier/environments/docker/docker.py::_prepare_egress_proxy_
compose`, `agent_process_env`). Both arms share `chatgpt.com` today, the
same host the Harbor run allowlists.

Pier has no trial-level sandbox switch (`--agent`/`--env` options carry
none). Sandbox-off is adapter-level, identical to the Harbor precedent:
Codex CLI runs with Pier's own hardcoded
`--dangerously-bypass-approvals-and-sandbox`
(`pier/agents/installed/codex.py::Codex` run command, same flag Harbor
hardcodes), and Fiber
passes no sandbox flag or config (`sandbox.enabled` defaults off) while
running its shipped permission reviewer. Auth follows the installed
agents: Codex uploads `auth.json` when `CODEX_AUTH_JSON_PATH` or
`CODEX_FORCE_AUTH_JSON` is set (`codex.py::_resolve_auth_json_path`,
remote `/tmp/codex-secrets/auth.json` linked into `CODEX_HOME`); Fiber
uploads the stored `$FIBER_HOME/credentials/codex/<label>` entry plus the
staged `config.json` naming its label, exactly as
`research/harness-bench/fiber_agent.py` does. Pier sets no git identity
itself, so both adapters run the shared guarded helper (repo-local
`bench` identity when the exec cwd is in a work tree, silent skip
otherwise) in `setup()` before the agent starts, the way
`codex_agent:CodexBenchIdentity` does for Harbor.
