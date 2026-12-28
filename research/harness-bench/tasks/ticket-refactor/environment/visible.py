from pathlib import Path
s = Path('/app/xtask/src/main.rs').read_text()
part = s.split('"ticket" => {', 1)[1].split('"stress-tickets" =>', 1)[0]
assert 'GITHUB_EVENT_NAME' not in part
assert 'let chosen = match numbers.as_slice()' in part
