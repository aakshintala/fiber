#!/usr/bin/env python3
"""Count product and test lines of one crate, without blanks and comments.

Usage: python3 -I count.py <crate-dir> [--files]

A line counts when it holds anything but whitespace outside a comment.
Line comments, doc comments and (nested) block comments are removed; string
and character literals are kept, so a `//` inside a string is code.

Test lines are:
- every file under tests/ and examples/ (the jigs),
- under src/, every file named tests.rs, *_tests.rs or test_world.rs,
- in every other src/ file, each item, statement or field under
  #[cfg(test)], from the attribute to the end of what it gates.
Product lines are all other lines under src/. Only .rs files are counted.
"""

import pathlib
import re
import sys

LITERAL = re.compile(
    r"""(?P<line>//[^\n]*)
      |(?P<block>/\*)
      |(?P<raw>\b[bc]?r(?P<hashes>\#*)".*?"(?P=hashes))
      |(?P<str>"(?:\\.|[^"\\])*")
      |(?P<char>'(?:\\u\{[0-9a-fA-F_]+\}|\\x[0-9a-fA-F]{2}|\\.|[^'\\\n])')
    """,
    re.S | re.X,
)


def strip(text):
    """Return (code, shape): comments removed, and also literals blanked."""
    code, shape, pos = [], [], 0
    while True:
        found = LITERAL.search(text, pos)
        if not found:
            code.append(text[pos:])
            shape.append(text[pos:])
            return "".join(code), "".join(shape)
        code.append(text[pos : found.start()])
        shape.append(text[pos : found.start()])
        end = found.end()
        if found["block"]:
            depth = 1
            for mark in re.compile(r"/\*|\*/").finditer(text, end):
                depth += 1 if mark[0] == "/*" else -1
                end = mark.end()
                if depth == 0:
                    break
        if found["line"] or found["block"]:
            gap = "\n" * text.count("\n", found.start(), end)
            code.append(gap or " ")
            shape.append(gap or " ")
        else:
            code.append(text[found.start() : end])
            shape.append(re.sub(r"[^\n]", "_", text[found.start() : end]))
        pos = end


def item_end(shape, start):
    """Index just past what the attribute ending at `start` gates."""
    depth = 0
    for at in range(start, len(shape)):
        char = shape[at]
        if char in "([{":
            depth += 1
        elif char in ")]}":
            depth -= 1
            if depth < 0:
                return at
            if depth == 0 and char == "}":
                return at + 1
        elif char in ";," and depth == 0:
            # A comma inside generics of a `fn` header is not the end.
            head = shape[start:at]
            if char == "," and re.search(r"\b(fn|impl|struct|enum|const|static|type)\b", head):
                continue
            return at + 1
    return len(shape)


def count(path, is_test_file):
    code, shape = strip(path.read_text())
    lines = code.split("\n")
    filled = {n for n, line in enumerate(lines) if line.strip()}
    if is_test_file:
        return 0, len(filled)
    gated = set()
    for found in re.finditer(r"#\[cfg\((?:test|all\(test\b[^\]]*)\)\]", shape):
        first = shape.count("\n", 0, found.start())
        last = shape.count("\n", 0, item_end(shape, found.end()) - 1)
        gated.update(range(first, last + 1))
    return len(filled - gated), len(filled & gated)


def main():
    crate = pathlib.Path(sys.argv[1])
    totals = {"product": 0, "unit": 0, "integration": 0, "helpers": 0}
    rows = []
    for top in ("src", "tests", "examples"):
        for path in sorted((crate / top).rglob("*.rs")):
            name = path.relative_to(crate).as_posix()
            helper = (
                top == "examples"
                or name.startswith("tests/support/")
                or path.name == "test_world.rs"
            )
            test_file = top != "src" or bool(
                re.fullmatch(r"(.*_)?tests\.rs|test_world\.rs", path.name)
            )
            product, test = count(path, test_file)
            kind = "helpers" if helper else "unit" if top == "src" else "integration"
            totals["product"] += product
            totals[kind] += test
            rows.append((name, product, test))
    if "--files" in sys.argv:
        for row in rows:
            print("%s\t%d\t%d" % row)
    tests = totals["unit"] + totals["integration"] + totals["helpers"]
    for key, value in totals.items():
        print(f"{key}: {value}")
    print(f"tests total: {tests}")
    print(f"test lines per product line: {tests / totals['product']:.2f}")


if __name__ == "__main__":
    main()
