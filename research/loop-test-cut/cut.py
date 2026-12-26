#!/usr/bin/env python3
"""Rebuild the smaller test set from kept-tests.txt, on a scratch copy.

Usage: python3 -I cut.py <tree> <kept-tests.txt>

At the end it prints the git tree hash of the rebuilt crates/loop, and exits
non-zero when that is not the hash of the fixed set.

<tree> is a git checkout of the base commit that may be thrown away. The
script (1) drops every #[test] of crates/loop not named in the list, the two
jigs and the reviewer-eval tool's tests with their helpers, and every
integration file left with no test, then (2) deletes what the compiler
reports as dead in test code until nothing changes, and (3) runs `cargo fix`
and `cargo fmt`. It needs the toolchain. A unit test file left with no test
stays, with any hook the product code calls.
"""

import json
import os
import pathlib
import re
import subprocess
import sys
import tempfile

# The git tree hash of crates/loop in the fixed smaller set.
EXPECTED = "18844d949c96bcb2630ffe3a3a4bfef3a6dd750e"

sys.dont_write_bytecode = True
sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
from count import item_end, strip  # noqa: E402

TEST_FILE = re.compile(r"(.*_)?tests\.rs|test_world\.rs")
DROPPED_FILES = [
    "examples/review.rs",
    "examples/turn.rs",
    "tests/review_jig.rs",
    "tests/reviewer_eval.rs",
    "tests/turn_jig.rs",
    "tests/support/review.rs",
    "tests/support/reviewer_eval.rs",
]


def is_test_file(crate, path):
    name = path.relative_to(crate).as_posix()
    return not name.startswith("src/") or bool(TEST_FILE.fullmatch(path.name))


def line_of(text, at):
    return text.count("\n", 0, at)


def attributes_start(lines, first):
    """The first line of the attributes and comments above line `first`."""
    at = first
    while at > 0:
        above = lines[at - 1].strip()
        if above.startswith(("#[", "//")):
            at -= 1
        elif above.endswith((")]", "]")) and not above.endswith(("];", "],")):
            back = at - 1
            while back > 0 and not lines[back].lstrip().startswith("#["):
                if not lines[back].strip():
                    return at
                back -= 1
            if not lines[back].lstrip().startswith("#["):
                return at
            at = back
        else:
            break
    return at


def delete_lines(path, ranges):
    lines = path.read_text().split("\n")
    gone = set()
    for first, last in ranges:
        gone.update(range(first, last + 1))
    kept = []
    for number, line in enumerate(lines):
        if number in gone:
            continue
        if not line.strip() and kept and not kept[-1].strip():
            continue
        kept.append(line)
    path.write_text("\n".join(kept).rstrip("\n") + "\n")


def read_kept(listing):
    kept, current = {}, None
    for line in pathlib.Path(listing).read_text().splitlines():
        if line.startswith("## "):
            current = kept.setdefault(line[3:], set())
        elif line and not line.startswith("#"):
            current.update(line.split())
    return kept


def drop_tests(crate, kept):
    found = {}
    for path in sorted([*crate.glob("src/**/*.rs"), *crate.glob("tests/**/*.rs")]):
        name = path.relative_to(crate).as_posix()
        if name in DROPPED_FILES:
            continue
        text = path.read_text()
        _, shape = strip(text)
        lines = text.split("\n")
        ranges = []
        for mark in re.finditer(r"#\[test\]", shape):
            fn = re.compile(r"\bfn\s+(\w+)").search(shape, mark.end())
            if fn[1] in kept.get(name, ()):
                found.setdefault(name, set()).add(fn[1])
                continue
            first = attributes_start(lines, line_of(shape, mark.start()))
            ranges.append((first, line_of(shape, item_end(shape, mark.end()) - 1)))
        if ranges:
            delete_lines(path, ranges)
    missing = {f: n - found.get(f, set()) for f, n in kept.items()}
    missing = {f: n for f, n in missing.items() if n}
    if missing:
        sys.exit(f"named in the list but not in the tree: {missing}")


def drop_jigs(crate):
    for name in DROPPED_FILES:
        (crate / name).unlink()
    manifest = crate / "Cargo.toml"
    text = manifest.read_text()
    text = re.sub(r"# The jigs .*\n(\[\[example\]\]\nname = \"\w+\"\n\n)+", "", text)
    manifest.write_text(text)
    shared = crate / "tests/support/mod.rs"
    text = shared.read_text()
    text = text.replace('#[path = "review.rs"]\npub(crate) mod review;\n', "")
    text = text.replace("pub(crate) mod reviewer_eval;\n", "")
    shared.write_text(text)
    for path in crate.glob("tests/*.rs"):
        if "#[test]" not in strip(path.read_text())[1]:
            path.unlink()


def drop_imports(tree, errors):
    """Take out of its `use` each name whose definition was just deleted."""
    spans = set()
    for error in errors:
        if error["code"]["code"] != "E0432":
            return False
        for span in error["spans"]:
            if span["is_primary"]:
                spans.add((span["file_name"], span["byte_start"], span["byte_end"]))
    for name, first, last in sorted(spans, key=lambda s: (s[0], -s[1])):
        path = tree / name
        source = path.read_bytes()
        leaf = source[first:last].split(b"::")[-1]
        first = last - len(leaf)
        after = re.match(rb"\s*,[ \t]*", source[last:])
        if after:
            last += after.end()
        else:
            before = re.search(rb",\s*$", source[:first])
            first = before.start() if before else first
        path.write_bytes(source[:first] + source[last:])
    return bool(spans)


def build(tree):
    out = subprocess.run(
        ["cargo", "test", "-p", "loop", "--no-run", "--message-format=json"],
        cwd=tree,
        capture_output=True,
        text=True,
    )
    messages, targets = [], {}
    for line in out.stdout.splitlines():
        entry = json.loads(line)
        if entry.get("reason") not in ("compiler-message", "compiler-artifact"):
            continue
        target = entry["target"]
        if "crates/loop/" not in target["src_path"]:
            continue
        key = (target["name"], tuple(target["kind"]), target["src_path"])
        targets[key] = True
        if entry["reason"] == "compiler-message":
            messages.append((key, entry["message"]))
    errors = [m for _, m in messages if m["level"] == "error" and m.get("code")]
    if out.returncode and not drop_imports(tree, errors):
        for _, message in messages:
            if message["level"] == "error":
                print(message["rendered"])
        sys.exit(out.stderr[-3000:])
    if out.returncode:
        return build(tree)
    return messages, list(targets)


def item_ranges(path, line, column):
    """The line ranges of the item named at `line`, and of its impls."""
    text = path.read_text()
    code, shape = strip(text)
    lines = text.split("\n")
    offset = sum(len(x) + 1 for x in shape.split("\n")[:line]) + column
    name = re.match(r"\w+", shape[offset:])
    head = shape.split("\n")[line]
    if not name or not re.search(r"\b(fn|struct|enum|const|static|trait|type)\b", head):
        return []
    spans = [(line, offset - column)]
    if re.search(r"\b(struct|enum|trait)\b", head):
        for found in re.finditer(
            rf"^[ \t]*impl\b[^{{;]*\b{name[0]}\b[^{{;]*\{{", shape, re.M
        ):
            spans.append((line_of(shape, found.start()), found.start()))
    ranges = []
    for first, at in spans:
        end = item_end(shape, at)
        if shape[end : end + 1] == ";":
            end += 1
        ranges.append((attributes_start(lines, first), line_of(shape, end - 1)))
    return ranges


def cfg_test_lines(path):
    _, shape = strip(path.read_text())
    gated = set()
    for found in re.finditer(r"#\[cfg\(test\)\]", shape):
        end = item_end(shape, found.end())
        gated.update(range(line_of(shape, found.start()), line_of(shape, end - 1) + 1))
    return gated


def prune(tree, crate):
    support = sorted(crate.glob("tests/support/*.rs"))
    originals = {path: path.read_text() for path in support}
    for path, text in originals.items():
        path.write_text(text.replace("    dead_code,\n", ""))
    while True:
        messages, targets = build(tree)
        dead = {}
        for target, message in messages:
            if (message.get("code") or {}).get("code") != "dead_code":
                continue
            for span in message["spans"]:
                if not span["is_primary"]:
                    continue
                path = tree / span["file_name"]
                spot = (path.resolve(), span["line_start"] - 1, span["column_start"] - 1)
                dead.setdefault(spot, set()).add(target)
        ranges = {}
        for (path, line, column), seen in dead.items():
            if crate not in path.parents:
                continue
            if "tests/support" in path.as_posix():
                # Dead only if dead in every target that compiles the helper.
                users = [
                    t
                    for t in targets
                    if t[1] == ("test",)
                    and "\nmod support;" in pathlib.Path(t[2]).read_text()
                ]
                if path.name == "events.rs":
                    users += [t for t in targets if t[1] == ("lib",)]
                if len(seen) < len(users):
                    continue
            elif not is_test_file(crate, path) and line not in cfg_test_lines(path):
                continue
            ranges.setdefault(path, []).extend(item_ranges(path, line, column))
        ranges = {path: found for path, found in ranges.items() if found}
        if not ranges:
            break
        print("pruning", sum(map(len, ranges.values())), "items", flush=True)
        for path, found in ranges.items():
            delete_lines(path, found)
    for path in support:
        text = path.read_text()
        path.write_text(text.replace("    missing_docs,\n", "    dead_code,\n    missing_docs,\n", 1))
    subprocess.run(
        ["cargo", "fix", "-p", "loop", "--tests", "--allow-dirty", "--allow-staged"],
        cwd=tree,
        check=True,
    )
    subprocess.run(["cargo", "fmt", "-p", "loop"], cwd=tree, check=True)


def tree_hash(tree):
    """The git tree hash of crates/loop as it stands in the checkout."""
    with tempfile.TemporaryDirectory() as scratch:
        env = {**os.environ, "GIT_INDEX_FILE": f"{scratch}/index"}
        for args in (["add", "-A", "-f", "crates/loop"], ["write-tree", "--prefix=crates/loop/"]):
            out = subprocess.run(
                ["git", "-C", str(tree), *args],
                env=env,
                check=True,
                capture_output=True,
                text=True,
            )
    return out.stdout.strip()


def main():
    tree = pathlib.Path(sys.argv[1]).resolve()
    crate = tree / "crates/loop"
    drop_tests(crate, read_kept(sys.argv[2]))
    drop_jigs(crate)
    prune(tree, crate)
    found = tree_hash(tree)
    print(f"crates/loop tree: {found}")
    if found != EXPECTED:
        sys.exit(f"not the fixed set: expected {EXPECTED}")


if __name__ == "__main__":
    main()
