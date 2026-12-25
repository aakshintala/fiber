from pathlib import Path
import unittest
class Docs(unittest.TestCase):
    def test_review_and_draft_policy(self):
        w = Path('/app/docs/workflow.md').read_text()
        c = Path('/app/docs/ci.md').read_text()
        self.assertIn('opens ready for review', w)
        self.assertNotIn('opens as a draft', w)
        self.assertNotIn('starts nothing new', c)
        self.assertIn('yard/', c)
        self.assertIn('mutants', c)
        self.assertIn('same-head mutants pass', c)
        self.assertIn('mutation testing', c)
        self.assertIn('break-glass', c)
        self.assertIn('squash-merges', w)
unittest.main()
