from pathlib import Path
s = Path('/app/docs/tui.md').read_text()
assert '#3652' not in s and '#5914' in s
