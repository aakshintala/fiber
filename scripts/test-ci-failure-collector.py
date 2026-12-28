#!/usr/bin/env python3
"""Exercise the CI failed-test collector with a missing JUnit file."""
import os
from pathlib import Path
import subprocess
import tempfile
import unittest


class CollectorTests(unittest.TestCase):
    def test_collector_scheduling_guard(self):
        workflow = Path('.github/workflows/ci.yml').read_text()
        collector = workflow.split('\n  test_linux:\n', 1)[1].split('\n    strategy:', 1)[0]
        condition = next(line.strip() for line in collector.splitlines() if line.startswith('    if:'))
        self.assertEqual(condition, "if: ${{ !cancelled() && needs.select.result == 'success' && fromJSON(needs.select.outputs.jobs).test_linux && (github.event_name != 'pull_request' || needs.test_archive.result == 'success') }}")

    def test_journey_scheduling_guard(self):
        workflow = Path('.github/workflows/ci.yml').read_text()
        journey = workflow.split('\n  journey:\n', 1)[1]
        condition = journey.split('    if: >-\n', 1)[1].split('    runs-on:', 1)[0]
        self.assertIn('!cancelled()', condition)
        self.assertIn("&& needs.test_linux.result == 'success'", condition)

    def test_partition_package_install_timeout(self):
        workflow = Path('.github/workflows/ci.yml').read_text()
        step = workflow.split('      - name: Enable timeout stack traces\n', 1)[1].split('      - name:', 1)[0]
        self.assertIn('        timeout-minutes: 5\n', step)

    def run_missing_junit(self, runner, complete=True):
        workflow = Path('.github/workflows/ci.yml').read_text()
        extractor = workflow.split("          cat >\"${{ runner.temp }}/new-breaks/extract.py\" <<'PYEOF'\n", 1)[1].split('          PYEOF\n', 1)[0]
        extractor = ''.join(line[10:] for line in extractor.splitlines(keepends=True))
        hub = workflow.split('      - name: Extract the hub run\'s failed tests\n', 1)[1].split('        run: |\n', 1)[1].split('      #', 1)[0]
        hub = ''.join(line[10:] for line in hub.splitlines(keepends=True))
        with tempfile.TemporaryDirectory() as tmp:
            directory = Path(tmp) / 'new-breaks'
            directory.mkdir()
            (directory / 'extract.py').write_text(extractor)
            hub = hub.replace('${{ runner.temp }}', tmp).replace('${{ matrix.runner }}', runner)
            if complete:
                parts = Path(tmp) / 'parts'
                parts.mkdir()
                (parts / 'head-failures.txt').touch()
            env = dict(os.environ, RUNNER_TEMP=tmp, JUNIT=str(Path(tmp) / 'missing.xml'), OUT=str(directory / 'head-failures.txt'))
            result = subprocess.run(['bash', '-e', '-c', hub], env=env, capture_output=True, text=True)
            if complete or runner != 'ubuntu-24.04':
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual((directory / 'head-failures.txt').read_text(), '')
            else:
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((directory / 'head-failures.txt').exists())

    def test_missing_junit_leaves_empty_failure_list(self):
        self.run_missing_junit('macos-14', complete=False)

    def test_linux_missing_junit_with_complete_parts_leaves_empty_failure_list(self):
        self.run_missing_junit('ubuntu-24.04')

    def test_linux_missing_partition_report_fails(self):
        self.run_missing_junit('ubuntu-24.04', complete=False)


if __name__ == '__main__':
    unittest.main()
