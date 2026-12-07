#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export PATH="$HOME/.local/bin:$PATH"
export PYTHONPATH="$repo_root/research/harness-bench${PYTHONPATH:+:$PYTHONPATH}"

harbor="$HOME/.local/bin/harbor"
allowlist_config=$(mktemp "${TMPDIR:-/tmp}/fiber-harness-bench-allowlist.XXXXXX")
trap 'rm -f "$allowlist_config"' EXIT

cat >"$allowlist_config" <<'YAML'
agent:
  extra_allowed_hosts:
    - chatgpt.com
YAML

# Harbor's built-in codex agent uses its default ~/.codex/auth.json path.
"$harbor" run --agent fiber_agent:FiberAgent --task terminal-bench/regex-log --config "$allowlist_config"
"$harbor" run --agent fiber_agent:FiberAgent --task datacurve/anko-typed-variable-bindings --config "$allowlist_config"
"$harbor" run --agent codex --task terminal-bench/regex-log --config "$allowlist_config"
"$harbor" run --agent codex --task datacurve/anko-typed-variable-bindings --config "$allowlist_config"
