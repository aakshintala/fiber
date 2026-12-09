#!/usr/bin/env bash
set -euo pipefail

repo_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.." && pwd)
test_root=$(mktemp -d "${TMPDIR:-/tmp}/fiber-5795-quota-test.XXXXXX")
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

case "$BENCH_QUOTA_CASE:$count" in
  below:1) percent=39 ;;
  equal:1) percent=40 ;;
  equal:2) percent=39 ;;
  above:1) percent=41 ;;
  above:2) percent=39 ;;
  resume:2) percent=39 ;;
  missing:1|unparsable:1|failed:1) percent=100 ;;
  missing:2)
    printf 'quota status unavailable\n'
    exit 0
    ;;
  unparsable:2)
    printf 'codex [healthy]: Weekly soon (Resets in 6d)\n'
    exit 0
    ;;
  failed:2)
    printf 'codex [healthy]: Weekly 90%% (Resets in 6d)\n'
    exit 7
    ;;
  *) percent=100 ;;
esac
printf 'codex [healthy]: Weekly %s%% (Resets in 6d)\n' "$percent"
QUOTA

cat > "$test_root/harbor" <<'HARBOR'
#!/usr/bin/env bash
set -euo pipefail

if [[ "$1" == task && "$2" == download ]]; then
  task="$3"
  shift 3
  output=
  while (($#)); do
    if [[ "$1" == -o ]]; then
      output="$2"
      shift 2
    else
      shift
    fi
  done
  mkdir -p "$output/${task##*/}"
  printf '[environment]\n' > "$output/${task##*/}/task.toml"
  exit 0
fi

if [[ "$1" == run ]]; then
  shift
  task_path=
  agent=
  yes=
  jobs_dir=
  ak=
  model=
  while (($#)); do
    case "$1" in
      -p) task_path="$2"; shift 2 ;;
      --agent) agent="$2"; shift 2 ;;
      --yes) yes=1; shift ;;
      --jobs-dir) jobs_dir="$2"; shift 2 ;;
      --ak) ak="$2"; shift 2 ;;
      -m) model="$2"; shift 2 ;;
      *)
        printf 'unexpected harbor run argument: %s\n' "$1" >&2
        exit 2
        ;;
    esac
  done
  [[ -f "$task_path/task.toml" ]]
  grep -Fqx 'network_mode = "allowlist"' "$task_path/task.toml"
  grep -Fqx 'allowed_hosts = ["chatgpt.com"]' "$task_path/task.toml"
  expected_jobs_dir="$TMPDIR/fiber-4695-tasks/jobs/${task_path##*/}"
  [[ "$yes" == 1 ]] || {
    printf 'Harbor cell %s: missing --yes\n' "${task_path##*/}" >&2
    exit 1
  }
  [[ "$jobs_dir" == "$expected_jobs_dir" ]] || {
    printf 'Harbor cell %s: wrong --jobs-dir: %s\n' "${task_path##*/}" "$jobs_dir" >&2
    exit 1
  }
  case "$agent" in
    fiber_agent:FiberAgent)
      [[ "$ak" == "events_output=$expected_jobs_dir/events.jsonl" ]] || {
        printf 'Harbor cell %s: wrong Fiber --ak: %s\n' "${task_path##*/}" "$ak" >&2
        exit 1
      }
      [[ -z "$model" ]] || {
        printf 'Harbor cell %s: unexpected Codex model: %s\n' "${task_path##*/}" "$model" >&2
        exit 1
      }
      ;;
    codex_agent:CodexBenchIdentity)
      [[ -z "$ak" ]] || {
        printf 'Harbor cell %s: unexpected Fiber --ak: %s\n' "${task_path##*/}" "$ak" >&2
        exit 1
      }
      [[ "$model" == openai/gpt-6-luna ]] || {
        printf 'Harbor cell %s: wrong Codex model: %s\n' "${task_path##*/}" "$model" >&2
        exit 1
      }
      ;;
    *)
      printf 'Harbor cell %s: unexpected agent: %s\n' "${task_path##*/}" "$agent" >&2
      exit 1
      ;;
  esac
  printf '%s|%s|yes=%s|jobs_dir=%s|ak=%s|model=%s\n' \
    "${task_path##*/}" "$agent" "$yes" "$jobs_dir" "$ak" "$model" >> "$BENCH_HARBOR_RUNS"
  exit 0
fi

printf 'unexpected harbor invocation\n' >&2
exit 2
HARBOR

chmod 755 "$test_root/quota" "$test_root/harbor"

run_case() {
  local scenario="$1"
  local expected_status="$2"
  local expected_runs="$3"
  local expected_quota_calls="$4"
  local case_root="$test_root/$scenario"
  local actual_status actual_runs actual_quota_calls

  mkdir -p "$case_root/home/.local/bin" "$case_root/tmp"
  cp "$test_root/harbor" "$case_root/home/.local/bin/harbor"
  : > "$case_root/harbor-runs.log"
  export HOME="$case_root/home"
  export TMPDIR="$case_root/tmp"
  export BENCH_QUOTA_BIN="$test_root/quota"
  export BENCH_QUOTA_CASE="$scenario"
  export BENCH_QUOTA_COUNT="$case_root/quota-count"
  export BENCH_HARBOR_RUNS="$case_root/harbor-runs.log"

  if bash "$repo_root/research/harness-bench/run_trials.sh"; then
    actual_status=0
  else
    actual_status=$?
  fi
  [[ "$actual_status" == "$expected_status" ]] || {
    printf '%s: expected exit %s, got %s\n' "$scenario" "$expected_status" "$actual_status" >&2
    return 1
  }

  actual_runs=$(wc -l < "$BENCH_HARBOR_RUNS" | tr -d ' ')
  [[ "$actual_runs" == "$expected_runs" ]] || {
    printf '%s: expected %s Harbor cells, got %s\n' "$scenario" "$expected_runs" "$actual_runs" >&2
    return 1
  }
  actual_quota_calls=$(<"$BENCH_QUOTA_COUNT")
  [[ "$actual_quota_calls" == "$expected_quota_calls" ]] || {
    printf '%s: expected %s quota checks, got %s\n' "$scenario" "$expected_quota_calls" "$actual_quota_calls" >&2
    return 1
  }
  [[ -s "$TMPDIR/fiber-4695-tasks/expected-cells.tsv" ]] || {
    printf '%s: expected-cell manifest was not retained\n' "$scenario" >&2
    return 1
  }

  if [[ "$expected_runs" == 1 ]]; then
    grep -Fqx "build-cython-ext-fiber-1|fiber_agent:FiberAgent|yes=1|jobs_dir=$TMPDIR/fiber-4695-tasks/jobs/build-cython-ext-fiber-1|ak=events_output=$TMPDIR/fiber-4695-tasks/jobs/build-cython-ext-fiber-1/events.jsonl|model=" "$BENCH_HARBOR_RUNS"
  fi
}

run_resume_case() {
  local case_root="$test_root/resume"
  local manifest
  local actual_status actual_runs actual_quota_calls duplicate_runs first_cell_runs

  mkdir -p "$case_root/home/.local/bin" "$case_root/tmp"
  cp "$test_root/harbor" "$case_root/home/.local/bin/harbor"
  : > "$case_root/harbor-runs.log"
  export HOME="$case_root/home"
  export TMPDIR="$case_root/tmp"
  export BENCH_QUOTA_BIN="$test_root/quota"
  export BENCH_QUOTA_CASE=resume
  export BENCH_QUOTA_COUNT="$case_root/quota-count"
  export BENCH_HARBOR_RUNS="$case_root/harbor-runs.log"
  manifest="$TMPDIR/fiber-4695-tasks/expected-cells.tsv"

  if bash "$repo_root/research/harness-bench/run_trials.sh"; then
    actual_status=0
  else
    actual_status=$?
  fi
  [[ "$actual_status" == 75 ]] || {
    printf 'resume stop: expected exit 75, got %s\n' "$actual_status" >&2
    return 1
  }
  [[ "$(wc -l < "$BENCH_HARBOR_RUNS" | tr -d ' ')" == 1 ]] || {
    printf 'resume stop: expected one completed Harbor cell\n' >&2
    return 1
  }
  [[ "$(wc -l < "$manifest" | tr -d ' ')" == 125 ]] || {
    printf 'resume stop: expected 125 pending cells in the manifest\n' >&2
    return 1
  }
  ! grep -Fqx $'terminal-bench/build-cython-ext\tfiber\t1' "$manifest" || {
    printf 'resume stop: completed cell remained in the manifest\n' >&2
    return 1
  }
  grep -Fqx $'terminal-bench/build-cython-ext\tcodex\t1' "$manifest" || {
    printf 'resume stop: next unfinished cell was missing from the manifest\n' >&2
    return 1
  }

  if bash "$repo_root/research/harness-bench/run_trials.sh"; then
    actual_status=0
  else
    actual_status=$?
  fi
  [[ "$actual_status" == 0 ]] || {
    printf 'resume completion: expected exit 0, got %s\n' "$actual_status" >&2
    return 1
  }

  actual_runs=$(wc -l < "$BENCH_HARBOR_RUNS" | tr -d ' ')
  [[ "$actual_runs" == 126 ]] || {
    printf 'resume completion: expected 126 total Harbor cells, got %s\n' "$actual_runs" >&2
    return 1
  }
  actual_quota_calls=$(<"$BENCH_QUOTA_COUNT")
  [[ "$actual_quota_calls" == 127 ]] || {
    printf 'resume completion: expected 127 quota checks, got %s\n' "$actual_quota_calls" >&2
    return 1
  }
  first_cell_runs=$(grep -Fc 'build-cython-ext-fiber-1|fiber_agent:FiberAgent' "$BENCH_HARBOR_RUNS" || true)
  [[ "$first_cell_runs" == 1 ]] || {
    printf 'resume completion: first completed cell ran %s times\n' "$first_cell_runs" >&2
    return 1
  }
  grep -Fqx "build-cython-ext-codex-1|codex_agent:CodexBenchIdentity|yes=1|jobs_dir=$TMPDIR/fiber-4695-tasks/jobs/build-cython-ext-codex-1|ak=|model=openai/gpt-6-luna" "$BENCH_HARBOR_RUNS" || {
    printf 'resume completion: Codex cell did not log its expected flags\n' >&2
    return 1
  }
  duplicate_runs=$(sort "$BENCH_HARBOR_RUNS" | uniq -d)
  [[ -z "$duplicate_runs" ]] || {
    printf 'resume completion: duplicate Harbor cells ran:\n%s\n' "$duplicate_runs" >&2
    return 1
  }
  [[ ! -s "$manifest" ]] || {
    printf 'resume completion: manifest still contains pending cells\n' >&2
    return 1
  }
}

run_case below 75 0 1
run_case equal 75 1 2
run_case above 75 1 2
run_case missing 1 1 2
run_case unparsable 1 1 2
run_case failed 1 1 2
run_resume_case

printf 'quota guard: 7 fake-quota cases passed (39/40/41%%, missing, unparsable, failed, stop/resume)\n'
