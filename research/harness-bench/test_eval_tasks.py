"""Exercise task checks against their original and resolved ticket snapshots.

No provider, Docker, or Harbor is used. Historical commits supply the resolved
files, so these tests also check that a real ticket solution passes each oracle.
"""
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

import eval_kit
import eval_protocol

HERE = Path(__file__).resolve().parent
REPO = HERE.parents[1]
REVISIONS = {
    "install-token": ("c9e7a0a6f", ["scripts/install.sh"]),
    "ticket-refactor": ("33a5fdd97", ["xtask/src/main.rs"]),
    "fold-search": ("fd1c83039", ["docs/tui.md"]),
    "review-docs": ("46651dfc4", ["docs/ci.md", "docs/workflow.md"]),
}


class TaskChecks(unittest.TestCase):
    def run_python(self, source, app):
        script = source.read_text().replace("/app/", str(app) + "/")
        return subprocess.run(["python3", "-c", script], cwd=app,
                              capture_output=True, text=True, timeout=20)

    def test_start_and_ticket_resolution(self):
        self.assertEqual(set(eval_kit.TASKS), set(REVISIONS))
        for name, (revision, paths) in REVISIONS.items():
            with self.subTest(task=name), tempfile.TemporaryDirectory() as temp:
                task = eval_kit.TASKS[name]
                app = Path(temp) / "app"
                shutil.copytree(task / "environment" / "app", app)
                visible = task / "environment" / "visible.py"
                hidden = task / "tests" / "test_hidden.py"
                self.assertNotEqual(self.run_python(visible, app).returncode, 0)
                self.assertNotEqual(self.run_python(hidden, app).returncode, 0)
                for path in paths:
                    fixed = subprocess.check_output(
                        ["git", "show", f"{revision}:{path}"], cwd=REPO
                    )
                    (app / path).write_bytes(fixed)
                result = self.run_python(visible, app)
                self.assertEqual(result.returncode, 0, result.stderr)
                result = self.run_python(hidden, app)
                self.assertEqual(result.returncode, 0, result.stderr)
                wrapper = (task / "environment" / "eval-check").read_text()
                self.assertNotIn("/tests", wrapper)
                self.assertIn(eval_protocol.PASS_LINE, wrapper)
                self.assertIn(eval_protocol.FAIL_LINE, wrapper)
                self.assertIn("/opt/eval-visible.py", wrapper)
                self.assertTrue((task / "tests" / "test.sh").exists())

    def test_visible_pass_is_not_a_hidden_verdict(self):
        task = eval_kit.TASKS["fold-search"]
        with tempfile.TemporaryDirectory() as temp:
            app = Path(temp) / "app"
            shutil.copytree(task / "environment" / "app", app)
            path = app / "docs/tui.md"
            path.write_text(path.read_text().replace("#3652", "#5914"))
            self.assertEqual(self.run_python(task / "environment/visible.py", app).returncode, 0)
            self.assertNotEqual(self.run_python(task / "tests/test_hidden.py", app).returncode, 0)


if __name__ == "__main__":
    unittest.main()
