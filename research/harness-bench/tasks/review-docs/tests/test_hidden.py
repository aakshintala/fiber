from pathlib import Path
import unittest


class Docs(unittest.TestCase):
    def test_review_and_draft_policy(self):
        w = ' '.join(Path('/app/docs/workflow.md').read_text().split())
        c = ' '.join(Path('/app/docs/ci.md').read_text().split())
        self.assertRegex(w, r'(?i)\b(?:opens|open|is opened|are opened) ready (?:for|after) review\b')
        self.assertNotIn('opens as a draft', w)
        self.assertNotIn('starts nothing new', c)
        self.assertNotRegex(c, r'(?i)draft and ready pull requests select the same jobs\s*\.')
        self.assertRegex(c, r'(?i)draft[^.]{0,180}(?:except|only)[^.]{0,160}mutation testing|draft[^.]{0,100}mutation testing[^.]{0,100}only')
        self.assertRegex(c, r'(?i)draft[^.]{0,200}(?:only|except)[^.]{0,200}`yard/`[^.]{0,100}(?:or|and/or)[^.]{0,100}`mutants`')
        self.assertRegex(c, r'(?i)(?:marking[^.]{0,30}ready|ready run)[^.]{0,120}(?:selection|run)[^.]{0,100}(?:reus\w*)[^.]{0,40}same-head mutants pass')
        self.assertIn('break-glass', c)
        self.assertIn('squash-merges', w)


unittest.main()
