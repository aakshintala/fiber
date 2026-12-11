"""Measure how long Claude Code compactions blocked the conversation.

Reads Claude Code session logs (~/.claude/projects/*/*.jsonl) read-only and
prints aggregate numbers only: counts, median and p90 seconds, grouped by
Claude Code version, trigger and whether the summary was precomputed in the
background. It prints no message text, paths, names or session ids.

Two measures per compaction, from each `compact_boundary` system record:
- duration: compactMetadata.durationMs, the time Claude Code reports the
  compaction took.
- gap: the record's timestamp minus the timestamp of the last user or
  assistant message before it in the same file. Bookkeeping records that
  Claude Code writes around a compaction (attachments, pr-link and similar)
  are skipped, so the gap is the wall-clock time with no conversational
  progress, waiting on a background summary included.

Usage: python3 stall_times.py [LOG_ROOT]
"""

import glob
import json
import os
import statistics
import sys
from collections import defaultdict
from datetime import datetime


def parse_ts(value):
    try:
        return datetime.fromisoformat(value.replace("Z", "+00:00"))
    except (AttributeError, ValueError):
        return None


def pct(values, q):
    values = sorted(values)
    if not values:
        return float("nan")
    k = (len(values) - 1) * q
    lo = int(k)
    hi = min(lo + 1, len(values) - 1)
    return values[lo] + (values[hi] - values[lo]) * (k - lo)


def scan(root):
    rows = []
    for path in glob.glob(os.path.join(root, "*", "*.jsonl")):
        prev_ts = None
        try:
            handle = open(path, encoding="utf-8", errors="ignore")
        except OSError:
            continue
        with handle:
            for line in handle:
                try:
                    rec = json.loads(line)
                except ValueError:
                    continue
                if not isinstance(rec, dict):
                    continue
                ts = parse_ts(rec.get("timestamp"))
                if rec.get("subtype") == "compact_boundary":
                    meta = rec.get("compactMetadata") or {}
                    gap = (ts - prev_ts).total_seconds() if ts and prev_ts else None
                    dur = meta.get("durationMs")
                    rows.append({
                        "version": rec.get("version") or "unknown",
                        "trigger": meta.get("trigger") or "unknown",
                        "precomputed": bool(meta.get("precomputed")),
                        "duration": dur / 1000 if isinstance(dur, (int, float)) else None,
                        "gap": gap,
                        "pre_tokens": meta.get("preTokens"),
                    })
                if ts and rec.get("type") in ("user", "assistant") and not rec.get("isCompactSummary"):
                    prev_ts = ts
    return rows


def version_key(v):
    try:
        return tuple(int(p) for p in v.split("."))
    except ValueError:
        return (9999,)


def report(rows, key, label):
    groups = defaultdict(list)
    for r in rows:
        groups[key(r)].append(r)
    print(f"\n## By {label}")
    print("| group | n | duration median s | duration p90 s | gap median s | gap p90 s |")
    print("|---|---|---|---|---|---|")
    for g in sorted(groups, key=lambda k: tuple(version_key(str(x)) if i == 0 else (str(x),) for i, x in enumerate(k if isinstance(k, tuple) else (k,)))):
        rs = groups[g]
        d = [r["duration"] for r in rs if r["duration"] is not None]
        p = [r["gap"] for r in rs if r["gap"] is not None and r["gap"] >= 0]
        name = " / ".join(str(x) for x in g) if isinstance(g, tuple) else str(g)
        print(f"| {name} | {len(rs)} | {statistics.median(d) if d else float('nan'):.1f} | {pct(d, 0.9):.1f} | "
              f"{statistics.median(p) if p else float('nan'):.1f} | {pct(p, 0.9):.1f} |")


def main():
    root = sys.argv[1] if len(sys.argv) > 1 else os.path.expanduser("~/.claude/projects")
    rows = scan(root)
    print(f"compactions: {len(rows)}")
    report(rows, lambda r: (r["trigger"], r["precomputed"]), "trigger / precomputed")
    report(rows, lambda r: (r["version"], r["precomputed"]), "version / precomputed")


if __name__ == "__main__":
    main()
