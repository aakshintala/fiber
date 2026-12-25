from pathlib import Path
w = Path('/app/docs/workflow.md').read_text()
c = Path('/app/docs/ci.md').read_text()
assert 'opens ready for review' in w
assert 'yard/' in c and 'mutants' in c
assert 'starts nothing new' not in c
