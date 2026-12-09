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
  "terminal-bench/build-cython-ext"
  "terminal-bench/chess-best-move"
  "terminal-bench/code-from-image"
  "terminal-bench/constraints-scheduling"
  "terminal-bench/db-wal-recovery"
  "terminal-bench/dna-insert"
  "terminal-bench/extract-elf"
  "terminal-bench/gcode-to-text"
  "terminal-bench/git-leak-recovery"
  "terminal-bench/kv-store-grpc"
  "terminal-bench/largest-eigenval"
  "terminal-bench/log-summary-date-ranges"
  "terminal-bench/merge-diff-arc-agi-task"
  "terminal-bench/modernize-scientific-stack"
  "terminal-bench/multi-source-data-merger"
  "terminal-bench/openssl-selfsigned-cert"
  "terminal-bench/polyglot-c-py"
  "terminal-bench/regex-log"
  "terminal-bench/sanitize-git-repo"
  "terminal-bench/sqlite-db-truncate"
  "terminal-bench/vulnerable-secret"
)

samples=(1 2 3)
# The manifest contains cells that have not completed. Successful cells are
# removed, so a later invocation resumes without repeating their model calls.
manifest="$base/expected-cells.tsv"
if [[ ! -f "$manifest" ]]; then
  for task in "${tasks[@]}"; do
    for sample in "${samples[@]}"; do
      printf '%s\tfiber\t%s\n' "$task" "$sample" >> "$manifest"
      printf '%s\tcodex\t%s\n' "$task" "$sample" >> "$manifest"
    done
  done
fi
for task in "${tasks[@]}"; do
  "$harbor" task download "$task" -o "$registry" --overwrite
done

quota_guard() {
  local quota_output line weekly_percent=""

  if ! quota_output=$(bash "${BENCH_QUOTA_BIN:?BENCH_QUOTA_BIN must name the quota tool}" 2>&1); then
    printf 'quota guard: quota command failed: %s\n' "$quota_output" >&2
    return 1
  fi

  while IFS= read -r line; do
    case "$line" in
      codex*Weekly*)
        if [[ "$line" =~ Weekly[[:space:]]+([0-9]+)% ]]; then
          weekly_percent="${BASH_REMATCH[1]}"
        else
          printf 'quota guard: Weekly quota is not an integer percentage: %s\n' "$line" >&2
          return 1
        fi
        ;;
    esac
  done <<< "$quota_output"

  if [[ -z "$weekly_percent" ]]; then
    printf 'quota guard: no codex Weekly quota line; refusing to start a cell\n' >&2
    return 1
  fi
  if (( 10#$weekly_percent < 40 )); then
    printf 'quota guard: Codex weekly quota is %s%%; stopping below 40%%\n' "$weekly_percent" >&2
    return 2
  fi
}

remove_completed_cell() {
  local task="$1"
  local arm="$2"
  local sample="$3"
  local next_manifest

  next_manifest=$(mktemp "$base/expected-cells.XXXXXX")
  awk -F '\t' -v completed_task="$task" -v completed_arm="$arm" -v completed_sample="$sample" \
    '!($1 == completed_task && $2 == completed_arm && $3 == completed_sample)' \
    "$manifest" > "$next_manifest"
  mv -- "$next_manifest" "$manifest"
}

run_pair() {
  local task="$1"
  local agent="$2"
  local host="$3"
  local arm="$4"
  local sample="$5"
  local short="${task##*/}"
  local copy="$base/$short-$arm-$sample"
  local jobs_dir="$base/jobs/$short-$arm-$sample"
  local events_path="$jobs_dir/events.jsonl"
  local quota_status
  local cell="$task"$'\t'"$arm"$'\t'"$sample"

  if ! grep -Fqx -- "$cell" "$manifest"; then
    return 0
  fi

  if quota_guard; then
    :
  else
    quota_status=$?
    if [[ "$quota_status" == 2 ]]; then
      printf 'quota guard: expected-cell manifest retained at %s\n' "$manifest" >&2
      exit 75
    fi
    printf 'quota guard: refusing cell; expected-cell manifest retained at %s\n' "$manifest" >&2
    exit "$quota_status"
  fi

  rm -rf "$copy"
  cp -r "$registry/$short" "$copy"
  add_agent_allowlist "$copy/task.toml" "$host"
  case "$arm" in
    fiber)
      "$harbor" run \
        -p "$copy" \
        --agent "$agent" \
        --yes \
        --jobs-dir "$jobs_dir" \
        --ak "events_output=$events_path"
      ;;
    codex)
      "$harbor" run \
        -p "$copy" \
        --agent "$agent" \
        --yes \
        --jobs-dir "$jobs_dir" \
        -m openai/gpt-6-luna
      ;;
  esac
  remove_completed_cell "$task" "$arm" "$sample"
}

for task in "${tasks[@]}"; do
  for sample in "${samples[@]}"; do
    run_pair "$task" "fiber_agent:FiberAgent" "$fiber_host" "fiber" "$sample"
    run_pair "$task" "codex_agent:CodexBenchIdentity" "$codex_host" "codex" "$sample"
  done
done
