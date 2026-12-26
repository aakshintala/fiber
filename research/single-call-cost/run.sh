#!/usr/bin/env bash
# Builds the prototype and repeats the measurement. Run from a checkout with
# prototype.patch applied:
#   research/single-call-cost/run.sh OUT [TIMING_RUNS] [ROUNDS] [MEMORY_REPS] [HUB_START_REPS]
set -euo pipefail
out=$1 runs=${2:-3} rounds=${3:-12} reps=${4:-4} starts=${5:-20}
here=$(cd "$(dirname "$0")" && pwd)
cd "$here/../.."
cargo build --release -p main --bin fiber
cp "$here/measure/manifest.toml" "$here/measure/Cargo.toml"
cargo build --release --locked --manifest-path "$here/measure/Cargo.toml"
fiber=$(realpath "${CARGO_TARGET_DIR:-target}/release/fiber")
measure=$(realpath "${CARGO_TARGET_DIR:-$here/measure/target}/release/measure")
mkdir -p "$out"
out=$(realpath "$out")
# On a real disk: the logs' fsyncs are part of what is measured.
work=$(mktemp -d "$out/work.XXXXXX")
trap 'rm -rf "$work"' EXIT
"$measure" hub-start "$fiber" "$work/start" "$out/hub-start.csv" "$starts"
"$measure" memory "$fiber" "$work/memory" "$out/memory.csv" "$reps" 2000
for i in $(seq "$runs"); do
    "$measure" timing "$fiber" "$work/timing-$i" "$out/timing-$i.csv" "$rounds" 1000
done
python3 "$here/summarize.py" "$out"
