from pathlib import Path
import re
w = Path('/app/docs/workflow.md').read_text()
c = Path('/app/docs/ci.md').read_text()
assert re.search(r'(?i)\b(?:opens|open|is opened|are opened) ready (?:for|after) review\b', ' '.join(w.split()))
assert 'yard/' in c and 'mutants' in c
assert 'starts nothing new' not in c
