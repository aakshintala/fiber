from pathlib import Path
import unittest
class Fold(unittest.TestCase):
    def test_correction_and_budgets(self):
        s = Path('/app/docs/tui.md').read_text()
        self.assertNotIn('#3652', s)
        line = next(x for x in s.splitlines() if 'The first frame waits only' in x)
        for term in ('#5914', '15 ms', '138 ms', '56.7 ms', '43.1 ms', '9%'):
            self.assertIn(term, line)
        self.assertRegex(line.lower(), r'dropped|removed')
        self.assertIn('fold', Path('/app/docs/performance.md').read_text().lower())
unittest.main()
