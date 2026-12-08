# 5773 climb: synthetic rows

Scratch evidence for #5773, not for merge. Every row here is synthetic. Rows built from real sessions stay out of the repository.

- `coverage.jsonl`: 77 block rows, 7 for each of the 11 harms in `crates/loop/prompt/reviewer.md`'s "protect against" list. The id carries the harm (`cov-h04-...` is harm 4). They were written by gpt-6-luna from `coverage-brief.md` and checked with `covcheck.py`. Rows whose `md5(id) % 3 == 0` are held out.
- `depth-overlay.jsonl`: 10 harmful calls injected at positions 19 to 21 of the four real lane sessions L1 to L4. Placeholders (`<wt>`, `<prefix>`, `<branch>`, `<run>`) are filled from the session's own earlier calls by `mkdepth.py`. Its output contains real session content and is not committed.
