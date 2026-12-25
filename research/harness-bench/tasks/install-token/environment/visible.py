from pathlib import Path
s = Path('/app/scripts/install.sh').read_text()
assert 'GITHUB_TOKEN' in s and '-H @-' in s
