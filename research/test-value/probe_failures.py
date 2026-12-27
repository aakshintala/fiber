#!/usr/bin/env python3
"""Find failure-like test lines in the locally archived probe-job logs."""
import csv
import io
import pathlib
import re
import sys
import zipfile

ROOT = pathlib.Path(__file__).resolve().parents[2]


def matches(archive):
    with zipfile.ZipFile(archive) as outer:
        for run in sorted(n for n in outer.namelist() if n.endswith('.zip')):
            with zipfile.ZipFile(io.BytesIO(outer.read(run))) as inner:
                for name in sorted(n for n in inner.namelist() if n.endswith('.txt')):
                    for number, line in enumerate(inner.read(name).decode('utf-8', errors='replace').splitlines(), 1):
                        if re.search(r'\b(?:FAIL|FAILED|failure)\b', line, re.I) and re.search(r'test|nextest', line, re.I):
                            yield run, name, number, line


if __name__ == '__main__':
    writer = csv.writer(sys.stdout, lineterminator='\n')
    writer.writerow(['run', 'log', 'line', 'text'])
    writer.writerows(matches(ROOT / 'research/ci-probe-logs/runs.zip'))
