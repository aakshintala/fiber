#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export PATH="$HOME/.local/bin:$PATH"
export PYTHONPATH="$repo_root/research/harness-bench${PYTHONPATH:+:$PYTHONPATH}"

harbor="$HOME/.local/bin/harbor"

# Per-arm model host allowlisted during the agent phase only. Both arms
# share chatgpt.com today; when pi and FreeHand join, each arm's entry
# becomes its own provider host and nothing else.
fiber_host="chatgpt.com"
codex_host="chatgpt.com"

base="${TMPDIR:-/tmp}/fiber-4695-tasks"
registry="$base/registry"
mkdir -p "$registry"

# Add the [agent] phase override to a local task copy: a network allowlist
# holding only this arm's host. Merges into the table when the registry
# task.toml already defines [agent]; otherwise inserts the table before
# the first existing table header, never after a [[...]] array element.
add_agent_allowlist() {
  python3 - "$1" "$2" <<'EOF'
import re
import sys

path, host = sys.argv[1], sys.argv[2]
with open(path, encoding="utf-8") as handle:
    lines = handle.read().splitlines()

agent_header = re.compile(r"\s*\[agent\]\s*(?:#.*)?$")
network_key = re.compile(r"\s*(network_mode|allowed_hosts)\s*=")
any_header = re.compile(r"\s*\[")

override = ['network_mode = "allowlist"', 'allowed_hosts = ["' + host + '"]']

at = next((i for i, line in enumerate(lines) if agent_header.match(line)), None)
if at is not None:
    end = next(
        (i for i in range(at + 1, len(lines)) if any_header.match(lines[i])),
        len(lines),
    )
    body = [line for line in lines[at + 1 : end] if not network_key.match(line)]
    lines[at + 1 : end] = body + override
else:
    first = next(
        (i for i, line in enumerate(lines) if any_header.match(lines[i])),
        len(lines),
    )
    block = ["[agent]", *override, ""]
    if first > 0 and lines[first - 1].strip() != "":
        block = ["", *block]
    lines[first:first] = block

with open(path, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines) + "\n")
EOF
}

tasks=(
  "terminal-bench/regex-log"
  "datacurve/anko-typed-variable-bindings"
)

for task in "${tasks[@]}"; do
  "$harbor" task download "$task" -o "$registry" --overwrite
done

run_pair() {
  local task="$1"
  local agent="$2"
  local host="$3"
  local arm="$4"
  local short="${task##*/}"
  local copy="$base/$short-$arm"
  rm -rf "$copy"
  cp -r "$registry/$short" "$copy"
  add_agent_allowlist "$copy/task.toml" "$host"
  "$harbor" run -p "$copy" --agent "$agent"
}

for task in "${tasks[@]}"; do
  run_pair "$task" "fiber_agent:FiberAgent" "$fiber_host" "fiber"
  run_pair "$task" "codex_agent:CodexBenchIdentity" "$codex_host" "codex"
done
