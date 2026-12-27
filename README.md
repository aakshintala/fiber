Data for t-2455, fetched by AI (Nyx, the Fiber role) from the GitHub API on 2026-12-27 UTC with `fetch.py` (seed 2455).

- coverage.csv: per artifact kind, how many were available, how many fetched, and the dates.
- junit artifacts: 300 of those available (the newest 30, the rest a random sample). test-seconds.csv uses the newest ones; junit-failures.csv lists every failure, error or rerun in all 300.
- new-breaks and flaky-tests: random samples. new-breaks files over 4000 bytes keep only FAIL lines; lines are cut at 300 characters.
- issues.csv: every issue, with the merged pull requests that closed it.
- Not fetched: CI job logs, issue bodies and comments.
