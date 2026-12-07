#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export PATH="$HOME/.local/bin:$PATH"
export PYTHONPATH="$repo_root/research/harness-bench${PYTHONPATH:+:$PYTHONPATH}"

harbor="$HOME/.local/bin/harbor"

# Harbor's built-in codex agent uses its default ~/.codex/auth.json path.
"$harbor" run --agent fiber_agent:FiberAgent --task terminal-bench/regex-log --allow-agent-host chatgpt.com
"$harbor" run --agent fiber_agent:FiberAgent --task datacurve/anko-typed-variable-bindings --allow-agent-host chatgpt.com
"$harbor" run --agent codex --task terminal-bench/regex-log --allow-agent-host chatgpt.com
"$harbor" run --agent codex --task datacurve/anko-typed-variable-bindings --allow-agent-host chatgpt.com
