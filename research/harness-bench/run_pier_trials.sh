#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export PATH="$HOME/.local/bin:$PATH"
export PYTHONPATH="$repo_root/research/harness-bench${PYTHONPATH:+:$PYTHONPATH}"

base="${TMPDIR:-/tmp}/fiber-5821-pier"
manifest="$base/expected-cells.tsv"
attempts_dir="$base/attempts"
tasks_dir="${DEEPSWE_TASKS_DIR:-$HOME/src/ref/deep-swe/tasks}"
pier="${BENCH_PIER_BIN:-$HOME/.local/bin/pier}"

# These IDs and revisions come from FrontierHarness Eval v1.0's benchmark.json.
tasks=(
  "datacurve/anko-typed-variable-bindings"
  "datacurve/arktype-json-schema-refs-dependencies"
  "datacurve/expr-try-catch-errors"
  "datacurve/fastapi-deprecation-response-headers"
  "datacurve/httpx-multipart-response-parsing"
  "datacurve/katex-multicolumn-array-spans"
  "datacurve/meriyah-explicit-resource-declarations"
  "datacurve/python-statemachine-state-data-scoping"
  "datacurve/scc-bounded-memory-spilling"
)
samples=(1 2 3)

mkdir -p "$base" "$attempts_dir"
if [[ ! -x "$pier" ]]; then
  printf 'Pier executable is missing or not executable: %s\n' "$pier" >&2
  exit 1
fi

# Keep one fingerprint per task so every sample uses the same task revision.
checksums="$base/task-checksums.tsv"
checksum_tmp="$base/task-checksums.tsv.tmp"
: > "$checksum_tmp"
for task in "${tasks[@]}"; do
  task_dir="$tasks_dir/${task##*/}"
  if [[ ! -f "$task_dir/task.toml" || ! -f "$task_dir/instruction.md" \
    || ! -d "$task_dir/environment" || ! -f "$task_dir/tests/test.sh" ]]; then
    printf 'Pier task is missing task.toml, instruction.md, environment/, or tests/test.sh: %s\n' \
      "$task_dir" >&2
    exit 1
  fi
  python3 - "$task" "$task_dir" <<'PY' >> "$checksum_tmp"
import hashlib
import sys
from pathlib import Path

task, root = sys.argv[1], Path(sys.argv[2])
digest = hashlib.sha256()
for path in sorted(p for p in root.rglob("*") if p.is_file()):
    relative = path.relative_to(root).as_posix().encode()
    digest.update(len(relative).to_bytes(8, "big"))
    digest.update(relative)
    content = path.read_bytes()
    digest.update(len(content).to_bytes(8, "big"))
    digest.update(content)
print(f"{task}\t{digest.hexdigest()}")
PY
done
if [[ -f "$checksums" ]] && ! cmp -s "$checksums" "$checksum_tmp"; then
  printf 'task checksums changed since this run started; refusing to mix revisions\n' >&2
  rm -f "$checksum_tmp"
  exit 1
fi
mv -- "$checksum_tmp" "$checksums"

if [[ ! -f "$manifest" ]]; then
  for task in "${tasks[@]}"; do
    for sample in "${samples[@]}"; do
      printf '%s\tfiber\t%s\n' "$task" "$sample" >> "$manifest"
      printf '%s\tcodex\t%s\n' "$task" "$sample" >> "$manifest"
    done
  done
fi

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

has_terminal_result() {
  python3 - "$1" <<'PY'
import json
import sys
from pathlib import Path

root = Path(sys.argv[1])
results = list(root.rglob("result.json")) if root.exists() else []
terminal_count = 0
for path in results:
    try:
        result = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, json.JSONDecodeError):
        continue
    verifier = result.get("verifier_result")
    if isinstance(verifier, dict) and isinstance(verifier.get("rewards"), dict):
        terminal_count += 1
raise SystemExit(0 if terminal_count == 1 else 1)
PY
}

remove_completed_cell() {
  local task="$1" arm="$2" sample="$3"
  local next_manifest="$base/expected-cells.next"
  awk -F '\t' -v completed_task="$task" -v completed_arm="$arm" -v completed_sample="$sample" \
    '!($1 == completed_task && $2 == completed_arm && $3 == completed_sample)' \
    "$manifest" > "$next_manifest"
  mv -- "$next_manifest" "$manifest"
}

run_cell() {
  local task="$1" arm="$2" sample="$3"
  local short="${task##*/}"
  local cell="$short-$arm-$sample"
  local task_dir="$tasks_dir/$short"
  local jobs_dir="$base/jobs/$cell"
  local agent model status attempt
  local -a pier_env
  local pending="$task"$'\t'"$arm"$'\t'"$sample"

  if ! grep -Fqx -- "$pending" "$manifest"; then
    return 0
  fi
  if has_terminal_result "$jobs_dir"; then
    remove_completed_cell "$task" "$arm" "$sample"
    return 0
  fi

  if quota_guard; then
    :
  else
    status=$?
    if [[ "$status" == 2 ]]; then
      printf 'quota guard: expected-cell manifest retained at %s\n' "$manifest" >&2
      exit 75
    fi
    printf 'quota guard: refusing cell; expected-cell manifest retained at %s\n' "$manifest" >&2
    exit "$status"
  fi

  case "$arm" in
    fiber)
      agent="pier_fiber_agent:PierFiberAgent"
      model="codex/gpt-6-luna"
      pier_env=(
        --ae "FIBER_HOME=${FIBER_HOME:-$HOME/.fiber}"
        --ae "FIBER_BIN_DIR=${FIBER_BIN_DIR:-$repo_root/target/x86_64-unknown-linux-musl/release}"
        --ae "FIBER_CODEX_EXTENSION_SRC=${FIBER_CODEX_EXTENSION_SRC:-$repo_root/providers/codex}"
      )
      ;;
    codex)
      agent="pier_codex_agent:PierCodexAgent"
      model="openai/gpt-6-luna"
      pier_env=(--ae "CODEX_AUTH_JSON_PATH=${CODEX_AUTH_JSON_PATH:-$HOME/.codex/auth.json}")
      ;;
    *)
      printf 'unknown arm: %s\n' "$arm" >&2
      exit 2
      ;;
  esac

  if [[ -e "$jobs_dir" ]]; then
    attempt=1
    while [[ -e "$attempts_dir/$cell-$attempt" ]]; do
      attempt=$((attempt + 1))
    done
    mv -- "$jobs_dir" "$attempts_dir/$cell-$attempt"
  fi
  mkdir -p "$(dirname -- "$jobs_dir")"
  if "$pier" run \
    -p "$task_dir" \
    --agent-import-path "$agent" \
    -m "$model" \
    --jobs-dir "$jobs_dir" \
    "${pier_env[@]}"; then
    if has_terminal_result "$jobs_dir"; then
      remove_completed_cell "$task" "$arm" "$sample"
      return 0
    fi
    printf 'Pier cell %s exited successfully without a terminal verifier result\n' "$cell" >&2
    status=1
  else
    status=$?
    if has_terminal_result "$jobs_dir"; then
      remove_completed_cell "$task" "$arm" "$sample"
      return 0
    fi
  fi

  attempt=1
  while [[ -e "$attempts_dir/$cell-$attempt" ]]; do
    attempt=$((attempt + 1))
  done
  if [[ -e "$jobs_dir" ]]; then
    mv -- "$jobs_dir" "$attempts_dir/$cell-$attempt"
  fi
  printf 'Pier cell %s did not complete; attempt retained at %s/%s-%s\n' \
    "$cell" "$attempts_dir" "$cell" "$attempt" >&2
  exit "$status"
}

for task in "${tasks[@]}"; do
  for sample in "${samples[@]}"; do
    run_cell "$task" fiber "$sample"
    run_cell "$task" codex "$sample"
  done
done

if [[ -s "$manifest" ]]; then
  printf 'Pier run ended with pending cells in %s\n' "$manifest" >&2
  exit 1
fi
printf 'Pier run: all 54 cells have terminal verifier results\n'
