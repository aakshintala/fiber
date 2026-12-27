import importlib.util
import io
import pathlib
import tempfile
import unittest
import zipfile

spec = importlib.util.spec_from_file_location('probe_failures', pathlib.Path(__file__).with_name('probe_failures.py'))
probe = importlib.util.module_from_spec(spec)
spec.loader.exec_module(probe)


class ProbeTests(unittest.TestCase):
    def test_finds_failure_candidates_in_nested_logs(self):
        nested = io.BytesIO()
        with zipfile.ZipFile(nested, 'w') as archive:
            archive.writestr('job.txt', 'test result: ok\ntest widget ... FAILED\n')
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'outer.zip'
            with zipfile.ZipFile(path, 'w') as archive:
                archive.writestr('probe/run-1.zip', nested.getvalue())
            self.assertEqual(list(probe.matches(path)), [('probe/run-1.zip', 'job.txt', 2, 'test widget ... FAILED')])


if __name__ == '__main__':
    unittest.main()
