#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
export BENCH_TEST_REPO_ROOT="$repo_root"
test_root=$(mktemp -d "${TMPDIR:-/tmp}/fiber-5821-pier-trials.XXXXXX")
trap 'rm -rf "$test_root"' EXIT

cat > "$test_root/quota" <<'QUOTA'
#!/usr/bin/env bash
set -euo pipefail
count=0
if [[ -f "$BENCH_QUOTA_COUNT" ]]; then
  count=$(<"$BENCH_QUOTA_COUNT")
fi
count=$((count + 1))
printf '%s\n' "$count" > "$BENCH_QUOTA_COUNT"
if [[ "${BENCH_QUOTA_STOP_AT:-}" == "$count" ]]; then
  percent=39
else
  percent="${BENCH_QUOTA_PASS_PERCENT:-40}"
fi
printf 'codex [healthy]: Weekly %s%% (Resets in 6d)\n' "$percent"
QUOTA

cat > "$test_root/pier" <<'PIER'
#!/usr/bin/env bash
set -euo pipefail
[[ "$1" == run ]]
shift

task=
agent=
model=
jobs=
agent_envs=()
while (($#)); do
  case "$1" in
    -p) task="$2"; shift 2 ;;
    --agent-import-path) agent="$2"; shift 2 ;;
    -m) model="$2"; shift 2 ;;
    --jobs-dir) jobs="$2"; shift 2 ;;
    --ae) agent_envs+=("$2"); shift 2 ;;
    *) printf 'unexpected pier argument: %s\n' "$1" >&2; exit 2 ;;
  esac
done
[[ -f "$task/task.toml" ]]
[[ -n "$agent" && -n "$model" && -n "$jobs" ]]
case "$agent:$model" in
  pier_fiber_agent:PierFiberAgent:codex/gpt-6-luna)
    [[ "${#agent_envs[@]}" == 3 ]]
    [[ "${agent_envs[0]}" == FIBER_HOME=* ]]
    [[ "${agent_envs[1]}" == \
      "FIBER_BIN_DIR=$BENCH_TEST_REPO_ROOT/target/x86_64-unknown-linux-musl/release" ]]
    [[ "${agent_envs[2]}" == FIBER_CODEX_EXTENSION_SRC=* ]]
    ;;
  pier_codex_agent:PierCodexAgent:openai/gpt-6-luna)
    [[ "${#agent_envs[@]}" == 1 ]]
    [[ "${agent_envs[0]}" == CODEX_AUTH_JSON_PATH=* ]]
    ;;
  *) printf 'wrong adapter or model: %s %s\n' "$agent" "$model" >&2; exit 1 ;;
esac
printf '%s|%s|%s|%s\n' "${task##*/}" "$agent" "$model" "$jobs" >> "$BENCH_PIER_RUNS"
mkdir -p "$jobs/trial-1"
if [[ "${BENCH_PIER_FAIL_ONCE:-}" == "${task##*/}" && ! -e "$BENCH_PIER_FAILED" ]]; then
  : > "$BENCH_PIER_FAILED"
  printf '{"partial":true}\n' > "$jobs/trial-1/result.json"
  exit 7
fi
printf '{"verifier_result":{"rewards":{"reward":1}}}\n' > "$jobs/trial-1/result.json"
if [[ "${BENCH_PIER_EXIT_AFTER_TERMINAL_ONCE:-}" == "${task##*/}" && ! -e "$BENCH_PIER_TERMINAL_EXITED" ]]; then
  : > "$BENCH_PIER_TERMINAL_EXITED"
  printf '{"job":true}\n' > "$jobs/result.json"
  exit 7
fi
PIER
chmod 755 "$test_root/quota" "$test_root/pier"

export HOME="$test_root/home"
export DEEPSWE_TASKS_DIR="$test_root/tasks"
export TMPDIR="$test_root/tmp"
test_run_dir="$test_root/tmp/fiber-5821-pier"
export BENCH_QUOTA_BIN="$test_root/quota"
export BENCH_QUOTA_COUNT="$test_root/quota-count"
export BENCH_PIER_BIN="$test_root/pier"
export BENCH_PIER_RUNS="$test_root/pier-runs"
export BENCH_PIER_FAILED="$test_root/pier-failed"
export BENCH_PIER_TERMINAL_EXITED="$test_root/pier-terminal-exited"
mkdir -p "$HOME/.local/bin" "$TMPDIR" "$DEEPSWE_TASKS_DIR"
: > "$BENCH_PIER_RUNS"

for task in \
  anko-typed-variable-bindings \
  arktype-json-schema-refs-dependencies \
  expr-try-catch-errors \
  fastapi-deprecation-response-headers \
  httpx-multipart-response-parsing \
  katex-multicolumn-array-spans \
  meriyah-explicit-resource-declarations \
  python-statemachine-state-data-scoping \
  scc-bounded-memory-spilling; do
  mkdir -p "$DEEPSWE_TASKS_DIR/$task/environment" \
    "$DEEPSWE_TASKS_DIR/$task/tests"
  printf 'schema_version = "1.3"\n' > "$DEEPSWE_TASKS_DIR/$task/task.toml"
  printf 'task instructions\n' > "$DEEPSWE_TASKS_DIR/$task/instruction.md"
  printf '#!/bin/sh\nexit 0\n' > "$DEEPSWE_TASKS_DIR/$task/tests/test.sh"
done

run_runner() {
  bash "$repo_root/research/harness-bench/run_pier_trials.sh"
}

# The second quota check stops before its cell; the completed first cell is not repeated.
export BENCH_QUOTA_STOP_AT=2
if run_runner; then
  printf 'quota stop: expected exit 75\n' >&2
  exit 1
else
  status=$?
fi
[[ "$status" == 75 ]] || {
  printf 'quota stop: expected exit 75, got %s\n' "$status" >&2
  exit 1
}
manifest="$TMPDIR/fiber-5821-pier/expected-cells.tsv"
[[ "$(wc -l < "$BENCH_PIER_RUNS" | tr -d ' ')" == 1 ]]
[[ "$(wc -l < "$manifest" | tr -d ' ')" == 53 ]]

unset BENCH_QUOTA_STOP_AT
run_runner
[[ "$(wc -l < "$BENCH_PIER_RUNS" | tr -d ' ')" == 54 ]]
[[ ! -s "$manifest" ]]
first_cell_count=$(grep -Fc 'anko-typed-variable-bindings|pier_fiber_agent:PierFiberAgent' "$BENCH_PIER_RUNS" || true)
[[ "$first_cell_count" == 3 ]]

# Quota one point above the floor also starts a cell.
rm -rf "$test_run_dir"
: > "$BENCH_PIER_RUNS"
export BENCH_QUOTA_STOP_AT=2
export BENCH_QUOTA_PASS_PERCENT=41
rm -f "$BENCH_QUOTA_COUNT"
if run_runner; then
  printf 'above-floor quota: expected stop on the second check\\n' >&2
  exit 1
else
  status=$?
fi
[[ "$status" == 75 ]]
[[ "$(wc -l < "$BENCH_PIER_RUNS" | tr -d ' ')" == 1 ]]
manifest="$TMPDIR/fiber-5821-pier/expected-cells.tsv"
[[ "$(wc -l < "$manifest" | tr -d ' ')" == 53 ]]

# A terminal result survives a crash before its manifest entry is removed.
rm -rf "$test_run_dir"
: > "$BENCH_PIER_RUNS"
mkdir -p "$test_run_dir/jobs/anko-typed-variable-bindings-fiber-1/trial-1"
printf '{"verifier_result":{"rewards":{"reward":1}}}\n' > \
  "$test_run_dir/jobs/anko-typed-variable-bindings-fiber-1/trial-1/result.json"
export BENCH_QUOTA_STOP_AT=1
unset BENCH_QUOTA_PASS_PERCENT
rm -f "$BENCH_QUOTA_COUNT"
if run_runner; then
  printf 'terminal resume: expected quota stop after skipping completed cell\\n' >&2
  exit 1
else
  status=$?
fi
[[ "$status" == 75 ]]
[[ ! -s "$BENCH_PIER_RUNS" ]]
manifest="$TMPDIR/fiber-5821-pier/expected-cells.tsv"
[[ "$(wc -l < "$manifest" | tr -d ' ')" == 53 ]]
! grep -Fqx $'datacurve/anko-typed-variable-bindings\tfiber\t1' "$manifest"
grep -Fqx $'datacurve/anko-typed-variable-bindings\tcodex\t1' "$manifest"

# An interrupted attempt remains in attempts/ and its cell stays pending.
rm -rf "$test_run_dir"
: > "$BENCH_PIER_RUNS"
rm -f "$BENCH_QUOTA_COUNT"
unset BENCH_QUOTA_STOP_AT
export BENCH_PIER_FAIL_ONCE=anko-typed-variable-bindings
if run_runner; then
  printf 'failed attempt: expected nonzero exit\n' >&2
  exit 1
else
  status=$?
fi
[[ "$status" == 7 ]]
manifest="$TMPDIR/fiber-5821-pier/expected-cells.tsv"
grep -Fqx $'datacurve/anko-typed-variable-bindings\tfiber\t1' "$manifest"
[[ -s "$TMPDIR/fiber-5821-pier/attempts/anko-typed-variable-bindings-fiber-1-1/trial-1/result.json" ]]
run_runner
[[ ! -s "$manifest" ]]
[[ -s "$TMPDIR/fiber-5821-pier/jobs/anko-typed-variable-bindings-fiber-1/trial-1/result.json" ]]

# A terminal verifier result counts even if Pier exits nonzero afterward.
rm -rf "$test_run_dir"
: > "$BENCH_PIER_RUNS"
rm -f "$BENCH_QUOTA_COUNT" "$BENCH_PIER_TERMINAL_EXITED"
export BENCH_QUOTA_STOP_AT=2
export BENCH_PIER_EXIT_AFTER_TERMINAL_ONCE=anko-typed-variable-bindings
if run_runner; then
  printf 'terminal result: expected quota stop after the first completed cell\\n' >&2
  exit 1
else
  status=$?
fi
[[ "$status" == 75 ]]
[[ "$(wc -l < "$BENCH_PIER_RUNS" | tr -d ' ')" == 1 ]]
manifest="$TMPDIR/fiber-5821-pier/expected-cells.tsv"
[[ "$(wc -l < "$manifest" | tr -d ' ')" == 53 ]]
! grep -Fqx $'datacurve/anko-typed-variable-bindings\tfiber\t1' "$manifest"
grep -Fqx $'datacurve/anko-typed-variable-bindings\tcodex\t1' "$manifest"

printf 'Pier trials: 54-cell manifest, quota stop/resume and retained failed attempt passed\n'
