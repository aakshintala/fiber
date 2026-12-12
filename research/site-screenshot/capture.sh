#!/usr/bin/env bash
# Captures the release `fiber` binary's terminal as it draws the product
# page's screenshot scene, at 160 by 48 cells, under tmux.
#
#   bash research/site-screenshot/capture.sh <out-dir>
#
# Writes <out-dir>/frame.ansi (SGR text) and <out-dir>/frame.txt (plain text).
# `render.py` turns frame.ansi into the PNG. See research/site-prototype/
# README.md, "Screenshot source".
#
# Needs Linux, tmux, git, timeout and a built target/release/fiber (or FIBER_BIN). Everything
# runs in a throwaway root: HOME, FIBER_HOME and the three workspaces live
# there, the model is a script, and nothing touches the caller's Fiber home.
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)
out=${1:-}
[ -n "$out" ] || { echo "usage: capture.sh <out-dir>" >&2; exit 2; }
fiber=${FIBER_BIN:-$repo/target/release/fiber}
for tool in tmux git; do
  command -v "$tool" >/dev/null || { echo "capture.sh: missing prerequisite: $tool" >&2; exit 2; }
done
[ -x "$fiber" ] || { echo "capture.sh: missing prerequisite: $fiber (build it with cargo build --release -p main)" >&2; exit 2; }

# Bounds, in seconds. Each wait polls a predicate on the pane's text and
# fails at its bound; none is widened to make a run pass.
FIRST_FRAME_BOUND=30
TURN_BOUND=60
SETTLE_BOUND=40
STOP_BOUND=30
POLL=0.2

# A fixed, made-up root with no random part: the panel shows the shown
# session's workspace path as it is, so the committed image reads
# /tmp/demo/work/fiber. The root is short because Fiber's sockets live under it
# and a socket path has a limit. `mkdir` without -p creates it and fails when
# the path exists, so a run never overwrites or removes data it did not make;
# the cleanup removes the root only after this run created it.
root=/tmp/demo
mkdir "$root" 2>/dev/null || { echo "capture.sh: $root already exists; move it aside, this script creates and removes it" >&2; exit 2; }
home=$root
export FIBER_HOME=$root/.fiber
sock=fs$$
tm() { tmux -u -L "$sock" -f /dev/null "$@"; }

started=0
cleanup() {
  local status=$?
  if [ "$started" = 1 ]; then
    env -i HOME="$home" FIBER_HOME="$FIBER_HOME" PATH="$PATH" timeout "$STOP_BOUND" "$fiber" stop >/dev/null 2>&1 || true
  fi
  tm kill-server >/dev/null 2>&1 || true
  rm -rf "${root:?}"
  exit "$status"
}
trap cleanup EXIT

mkdir -p "$out"
out=$(cd "$out" && pwd)
mkdir -p "$FIBER_HOME" "$root/work"

export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_SYSTEM=/dev/null
export GIT_AUTHOR_NAME="Ada Example" GIT_AUTHOR_EMAIL="ada@example.com"
export GIT_COMMITTER_NAME="Ada Example" GIT_COMMITTER_EMAIL="ada@example.com"

# ---------------------------------------------------------------- fixtures --

# A workspace: a git repository with one commit on main, then the branch.
workspace() { # name branch
  mkdir -p "$root/work/$1"
  git -C "$root/work/$1" init --quiet -b main
}
commit_and_branch() { # name branch
  git -C "$root/work/$1" add .
  git -C "$root/work/$1" commit --quiet -m "first"
  git -C "$root/work/$1" checkout --quiet -b "$2"
}

# Five files with a few lines each, so the shown session's edits land.
fiber_dir=$root/work/fiber
workspace fiber
mkdir -p "$fiber_dir"/crates/{testutil/src,loop/tests,log/tests,tools/src} "$fiber_dir/scripts"
lines() { # file n prefix: n lines "prefix <i>"
  local i
  for ((i = 1; i <= $2; i++)); do echo "$3 $i"; done >"$1"
}
lines "$fiber_dir/crates/testutil/src/child.rs" 3 "// child"
lines "$fiber_dir/crates/loop/tests/cancel.rs" 3 "// cancel"
lines "$fiber_dir/crates/log/tests/torn_tail.rs" 3 "// torn"
lines "$fiber_dir/crates/tools/src/shell_signal.rs" 3 "// signal"
lines "$fiber_dir/crates/loop/tests/steer.rs" 3 "// steer"
# The delegate's check and the background job hold until the run ends.
printf 'sleep 3600\n' >"$fiber_dir/scripts/check.sh"
printf 'sleep 3600\n' >"$fiber_dir/scripts/stress.sh"
commit_and_branch fiber fix/wait-for-path

workspace pi-rig
printf '// pi-rig\n' >"$root/work/pi-rig/lib.rs"
commit_and_branch pi-rig migrate/streaming
workspace beacon
printf '# beacon\n' >"$root/work/beacon/README.md"
commit_and_branch beacon tour/rewrite

edit() { # path n: replaces line 1 with n+1 lines
  local new="" i
  for ((i = 1; i <= $2; i++)); do new+="// wait_for_path $i\\n"; done
  printf '{"name": "edit", "arguments": {"path": "%s", "edits": [{"old_text": "%s 1\\n", "new_text": "%s"}]}}' \
    "$1" "$3" "$new"
}

cat >"$fiber_dir/s.json" <<JSON
{"steps": [
  {"tool_calls": [
    $(edit crates/testutil/src/child.rs 6 "// child"),
    $(edit crates/loop/tests/cancel.rs 4 "// cancel"),
    $(edit crates/log/tests/torn_tail.rs 3 "// torn"),
    $(edit crates/tools/src/shell_signal.rs 3 "// signal"),
    $(edit crates/loop/tests/steer.rs 2 "// steer")
  ]},
  {"tool_calls": [{"name": "delegate_spawn", "arguments": {
    "description": "review: the wait_for_path sweep",
    "prompt": "Read the diff and say what is wrong with it.",
    "model": "fiber:scripted/d.json"}}]},
  {"tool_calls": [{"name": "shell", "arguments": {"command": "sh scripts/stress.sh", "run_in_background": true}}]},
  {"text": [
    "**Done: one helper, 5 sleeps replaced**\\n\\n",
    "\`testutil::wait_for_path\` polls until the path exists or the deadline passes. ",
    "Every test that slept to wait for a child now waits on a file the child writes.\\n\\n",
    "- The lock test passes 200 of 200 runs under \`--test-threads=16\`.\\n",
    "- Four timing tests in \`crates/loop\` keep their sleeps, as you asked.\\n",
    "- One edit in \`shell_signal.rs\` missed its block at first; the re-read fixed it.\\n\\n",
    "| Crate | Files | Added | Removed |\\n|---|---|---|---|\\n",
    "| testutil | 1 | 6 | 1 |\\n| log | 1 | 3 | 1 |\\n| loop | 2 | 6 | 2 |\\n| tools | 1 | 3 | 1 |\\n\\n",
    "A background stress run is still going, and a reviewer delegate is reading the diff."
  ], "usage": {"input": 44000, "output": 15000}},
  {"tool_calls": [
    {"name": "shell", "arguments": {"command": "cargo mutants -p testutil --in-place --timeout 60"}},
    {"name": "shell", "arguments": {"command": "cargo mutants -p log --in-place --timeout 60"}}
  ]},
  {"text": ["Both mutation runs finished."]}
]}
JSON

cat >"$fiber_dir/d.json" <<'JSON'
{"steps": [
  {"tool_calls": [{"name": "read", "arguments": {"path": "crates/testutil/src/child.rs"}}]},
  {"tool_calls": [{"name": "shell", "arguments": {"command": "sh scripts/check.sh"}}]},
  {"text": ["Reviewed."]}
]}
JSON

# The reviewer allows every call the turns above send it (a delegate spawn is
# always reviewed).
{
  printf '{"steps": ['
  for _ in 1 2 3 4 5 6 7 8 9 10; do printf '{"text": ["allow"]},'; done
  printf '{"text": ["allow"]}]}\n'
} >"$fiber_dir/r.json"

cat >"$root/work/pi-rig/s.json" <<'JSON'
{"steps": [
  {"tool_calls": [{"name": "shell", "arguments": {"command": "cargo nextest run -p provider"}}]},
  {"text": ["The provider tests pass."]}
]}
JSON
cat >"$root/work/beacon/s.json" <<'JSON'
{"steps": [
  {"text": ["The tour now opens on the sign-in step and ends on the first session."],
   "usage": {"input": 22000, "output": 3000}}
]}
JSON

cat >"$FIBER_HOME/config.json" <<'JSON'
{"model": "scripted/s.json",
 "reviewer": {"model": "scripted/r.json"},
 "roles": {"delegate": "fiber:scripted/d.json"},
 "compaction": {"tokens": 400000},
 "hub": {"idle_exit_ms": 200}}
JSON
# Any `cargo` call asks a person; the delegate's check and the background job
# run unasked.
cat >"$FIBER_HOME/rules" <<'JSON'
{"decision": "ask", "tool": "shell", "prefix": "cargo"}
{"decision": "allow", "tool": "shell", "prefix": "sh scripts/check.sh"}
{"decision": "allow", "tool": "shell", "prefix": "sh scripts/stress.sh"}
{"decision": "allow", "tool": "delegate_spawn", "prefix": ""}
JSON

# ----------------------------------------------------------------- helpers --

now() { date +%s; }
pane() { tm capture-pane -p -t "$1"; }

# wait_for <window> <description> <bound> <grep -E pattern>: polls the pane's
# text until the pattern shows; on the bound, prints the last frame and fails.
wait_for() {
  local target=$1 what=$2 bound=$3 pattern=$4 deadline text
  deadline=$(($(now) + bound))
  while :; do
    text=$(pane "$target" || true)
    if printf '%s\n' "$text" | grep -Eq -- "$pattern"; then
      return 0
    fi
    if [ "$(now)" -ge "$deadline" ]; then
      echo "capture.sh: timed out after ${bound}s waiting for $what. Last frame:" >&2
      printf '%s\n' "$text" >&2
      exit 1
    fi
    sleep "$POLL"
  done
}

# wait_gone: the same poll, for a pattern that must leave the pane.
wait_gone() {
  local target=$1 what=$2 bound=$3 pattern=$4 deadline text
  deadline=$(($(now) + bound))
  while :; do
    text=$(pane "$target" || true)
    if ! printf '%s\n' "$text" | grep -Eq -- "$pattern"; then
      return 0
    fi
    if [ "$(now)" -ge "$deadline" ]; then
      echo "capture.sh: timed out after ${bound}s waiting for $what. Last frame:" >&2
      printf '%s\n' "$text" >&2
      exit 1
    fi
    sleep "$POLL"
  done
}

# fiber_cmd: fiber with Ghostty's detection variables, outside tmux's own.
fiber_cmd() {
  printf 'env -i PATH=%q HOME=%q FIBER_HOME=%q GIT_CONFIG_GLOBAL=/dev/null LANG=C.UTF-8 TERM=xterm-ghostty TERM_PROGRAM=ghostty COLORTERM=truecolor %q' \
    "$PATH" "$home" "$FIBER_HOME" "$fiber"
}

# start_window <window> <workspace> <prompt>: a terminal on the workspace,
# the prompt typed once the first frame shows.
start_window() {
  local win=$1 dir=$2 prompt=$3
  if [ "$win" = pirig ]; then
    tm new-session -d -s scene -n "$win" -x 160 -y 48 -c "$dir" "$(fiber_cmd)"
    tm set-option -g default-size 160x48
    started=1
  else
    tm new-window -d -t scene -n "$win" -c "$dir" "$(fiber_cmd)"
  fi
  wait_for "scene:$win" "the first frame in $win" "$FIRST_FRAME_BOUND" '›'
  [ "$(tm display -p -t "scene:$win" '#{pane_width}x#{pane_height}')" = 160x48 ] \
    || { echo "capture.sh: window $win is not 160x48" >&2; exit 1; }
  # A fresh home offers to import another harness's settings; a person says
  # "not now" with Esc, which the kitty keyboard protocol writes as CSI 27 u.
  wait_for "scene:$win" "the import offer in $win" "$FIRST_FRAME_BOUND" 'Import settings'
  tm send-keys -t "scene:$win" -l $'\e[27u'
  wait_gone "scene:$win" "the dismissed import offer in $win" "$FIRST_FRAME_BOUND" 'Import settings'
  tm send-keys -t "scene:$win" -l "$prompt"
  tm send-keys -t "scene:$win" Enter
}

# --------------------------------------------------------------- the scene --

start_window pirig "$root/work/pi-rig" "review #688"
wait_for scene:pirig "pi-rig's approval" "$TURN_BOUND" 'Approval 1 of 1'
start_window beacon "$root/work/beacon" "rewrite onboarding tour"
wait_for scene:beacon "beacon's reply" "$TURN_BOUND" 'sign-in step'
start_window shown "$root/work/fiber" "fix the flaky lock test"
wait_for scene:shown "the finished turn" "$TURN_BOUND" 'completed · 7 calls'
tm select-window -t scene:shown
tm send-keys -t scene:shown -l "Run mutation tests on testutil and log, and tell me what survives."
tm send-keys -t scene:shown Enter
wait_for scene:shown "the approval" "$TURN_BOUND" 'Approval 1 of 1'
# The queue is shared by the sessions this terminal has opened: opening
# pi-rig's session and coming back puts its waiting request behind this
# session's own. The rail numbers its cards in an order that varies between
# runs, so each card's number is read from the pane.
rail_number() { # window name: the number on the card whose name row says <name>
  pane "$1" | awk -v name="$2" '
    match($0, /^▌ [0-9] /) { n = substr($0, RSTART + RLENGTH - 2, 1); next_row = 1; held = n; next }
    next_row && index($0, name) { print held; exit }
    { next_row = 0 }'
}
pirig_n=$(rail_number scene:shown "review #688")
fiber_n=$(rail_number scene:shown "fix the flaky lock")
[ -n "$pirig_n" ] && [ -n "$fiber_n" ] || { echo "capture.sh: no rail card numbers" >&2; pane scene:shown >&2; exit 1; }
alt() { printf '\e[%d;3u' $((48 + $1)); } # Alt+<digit> in the kitty keyboard protocol
tm send-keys -t scene:shown -l "$(alt "$pirig_n")"
wait_for scene:shown "pi-rig's session" "$TURN_BOUND" 'work/pi-rig'
tm send-keys -t scene:shown -l "$(alt "$fiber_n")"
wait_for scene:shown "the queue of two" "$TURN_BOUND" 'Approval 1 of 2'

# The frame settles when two reads agree and every waiting card is past its
# pulse (10 s, `docs/tui.md`, "State glyphs"; the card's own age reads 11 s or
# more). The elapsed counters and the tool group's spinner move on a live
# screen, so the reads agree on everything but their digits and braille
# spinner glyphs.
norm() { perl -CSD -pe 's/[0-9]/0/g; s/[\x{2800}-\x{28FF}]/\x{283F}/g'; }
# aged <frame text>: every NEEDS INPUT card shows an age of 11 s or more.
aged() {
  printf '%s\n' "$1" | awk '
    match($0, /NEEDS INPUT +[0-9]+[sm]/) {
      seen = 1
      age = substr($0, RSTART, RLENGTH); sub(/.* /, "", age)
      if (age ~ /s$/ && age + 0 < 11) late = 1
    }
    END { exit !(seen && !late) }'
}
deadline=$(($(now) + SETTLE_BOUND))
while :; do
  first=$(tm capture-pane -e -p -t scene:shown)
  settled=$(tm capture-pane -e -p -t scene:shown)
  if [ "$(printf '%s\n' "$first" | norm)" = "$(printf '%s\n' "$settled" | norm)" ] \
    && aged "$(tm capture-pane -p -t scene:shown)"; then
    break
  fi
  if [ "$(now)" -ge "$deadline" ]; then
    echo "capture.sh: the frame did not settle in ${SETTLE_BOUND}s. Last frame:" >&2
    pane scene:shown >&2
    exit 1
  fi
  sleep "$POLL"
done
printf '%s\n' "$settled" >"$out/frame.ansi"
tm capture-pane -p -t scene:shown >"$out/frame.txt"

# ------------------------------------------------------------- invariants --

fail() { echo "capture.sh: invariant failed: $1" >&2; exit 1; }
grep -q '38;2;' "$out/frame.ansi" || fail "no 24-bit colour in frame.ansi"
grep -q '▌' "$out/frame.ansi" || fail "no stripe in frame.ansi"
for want in 'Approval 1 of 2' 'NEEDS INPUT' 'Changed files' 'Delegates' 'Jobs'; do
  grep -q -- "$want" "$out/frame.txt" || fail "frame.txt lacks $want"
done
for secret in "$(id -un)" "$(hostname -s)" "$HOME" /srv /home /Users; do
  [ -n "$secret" ] || continue
  ! grep -qF -- "$secret" "$out/frame.txt" || fail "frame.txt holds $secret"
  ! grep -qF -- "$secret" "$out/frame.ansi" || fail "frame.ansi holds $secret"
done
[ "$(wc -l <"$out/frame.ansi")" -eq 48 ] || fail "frame.ansi is not 48 rows"
echo "capture.sh: wrote $out/frame.ansi and $out/frame.txt"
