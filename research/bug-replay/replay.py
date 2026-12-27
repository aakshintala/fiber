#!/usr/bin/env python3
"""Replay reviewed product-only fixes on one base; run only inside a build slot.

Usage: python3 -I research/bug-replay/replay.py [--seconds 2900] [--limit 80]
Each result is saved before starting the next fix; later runs resume the ledger
in a new, private scratch tree, never reusing a previous tree. Restoration checks
that Git identifies that tree as its own top level before resetting it.
Worktrees, patches and raw logs live under TMPDIR; only the anonymized measurement ledger is published.
No fix is started after --seconds, so that a run ends within a one-hour slot.
The extractor follows research/loop-test-cut/measure.py and shares its Rust
cfg(test) parser. No cargo-mutants invocation is made.
"""
import argparse
import importlib.util
import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile
import time
import xml.etree.ElementTree as ET

sys.dont_write_bytecode = True
HERE = pathlib.Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SCRATCH = pathlib.Path(tempfile.mkdtemp(prefix="bug-replay-", dir=os.environ["TMPDIR"]))
TREE = SCRATCH / "tree"
LEDGER = HERE / "results.json"
SPEC = importlib.util.spec_from_file_location("old_replay", HERE.parent / "loop-test-cut/measure.py")
OLD = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(OLD)
OLD.tree = lambda name: TREE


def sh(args, cwd=TREE, check=True, **kwargs):
    done = subprocess.run(args, cwd=cwd, text=True, capture_output=True, **kwargs)
    if check and done.returncode:
        raise RuntimeError(f"{args[0]} exited {done.returncode}: {done.stderr[-2000:]}")
    return done


def save(data):
    temp = LEDGER.with_suffix(".json.tmp")
    temp.write_text(json.dumps(data, indent=2) + "\n")
    temp.replace(LEDGER)


def restore():
    top = pathlib.Path(sh(["git", "rev-parse", "--show-toplevel"]).stdout.strip()).resolve()
    if top != TREE.resolve() or top == ROOT.resolve():
        raise RuntimeError("refusing to restore outside this run's scratch tree")
    sh(["git", "reset", "--hard", "-q", "HEAD"])
    sh(["git", "clean", "-fdq", "-e", "target"])


def patch_of(commit):
    names = sh(["git", "diff", "--name-only", f"{commit}^", commit], cwd=ROOT).stdout.splitlines()
    paths = [p for p in names if re.match(r"crates/(?!loop/)[^/]+/src/", p)
             and not p.endswith(("_tests.rs", "/tests.rs", "/test_world.rs"))]
    OLD.PRODUCT = paths
    # The original extractor reads both revisions from the source repository.
    OLD.tree = lambda name: ROOT
    try:
        return OLD.product_patch(commit)
    finally:
        OLD.tree = lambda name: TREE


def packages_of(patch):
    return sorted(set(re.findall(r"^diff --git a/crates/([^/]+)/", patch, re.M)))


def cargo(args, label):
    env = dict(os.environ)
    env.setdefault("CARGO_TARGET_DIR", str(SCRATCH / "target"))
    target = pathlib.Path(env["CARGO_TARGET_DIR"])
    if not target.is_absolute():
        env["CARGO_TARGET_DIR"] = str(TREE / target)
    started = time.monotonic()
    command = ["cargo", *args]
    done = sh(command, check=False, env=env)
    seconds = round(time.monotonic() - started, 3)
    (SCRATCH / f"{label}.log").write_text(done.stdout + done.stderr)
    return done, seconds, env


def flags(packages):
    return [arg for p in packages for arg in ("-p", "log@0.0.0" if p == "log" else p)]


def run_tests(packages, label, expression=None):
    args = ["nextest", "run", *flags(packages), "--no-fail-fast", "--test-threads", "4"]
    if expression:
        args += ["-E", expression]
    started = time.time()
    done, seconds, env = cargo(args, label)
    if done.returncode not in (0, 100):
        raise RuntimeError(f"nextest exited {done.returncode}: {done.stderr[-2000:]}")
    # nextest keeps its reports in the workspace, whatever CARGO_TARGET_DIR says.
    report = TREE / "target/nextest/default/junit.xml"
    if not report.exists() or report.stat().st_mtime < started - 1:
        raise RuntimeError("nextest did not write a fresh JUnit report")
    root = ET.parse(report).getroot()
    cases = []
    for suite in root.iter("testsuite"):
        for case in suite.findall("testcase"):
            cases.append(dict(binary=suite.get("name"), test=case.get("name"),
                              failed=case.find("failure") is not None or case.find("error") is not None))
    if not cases:
        raise RuntimeError("nextest report contains no tests")
    return dict(command="cargo " + " ".join(args), tests=len(cases), seconds=seconds,
                failed=[dict(binary=c["binary"], test=c["test"]) for c in cases if c["failed"]])


def measure(candidate, rank, result, data):
    """Reverse one fix in the scratch tree, fill in result, and say if it was measured."""
    try:
        patch = patch_of(candidate["commit"])
    except OLD.Mixed as error:
        result.update(status="excluded", reason=f"Product and test changes share a hunk in {error}.")
        return 0
    if not patch:
        result.update(status="excluded", reason="No non-loop product-only patch remains.")
        return 0
    # Follow the earlier replay's process-safety exclusion. Removing a
    # group identity or guarded signalling check is unsafe on a shared system.
    if re.search(r"^[+-].*(?:SIGKILL|SIGTERM|Signal::|group::signal|kill_group|killpg|process_group|group_empties)", patch, re.M):
        result.update(status="excluded", reason="Changes process signalling or group cleanup; excluded for replay safety as in the prior method.")
        return 0
    patch_path = SCRATCH / f"{rank}.patch"
    patch_path.write_text(patch)
    result["packages"] = packages = packages_of(patch)
    applied = sh(["git", "apply", "-R", "--3way", "--check", str(patch_path)], check=False)
    if applied.returncode:
        result.update(status="excluded", reason="Product-only reversal does not apply cleanly on the fixed base.")
        return 0
    for package in packages:
        if package not in data["baselines"]:
            # Fixture examples are explicitly required by the testing docs.
            fixture_packages = ["fakes"] + (["main"] if package == "main" else [])
            for fixture in fixture_packages:
                done, _, _ = cargo(["build", "-p", fixture, "--examples"], f"fixtures-{fixture}")
                if done.returncode:
                    raise RuntimeError(f"fixture build exited {done.returncode}: {done.stderr[-2000:]}")
            data["baselines"][package] = run_tests([package], f"baseline-{package}")
            save(data)
    sh(["git", "apply", "-R", "--3way", str(patch_path)])
    diff = sh(["git", "diff", "HEAD", "--stat"]).stdout.strip()
    result["diff_stat"] = diff
    built, seconds, _ = cargo(["nextest", "run", *flags(packages), "--no-run"], f"{rank}-build")
    result["build_seconds"] = seconds
    if built.returncode:
        errors = [line for line in built.stderr.splitlines() if line.startswith("error")]
        result.update(status="excluded", reason="Reversal does not build: " + (errors[0] if errors else "cargo returned a build failure"))
    else:
        run = run_tests(packages, f"{rank}-run")
        result["run"] = run
        baseline_failed = {(f["binary"], f["test"]) for package in packages
                           for f in data["baselines"][package]["failed"]}
        confirmed, once, known = [], [], []
        for index, failed in enumerate(run["failed"]):
            binary, test = failed["binary"], failed["test"]
            if (binary, test) in baseline_failed:
                known.append(failed)
                continue
            expression = f"binary_id(={binary}) & test(={test})"
            alone = run_tests(packages, f"{rank}-alone-{index}", expression)
            if alone["tests"] != 1:
                raise RuntimeError("isolated confirmation did not select exactly one test")
            failed["alone_seconds"] = alone["seconds"]
            failed["confirmation_command"] = alone["command"]
            (confirmed if alone["failed"] else once).append(failed)
        result.update(status="measured", confirmed=confirmed, failed_once=once, baseline_failures=known)
        print(f"  measured: {run['tests']} tests, {len(confirmed)} confirmed failures, {len(once)} unconfirmed", flush=True)
    return int(result["status"] == "measured")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--seconds", type=int, default=2900)
    parser.add_argument("--limit", type=int, default=80)
    options = parser.parse_args()
    manifest = json.loads((HERE / "sample.json").read_text())
    reviews = {}
    for line in (HERE / "review.txt").read_text().splitlines():
        if line and not line.startswith("#"):
            rank, harm, impact = line.split("|", 2)
            reviews[int(rank)] = (harm, impact)
    data = json.loads(LEDGER.read_text()) if LEDGER.exists() else dict(
        base=manifest["base"], seed=manifest["seed"], baselines={}, attempts=[],
        dependent_scope="Owning packages only; dependent package suites were not run within the replay time budget.")
    # A detached local clone preserves the fixed base and full patch history.
    sh(["git", "clone", "--shared", "--no-checkout", str(ROOT), str(TREE)], cwd=ROOT)
    sh(["git", "checkout", "--detach", manifest["base"]])
    if sh(["git", "rev-parse", "HEAD"]).stdout.strip() != manifest["base"]:
        raise RuntimeError("scratch tree is not at the fixed base")
    started = time.monotonic()
    count = sum(a.get("status") == "measured" for a in data["attempts"])
    completed = {a["rank"] for a in data["attempts"]}
    data.pop("interruption", None)
    errors = 0
    try:
        for rank, candidate in enumerate(manifest["candidates"], 1):
            if rank in completed:
                continue
            if count >= options.limit or time.monotonic() - started >= options.seconds:
                break
            if rank not in reviews:
                break
            harm, impact = reviews[rank]
            result = dict(rank=rank, commit=candidate["commit"], pr=candidate["pr"],
                          issues=candidate["issues"], harm=harm, impact=impact)
            if harm == "omit":
                result.update(status="not noticeable", reason=impact)
                data["attempts"].append(result)
                save(data)
                continue
            print(f"{rank}: {candidate['commit'][:9]} {harm}: {impact}", flush=True)
            restore()
            try:
                count += measure(candidate, rank, result, data)
                errors = 0
            except Exception as error:
                errors += 1
                if errors == 3:
                    raise
                result.update(status="error", reason=str(error)[-600:])
                print(f"  error: {error}", flush=True)
            data["attempts"].append(result)
            data["elapsed_seconds"] = round(time.monotonic() - started, 3)
            save(data)
        restore()
        data["stop"] = dict(measured=count, elapsed_seconds=round(time.monotonic() - started, 3),
                            reason="limit" if count >= options.limit else "time budget or end of reviewed candidates")
        save(data)
        print(json.dumps(data["stop"]), flush=True)
    except Exception as error:
        restore()
        data["interruption"] = str(error)
        save(data)
        print(str(error), file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
