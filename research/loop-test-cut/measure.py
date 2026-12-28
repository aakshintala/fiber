#!/usr/bin/env python3
"""Measure which test set catches a past fix taken back out.

Usage, always inside a build slot, from a checkout holding this directory:

    python3 -I measure.py setup            make the two scratch copies
    python3 -I measure.py baseline         one timed build and run of each set
    python3 -I measure.py fix [--stop-after S [--since EPOCH]] <commit>...
                                           take each fix out alone and measure;
                                           start none more than S seconds after
                                           EPOCH (default: now)

Copies and build directories go under $TMPDIR. Results go to results/. A
commit already in results/results.tsv or results/unbuildable.tsv is left
alone, so a stopped run resumes. Never give `fix` a commit that changes which
process or process group is signalled or killed.
"""

import os
import pathlib
import re
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

HERE = pathlib.Path(__file__).resolve().parent
sys.dont_write_bytecode = True
sys.path.insert(0, str(HERE))
from count import item_end, strip  # noqa: E402

BASE = "9584cbfc0e054c56d2a74dab78918cb037e532b4"
SCRATCH = pathlib.Path(os.environ["TMPDIR"])
SETS = {"original": 3578, "smaller": 255}
RESULTS = HERE / "results" / "results.tsv"
UNBUILDABLE = HERE / "results" / "unbuildable.tsv"
PRODUCT = [
    "crates/loop/src",
    ":(exclude)*_tests.rs",
    ":(exclude)*/tests.rs",
    ":(exclude)*/test_world.rs",
]
HEADER = "fix\tset\ttests_run\tcaught\tfailed_twice\tfailed_once\tbuild_s\trun_s\tbase_lines\n"


def tree(name):
    return SCRATCH / f"loop-2253-{name}"


def sh(args, cwd, check=True, **kw):
    done = subprocess.run(args, cwd=cwd, capture_output=True, text=True, **kw)
    if check and done.returncode:
        sys.exit(f"{args}: exit {done.returncode}\n{done.stderr[-3000:]}")
    return done


def cargo(name, args, target=None):
    env = dict(os.environ)
    env["CARGO_TARGET_DIR"] = str(target or SCRATCH / f"loop-2253-target-{name}")
    started = time.monotonic()
    done = sh(["cargo", "nextest", "run", "-p", "loop", *args], tree(name), check=False, env=env)
    return done, time.monotonic() - started


def junit(name):
    found = [
        p
        for root in (tree(name) / "target", SCRATCH / f"loop-2253-target-{name}")
        for p in root.glob("**/nextest/default/junit.xml")
    ]
    return max(found, key=lambda p: p.stat().st_mtime)


def run_set(name, target=None):
    """Run the whole set: (tests run, failed (binary, test) pairs, seconds)."""
    started = time.time()
    done, _ = cargo(name, ["--no-fail-fast"], target)
    if done.returncode not in (0, 100):
        sys.exit(f"{name}: nextest exit {done.returncode}\n{done.stderr[-3000:]}")
    report = junit(name)
    if report.stat().st_mtime < started - 1:
        sys.exit(f"{name}: stale junit report {report}")
    root = ET.parse(report).getroot()
    count, failed = 0, []
    for suite in root.iter("testsuite"):
        for case in suite.iter("testcase"):
            count += 1
            if case.find("failure") is not None or case.find("error") is not None:
                failed.append((suite.get("name"), case.get("name")))
    if count != SETS[name]:
        sys.exit(f"{name}: {count} tests ran, not {SETS[name]}; the run does not count")
    return count, failed, float(root.get("time"))


def fails_again(name, binary, test):
    done, _ = cargo(name, ["-E", f"binary_id(={binary}) & test(={test})"])
    if " 1 test run:" not in done.stderr:
        sys.exit(f"{name}: rerun of {binary} {test} did not run one test\n{done.stderr[-2000:]}")
    return done.returncode != 0


def restore(name):
    sh(["git", "reset", "--hard", "-q", "HEAD"], tree(name))
    sh(["git", "clean", "-fdq", "-e", "target"], tree(name))


def base_lines():
    """The base lines a reversal changed, as file:first-last."""
    diff = sh(["git", "diff", "-U0", "HEAD", "--", "crates/loop/src"], tree("original")).stdout
    out, path = [], None
    for line in diff.splitlines():
        if line.startswith("--- "):
            path = line[6:] if line.startswith("--- a/") else None
        elif line.startswith("@@") and path:
            start, _, length = line.split()[1][1:].partition(",")
            first, count = int(start), int(length or 1)
            if count <= 1:
                out.append(f"{path}:{first}")
            else:
                out.append(f"{path}:{first}-{first + count - 1}")
    return " ".join(out)


def done_already(commit):
    for table in (RESULTS, UNBUILDABLE):
        if table.exists():
            if any(line.startswith(commit + "\t") for line in table.read_text().splitlines()):
                return True
    return False


def measured():
    lines = RESULTS.read_text().splitlines()[1:] if RESULTS.exists() else []
    return len({line.split("\t")[0] for line in lines})


def unbuildable(commit, reason):
    with UNBUILDABLE.open("a") as out:
        out.write(f"{commit}\t{reason}\n")
    print(f"{commit} SKIPPED: {reason}", flush=True)


def test_lines(text):
    """The 1-based lines of `text` under #[cfg(test)]."""
    _, shape = strip(text)
    out = set()
    for found in re.finditer(r"#\[cfg\((?:test|all\(test\b[^\]]*)\)\]", shape):
        first = shape.count("\n", 0, found.start())
        last = shape.count("\n", 0, item_end(shape, found.end()) - 1)
        out.update(range(first + 1, last + 2))
    return out


class Mixed(Exception):
    pass


def product_patch(commit):
    """The fix's diff under crates/loop/src, without test files or test hunks."""
    where = tree("original")
    diff = sh(["git", "diff", f"{commit}^", commit, "--", *PRODUCT], where).stdout
    out = []
    for part in re.split(r"(?m)^(?=diff --git )", diff):
        if not part:
            continue
        head, *hunks = re.split(r"(?m)^(?=@@ )", part)
        path = head.split("\n", 1)[0].split(" b/")[1]
        old, new = (
            test_lines(sh(["git", "show", f"{rev}:{path}"], where, check=False).stdout)
            for rev in (f"{commit}^", commit)
        )
        kept = []
        for hunk in hunks:
            found = re.match(r"@@ -(\d+)(?:,\d+)? \+(\d+)", hunk)
            o, n, flags = int(found[1]), int(found[2]), []
            for line in hunk.split("\n")[1:]:
                # A changed blank line is neither product nor test.
                if line[:1] == "-":
                    if line[1:].strip():
                        flags.append(o in old)
                    o += 1
                elif line[:1] == "+":
                    if line[1:].strip():
                        flags.append(n in new)
                    n += 1
                elif line[:1] == " ":
                    o, n = o + 1, n + 1
            if any(flags) and not all(flags):
                raise Mixed(path)
            if not any(flags):
                kept.append(hunk)
        if kept or not hunks:
            out.append(head + "".join(kept))
    return "".join(out)


def measure(commit):
    if done_already(commit):
        return
    try:
        patch = product_patch(commit)
    except Mixed as found:
        return unbuildable(commit, f"a hunk of {found} mixes product and test lines")
    if not patch:
        return unbuildable(commit, "no product change under crates/loop/src")
    patch_file = SCRATCH / "loop-2253-fix.patch"
    patch_file.write_text(patch)
    try:
        builds = {}
        for name in SETS:
            restore(name)
            applied = sh(["git", "apply", "-R", "--3way", str(patch_file)], tree(name), check=False)
            if applied.returncode:
                return unbuildable(commit, f"does not come out cleanly of the {name} copy")
        lines = base_lines()
        for name in SETS:
            built, seconds = cargo(name, ["--no-run"])
            if built.returncode:
                errors = [l for l in built.stderr.splitlines() if l.startswith("error")]
                return unbuildable(commit, f"the {name} set does not build: {errors[0] if errors else '?'}")
            builds[name] = seconds
        rows = []
        for name in SETS:
            count, failed, seconds = run_set(name)
            twice, once = [], []
            for binary, test in failed:
                (twice if fails_again(name, binary, test) else once).append(f"{binary} {test}")
            rows.append(
                f"{commit}\t{name}\t{count}\t{'yes' if twice else 'no'}\t{';'.join(twice)}\t"
                f"{';'.join(once)}\t{builds[name]:.1f}\t{seconds:.1f}\t{lines}\n"
            )
            print(f"{commit} {name}: {len(twice)} failed twice, {len(once)} once", flush=True)
        if not RESULTS.exists():
            RESULTS.write_text(HEADER)
        with RESULTS.open("a") as out:
            out.writelines(rows)
    finally:
        for name in SETS:
            restore(name)


def setup():
    source = os.environ.get("YARD_WORKTREE") or str(HERE.parent.parent)
    for name in SETS:
        if tree(name).exists():
            sys.exit(f"{tree(name)} exists; remove it first")
        sh(["git", "clone", "-q", "--shared", "--no-checkout", source, str(tree(name))], SCRATCH)
        sh(["git", "checkout", "-q", "--detach", BASE], tree(name))
    env = dict(os.environ, CARGO_TARGET_DIR=str(SCRATCH / "loop-2253-target-cut"))
    cut = sh(
        [sys.executable, "-I", str(HERE / "cut.py"), str(tree("smaller")), str(HERE / "kept-tests.txt")],
        HERE,
        env=env,
    )
    print(cut.stdout[-500:])
    sh(["git", "add", "-A", "crates"], tree("smaller"))
    sh(
        ["git", "-c", "user.name=scratch", "-c", "user.email=scratch@invalid", "commit", "-qm", "smaller set"],
        tree("smaller"),
    )
    print(sh(["git", "rev-parse", "HEAD:crates/loop"], tree("smaller")).stdout)


def baseline():
    rows = ["set\ttests_run\tfailed\tbuild_s\trun_s\n"]
    for name in SETS:
        empty = SCRATCH / f"loop-2253-target-{name}"
        if empty.exists():
            sys.exit(f"{empty} exists; a timed build starts from an empty directory")
        built, seconds = cargo(name, ["--no-run"])
        if built.returncode:
            sys.exit(built.stderr[-3000:])
        count, failed, run = run_set(name)
        rows.append(f"{name}\t{count}\t{';'.join(t for _, t in failed)}\t{seconds:.1f}\t{run:.1f}\n")
        print(rows[-1], flush=True)
    (HERE / "results" / "baseline.tsv").write_text("".join(rows))


if __name__ == "__main__":
    command, rest = sys.argv[1], sys.argv[2:]
    if command == "setup":
        setup()
    elif command == "baseline":
        baseline()
    elif command == "fix":
        options = {"--stop-after": None, "--since": time.time()}
        while rest and rest[0] in options:
            options[rest[0]] = float(rest[1])
            rest = rest[2:]
        for commit in rest:
            commit = sh(["git", "rev-parse", "--short=9", commit], HERE).stdout.strip()
            if done_already(commit):
                continue
            limit = options["--stop-after"]
            if limit is not None and time.time() - options["--since"] > limit:
                print(f"time limit: {commit} and later not started")
                break
            if measured() >= 20:
                print(f"20 fixes measured: {commit} and later not started")
                break
            measure(commit)
    else:
        sys.exit(__doc__)
