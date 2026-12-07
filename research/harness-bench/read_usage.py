#!/usr/bin/env python3
"""Sum Fiber token usage from an event log, folding by generation ID."""

import json
import sys
from pathlib import Path

TOKEN_FIELDS = ("input", "cache_read", "output")


def read_usage(path: Path) -> tuple[dict[str, int | None], list[str]]:
    calls: dict[str, dict[str, int | None]] = {}
    diagnostics: list[str] = []
    unassignable_call = False

    with path.open(encoding="utf-8") as log:
        for line_number, line in enumerate(log, start=1):
            try:
                event = json.loads(line)
            except json.JSONDecodeError as error:
                diagnostics.append(f"line {line_number}: invalid JSON ({error.msg})")
                continue
            if not isinstance(event, dict) or event.get("kind") != "usage_recorded":
                continue

            payload = event.get("payload")
            if not isinstance(payload, dict):
                diagnostics.append(f"line {line_number}: missing or invalid payload")
                unassignable_call = True
                continue
            generation_id = payload.get("generation_id")
            if not isinstance(generation_id, str) or not generation_id:
                diagnostics.append(f"line {line_number}: missing or invalid generation_id")
                unassignable_call = True
                continue

            tokens = payload.get("tokens")
            folded: dict[str, int | None] = {}
            for field in TOKEN_FIELDS:
                value = tokens.get(field) if isinstance(tokens, dict) else None
                if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
                    folded[field] = value
                else:
                    folded[field] = None
                    diagnostics.append(
                        f"line {line_number}: {generation_id} has unavailable {field} tokens"
                    )
            # Each generation's latest event replaces its earlier copy, even if
            # the latest copy has a malformed token count.
            calls[generation_id] = folded

    totals: dict[str, int | None] = {}
    for field in TOKEN_FIELDS:
        values = [call[field] for call in calls.values()]
        if unassignable_call or any(value is None for value in values):
            totals[field] = None
        else:
            totals[field] = sum(values)
    return totals, diagnostics


def main() -> int:
    if len(sys.argv) != 2:
        print(f"usage: {Path(sys.argv[0]).name} EVENTS.jsonl", file=sys.stderr)
        return 2

    try:
        totals, diagnostics = read_usage(Path(sys.argv[1]))
    except OSError as error:
        print(f"cannot read event log: {error}", file=sys.stderr)
        return 2

    for diagnostic in diagnostics:
        print(diagnostic, file=sys.stderr)
    for field in TOKEN_FIELDS:
        value = totals[field]
        print(f"{field}: {'unavailable' if value is None else value}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
