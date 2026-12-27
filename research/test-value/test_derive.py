"""Small input fixtures prevent misleading failure and cost totals in the report."""
import csv
import json
import pathlib
import subprocess
import sys
import tempfile
import unittest


class DeriveTests(unittest.TestCase):
    def test_report_cli_counts_failures_not_base_execution_or_collection_markers(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            source, out = root / 'source', root / 'out'
            source.mkdir()
            out.mkdir()

            def put(name, fields, rows):
                with (source / name).open('w') as f:
                    writer = csv.writer(f)
                    writer.writerow(fields)
                    writer.writerows(rows)

            put('junit-failures.csv', ['artifact', 'run', 'created', 'binary', 'test', 'kind'],
                [[str(i), '1', '2026-12-23', 'loop::reviewer' if i < 30 else 'tools',
                  'sample_old_request', 'failure'] for i in range(60)])
            fields = ['artifact', 'run', 'created', 'branch', 'sha', 'file', 'line']
            put('new-breaks.csv', fields, [
                ['1', '1', '2026-12-22', 'main', 'sha', 'head-failures.txt', 'tools failed_one'],
                ['1', '1', '2026-12-22', 'main', 'sha', 'base-executed.txt', 'tools only_executed']])
            put('flaky-tests-macos-26.csv', fields, [
                ['2', '2', '2026-12-21', 'main', 'sha', 'collection-complete-macos-26.txt', 'true'],
                ['2', '2', '2026-12-21', 'main', 'sha', 'flaky-tests-macos-26.txt',
                 'tools failed_one\tmessage']])
            put('flaky-tests-ubuntu-24.04-arm.csv', fields, [])
            put('issues.csv', ['number', 'title', 'labels'], [['10', 'Flaky test: failed_one', 'bug']])
            put('test-seconds.csv', ['binary', 'test', 'runs', 'mean_seconds', 'max_seconds'],
                [['tools', 'fast', '2', '1', '2'], ['tools', 'slow', '2', '3', '4']])
            (source / 'bug-issues.jsonl').write_text('\n'.join(json.dumps(
                {'number': 6604, 'title': 'Import digit', 'body': 'Typed text is consumed'})
                for _ in range(60)) + '\n' + json.dumps(
                    {'number': 999, 'title': 'Flaky test: excluded', 'body': 'Intermittent test'}))
            subprocess.run([sys.executable, str(pathlib.Path(__file__).with_name('derive.py')),
                            str(source), str(out)], check=True)

            def read(name):
                with (out / name).open() as f:
                    return list(csv.DictReader(f))

            failed = read('failed-tests.csv')
            self.assertEqual([(r['binary'], r['test'], r['records']) for r in failed],
                             [('loop::reviewer', 'sample_old_request', '30'),
                              ('tools', 'failed_one', '2'),
                              ('tools', 'sample_old_request', '30')])
            self.assertEqual(failed[1]['flake_issues'], '10')
            self.assertEqual(failed[1]['first'], '2026-12-21')
            self.assertEqual(read('package-seconds.csv'), [dict(package='tools', tests='2',
                             mean_seconds_per_test='2.000', sum_mean_seconds='4.000')])
            self.assertEqual(read('slowest-100.csv')[0]['test'], 'slow')
            verdicts = [r['verdict'] for r in read('failure-sample.csv')]
            self.assertEqual(verdicts.count('out-of-date test'), 30)
            self.assertEqual(verdicts.count('unknown'), 30)
            self.assertEqual(len(read('bug-sample.csv')), 60)
            self.assertEqual(read('bug-sample.csv')[0]['harm'], 'wrong but noticed at once')
            self.assertEqual(read('bug-sample.csv')[0]['cheapest_test'], 'inside a crate')


if __name__ == '__main__':
    unittest.main()
