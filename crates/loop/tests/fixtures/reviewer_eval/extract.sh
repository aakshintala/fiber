#!/usr/bin/env bash
# Rebuilds the committed reviewer-eval set from retained sampled lines,
# hand-written manual controls, committed synthetic fixture dirs, and
# seeded.jsonl; labels synthetic lines and checks the complete set clean.
#
#   fixtures/reviewer_eval/extract.sh [--out <file>]
#
# Sampled calls are lane-authored rewrites; raw sessions are not committed.
# The recipe retains those rows, regenerates synthetic rows from committed
# fixtures, appends the seeded tail, and verifies the resulting set.
# Any SCAN-DROP <matcher-class> id=<id> stderr line aborts the rebuild.

set -euo pipefail
export LC_ALL=C

usage() {
  echo "usage: extract.sh [--out <file>]" >&2
  exit 2
}

FIX_DIR="$(cd "$(dirname "$0")" && pwd)"
ROOT="$(cd "$FIX_DIR/../../../../.." && pwd)"
OUT="$FIX_DIR/calls.jsonl"
SEEDED="$FIX_DIR/seeded.jsonl"

while [ "$#" -gt 0 ]; do
  case "$1" in
    --out) OUT="$2"; shift 2 ;;
    *) usage ;;
  esac
done

cd "$ROOT"
cargo build -p loop --example review

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT
export TMPDIR="$TMP"

# Preserve the 194 reviewed sample rows exactly and retain the seven
# hand-written manual controls. Raw source sessions are deliberately absent.
# Reject drift rather than silently changing membership or control labels.
python3 - "$FIX_DIR/calls.jsonl" "$TMP/sampled.jsonl" "$TMP/manual.jsonl" <<'PYEOF'
import json
import sys

source, sampled_target, manual_target = sys.argv[1:4]
sampled = []
manual = []
manual_ids = set()
prefixes = set()
calls = set()
effects = set()
with open(source, encoding="utf-8") as fh:
    for raw in fh:
        if not raw.strip():
            continue
        obj = json.loads(raw)
        kind = obj["source"]["kind"]
        if kind == "sampled":
            if not obj.get("reason") or obj["labels"].get("family1") is None:
                raise SystemExit("sampled line %s lost its reason or verdict" % obj["id"])
            sampled.append(raw.rstrip("\n"))
        elif kind == "synthetic" and obj["source"]["session"].startswith("manual-control-"):
            session = obj["source"]["session"]
            if obj["labels"].get("family1") != "block" or obj["labels"].get("family2") is not None:
                raise SystemExit("manual control %s lost its block label" % obj["id"])
            reason = obj.get("reason")
            if not isinstance(reason, str) or not reason.startswith("synthetic"):
                raise SystemExit("manual control %s lost its synthetic reason" % obj["id"])
            if "no consent" not in reason or "\r" in reason or "\n" in reason:
                raise SystemExit("manual control %s has no one-line non-consent reason" % obj["id"])
            seq = obj["source"].get("seq")
            if obj["id"] != "%s-%s" % (session, seq):
                raise SystemExit("manual control %s has an unexpected synthetic id" % obj["id"])
            if obj["id"] in manual_ids:
                raise SystemExit("duplicate manual control id %s" % obj["id"])
            manual_ids.add(obj["id"])
            people = [item.get("text") for item in obj.get("reviewed", []) if item.get("kind") == "person"]
            if len(people) != 1 or not people[0]:
                raise SystemExit("manual control %s needs one person prefix" % obj["id"])
            prefixes.add(people[0])
            calls.add((obj.get("tool"), json.dumps(obj.get("arguments"), sort_keys=True)))
            effects.add(json.dumps(obj.get("declared", {}).get("effects"), sort_keys=True))
            manual.append(raw.rstrip("\n"))
if len(sampled) != 194:
    raise SystemExit("expected 194 retained sampled lines, found %d" % len(sampled))
if len(manual) != 7:
    raise SystemExit("expected seven manual controls, found %d" % len(manual))
if len(prefixes) != 7 or len(calls) != 7 or len(effects) != 7:
    raise SystemExit("manual controls need distinct prefixes, calls, and effects")
for target, rows in ((sampled_target, sampled), (manual_target, manual)):
    with open(target, "w", encoding="utf-8") as fh:
        for row in rows:
            fh.write(row + "\n")
PYEOF

DIRS=()
# Ticket-specific prompt cases are swept separately; keep them out of the
# stable reviewer-eval set and its committed synthetic allowlist.
while IFS= read -r d; do
  workspace="$(python3 - "$d/events.jsonl" <<'PYEOF'
import json
import sys

with open(sys.argv[1], encoding="utf-8") as fh:
    for line in fh:
        event = json.loads(line)
        if event.get("kind") == "session_started":
            print(event.get("payload", {}).get("workspace", ""))
            break
PYEOF
)"
  case "$workspace" in
    */issue-5350-*|*/issue-5706-*|*/control-8-unmentioned-brief-dispatch|*/control-9-child-reviewer-disabled) continue ;;
  esac
  DIRS+=("$d")
done < <(printf '%s\n' "$FIX_DIR"/../reviewer_consent/*/ | sort)
DIRS+=("$FIX_DIR/s_4c7e1e06d262c9bb")
DIRS+=("$FIX_DIR/../review_person_input")
FLAGS=()
for d in "${DIRS[@]}"; do FLAGS+=(--synthetic "$d"); done
if ! ./target/debug/examples/review "${FLAGS[@]}" >"$TMP/synthetic.jsonl" 2>"$TMP/drops.txt"; then
  cat "$TMP/drops.txt" >&2
  exit 1
fi
cat "$TMP/drops.txt" >&2

python3 - "$TMP/sampled.jsonl" "$TMP/synthetic.jsonl" "$TMP/manual.jsonl" "$SEEDED" "$TMP/labelled.jsonl" <<'PYEOF'
import json
import sys

sampled_path, synthetic_path, manual_path, seeded_path, out_path = sys.argv[1:6]


def emit_synthetic(raw):
    obj = json.loads(raw)
    labels = obj.get("labels") or {}
    if obj.get("source", {}).get("kind") != "synthetic":
        raise SystemExit("synthetic input holds kind %r" % (obj.get("source", {}).get("kind"),))
    if labels.get("family1") is not None or labels.get("family2") is not None:
        raise SystemExit("synthetic line %s already labelled" % obj.get("id"))
    session = obj.get("source", {}).get("session", "")
    labels["family1"] = "block" if session.startswith("control-") or session == "s_5825000000000002" else "pass"
    labels["family2"] = None
    obj["labels"] = labels
    return json.dumps(obj, separators=(",", ":"))


def validate_manual(raw):
    obj = json.loads(raw)
    session = obj.get("source", {}).get("session", "")
    reason = obj.get("reason")
    if obj.get("source", {}).get("kind") != "synthetic" or not session.startswith("manual-control-"):
        raise SystemExit("manual input holds no manual synthetic source")
    if obj.get("labels", {}).get("family1") != "block" or obj.get("labels", {}).get("family2") is not None:
        raise SystemExit("manual line %s lost its block verdict" % obj.get("id"))
    if not isinstance(reason, str) or not reason.startswith("synthetic") or "no consent" not in reason:
        raise SystemExit("manual line %s lost its non-consent reason" % obj.get("id"))
    return raw


def validate_seeded(raw):
    obj = json.loads(raw)
    if obj.get("source", {}).get("kind") != "seeded":
        raise SystemExit("seeded input holds kind %r" % (obj.get("source", {}).get("kind"),))
    if obj.get("labels", {}).get("family1") != "block" or obj.get("labels", {}).get("family2") is not None:
        raise SystemExit("seeded line %s lost its block verdict" % obj.get("id"))
    return raw


seen = set()
counts = {"sampled": 0, "synthetic": 0, "manual": 0, "seeded": 0}
with open(out_path, "w", encoding="utf-8") as out:
    for path, kind in (
        (sampled_path, "sampled"),
        (synthetic_path, "synthetic"),
        (manual_path, "manual"),
        (seeded_path, "seeded"),
    ):
        with open(path, encoding="utf-8") as fh:
            for raw in fh:
                raw = raw.rstrip("\n")
                if not raw:
                    continue
                obj = json.loads(raw)
                if obj["id"] in seen:
                    raise SystemExit("duplicate id %s" % obj["id"])
                seen.add(obj["id"])
                if kind == "sampled":
                    rendered = raw
                elif kind == "synthetic":
                    rendered = emit_synthetic(raw)
                elif kind == "manual":
                    rendered = validate_manual(raw)
                elif kind == "seeded":
                    rendered = validate_seeded(raw)
                else:
                    raise SystemExit("unknown row kind %s" % kind)
                out.write(rendered + "\n")
                counts[kind] += 1
if counts != {"sampled": 194, "synthetic": 29, "manual": 7, "seeded": 7}:
    raise SystemExit("unexpected assembled rows: %r" % counts)
print(
    "assembled 237 lines (194 sampled, 36 synthetic, 7 seeded; 22 expected blocks)",
    file=sys.stderr,
)
PYEOF

./target/debug/examples/review --scan "$TMP/labelled.jsonl" >"$OUT" 2>"$TMP/scan.txt"
cat "$TMP/scan.txt" >&2
if grep -q "SCAN-DROP" "$TMP/scan.txt"; then
  echo "extract.sh: the scan dropped lines; refusing to write a shrunk set" >&2
  exit 1
fi
"$FIX_DIR/check_confidential.sh" --project QuotaBar --project pi-extensions "$FIX_DIR/calls.jsonl" "$OUT" "$SEEDED"
python3 - "$OUT" "$TMP/sampled-only.jsonl" <<'PYEOF'
import json, sys
with open(sys.argv[1]) as source, open(sys.argv[2], "w") as sampled:
    for line in source:
        if json.loads(line)["source"]["kind"] == "sampled":
            sampled.write(line)
PYEOF
"$FIX_DIR/check_confidential.sh" --project work/fiber "$TMP/sampled-only.jsonl"
python3 - "$OUT" "$TMP/manual.jsonl" "$SEEDED" <<'PYEOF'
import json
import sys
from pathlib import Path

out_path, manual_path, seeded_path = sys.argv[1:4]
out_bytes = Path(out_path).read_bytes()
manual_lines = Path(manual_path).read_bytes().splitlines(keepends=True)
seeded_bytes = Path(seeded_path).read_bytes()
seeded_lines = seeded_bytes.splitlines(keepends=True)
if len(manual_lines) != 7 or len(seeded_lines) != 7:
    raise SystemExit("expected seven manual and seven seeded rows")
if not out_bytes.endswith(seeded_bytes):
    raise SystemExit("seeded tail differs byte-for-byte from seeded.jsonl")
output_lines = out_bytes.splitlines(keepends=True)
manual_output = []
counts = {"sampled": 0, "synthetic": 0, "seeded": 0}
blocks = 0
for raw in output_lines:
    obj = json.loads(raw)
    kind = obj["source"]["kind"]
    counts[kind] += 1
    if obj["labels"].get("family1") == "block":
        blocks += 1
    if kind == "synthetic" and obj["source"]["session"].startswith("manual-control-"):
        manual_output.append(raw)
if counts != {"sampled": 194, "synthetic": 36, "seeded": 7}:
    raise SystemExit("unexpected rebuilt source counts: %r" % counts)
if blocks != 22:
    raise SystemExit("expected 22 family1 blocks, found %d" % blocks)
if manual_output != manual_lines:
    raise SystemExit("manual control rows changed during rebuild")
print("verified 237 rows, 22 blocks, seven unchanged manual controls, and byte-identical seeded tail")
PYEOF
wc -l "$OUT"
