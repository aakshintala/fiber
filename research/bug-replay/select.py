#!/usr/bin/env python3
"""Select merged fixes linked to closed bug-labelled issues; no builds or tests."""
import collections
import importlib.util
import json
import os
import pathlib
import random
import re
import subprocess
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
SEED = 2456
BASE = "bfd6f8def"  # expanded in the saved manifest
sys.dont_write_bytecode = True


def git(*args):
    return subprocess.check_output(["git", *args], cwd=ROOT, text=True)


def main():
    issues = {}
    for path in sorted(pathlib.Path(os.environ["TMPDIR"]).glob("bug-replay-issues-*.json")):
        for issue in json.loads(path.read_text())["items"]:
            issues[issue["number"]] = issue
    candidates = []
    for entry in git("log", "--first-parent", "--format=%H%x1f%s%x1f%b%x1e", BASE).split("\x1e"):
        fields = entry.strip().split("\x1f", 2)
        if len(fields) != 3:
            continue
        commit, title, body = fields
        pr = re.search(r"\(#(\d+)\)$", title)
        linked = sorted({int(n) for n in re.findall(r"(?i)(?:closes?|fix(?:es|ed)?|resolves?)\s+#(\d+)", body)} & issues.keys())
        if not pr or not linked:
            continue
        files = git("diff", "--name-only", f"{commit}^", commit).splitlines()
        packages = collections.Counter()
        for path in files:
            parts = path.split("/")
            if len(parts) < 4 or parts[0] != "crates" or parts[1] == "loop" or parts[2] != "src":
                continue
            if parts[-1].endswith("_tests.rs") or parts[-1] in ("tests.rs", "test_world.rs"):
                continue
            packages[parts[1]] += 1
        if not packages:
            continue
        primary = sorted(packages, key=lambda x: (-packages[x], x))[0]
        candidates.append(dict(commit=commit, pr=int(pr[1]), title=title, issues=linked,
                               primary=primary, packages=sorted(packages),
                               issue_context=[dict(number=n, title=issues[n]["title"], body=issues[n]["body"],
                                                   url=issues[n]["html_url"]) for n in linked],
                               merge_message=body))
    # Uniform sampling of fixes weights each primary package by its fix count.
    candidates.sort(key=lambda c: c["commit"])
    random.Random(SEED).shuffle(candidates)
    out = dict(base=git("rev-parse", BASE).strip(), seed=SEED,
               pool="First-parent merged PRs linked by closing keywords to closed bug-labelled issues, with changed non-loop crate src files; labels and issue bodies retrieved 2026-12-27.",
               package_counts=dict(sorted(collections.Counter(c["primary"] for c in candidates).items())),
               candidates=candidates)
    destination = ROOT / "research/bug-replay/sample.json"
    destination.write_text(json.dumps(out, indent=2) + "\n")
    print(len(candidates), out["package_counts"])
    for rank, c in enumerate(candidates[:100], 1):
        print(rank, c["commit"][:9], c["packages"], c["title"], c["issues"])


if __name__ == "__main__":
    main()
