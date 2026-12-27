#!/usr/bin/env python3
"""Inventory literal Rust test attributes; this is not a test-harness list."""
import csv
import pathlib
import re
import sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
ATTRIBUTE = re.compile(r'^\s*#\s*\[\s*test\s*\]')


def inventory(root):
    for base in [root / "crates", root / "xtask"]:
        for path in sorted(base.rglob("*.rs")):
            relative = path.relative_to(root)
            parts = relative.parts
            package_dir = root / "crates" / parts[1] if parts[0] == "crates" else root / "xtask"
            manifest = package_dir / "Cargo.toml"
            if not manifest.exists():
                continue
            # Workspace member names are read from their manifests, not directories.
            import tomllib
            package = tomllib.loads(manifest.read_text())["package"]["name"]
            for number, line in enumerate(path.read_text().splitlines(), 1):
                if ATTRIBUTE.match(line):
                    yield package, relative.as_posix(), number


if __name__ == "__main__":
    writer = csv.writer(sys.stdout, lineterminator="\n")
    writer.writerow(["package", "path", "line"])
    writer.writerows(inventory(ROOT))
