#!/usr/bin/env python3
"""Exercise the CI failed-test collector with a missing JUnit file."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class CollectorTests(unittest.TestCase):
    def test_missing_junit_leaves_empty_failure_list(self):
        workflow = Path('.github/workflows/ci.yml').read_text()
        extractor = workflow.split("          cat >\"${{ runner.temp }}/new-breaks/extract.py\" <<'PYEOF'\n", 1)[1].split('          PYEOF\n', 1)[0]
        extractor = ''.join(line[10:] for line in extractor.splitlines(keepends=True))
        hub = workflow.split('      - name: Extract the hub run\'s failed tests\n', 1)[1].split('        run: |\n', 1)[1].split('      #', 1)[0]
        hub = ''.join(line[10:] for line in hub.splitlines(keepends=True))
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / 'new-breaks'
            directory.mkdir()
            (directory / 'extract.py').write_text(extractor)
            hub = hub.replace('${{ runner.temp }}', tmp)
            env = dict(os.environ, JUNIT=str(Path(tmp) / 'missing.xml'), OUT=str(directory / 'head-failures.txt'))
            subprocess.run(['bash', '-e', '-c', hub], env=env, check=True)
            self.assertEqual((directory / 'head-failures.txt').read_text(), '')


if __name__ == '__main__':
    unittest.main()
