from pathlib import Path
import unittest
class Refactor(unittest.TestCase):
    def test_ticket_choice(self):
        s = Path('/app/xtask/src/main.rs').read_text()
        part = s.split('"ticket" => {',1)[1].split('"stress-tickets" =>',1)[0]
        self.assertNotIn('GITHUB_EVENT_NAME', part)
        self.assertNotIn('for number in numbers', part)
        self.assertIn('let chosen = match numbers.as_slice()', part)
        self.assertIn('ticket::ticket(&body)', part)
        self.assertIn('println!("{number}")', part)
        self.assertNotIn('on push, prints each distinct', s)
        self.assertIn('mod stress;', s)
unittest.main()
