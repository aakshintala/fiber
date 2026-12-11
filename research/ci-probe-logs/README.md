# Logs of retired CI probe workflows

`runs.zip` (a regular Git blob) holds the GitHub Actions logs of 42 runs from 13
throwaway probe workflows. Each workflow's file had already left `main`. The
runs were deleted from GitHub on 2026-12-05 to clear the Actions list, and
this archive is the only copy of their logs.

The archive holds one directory per workflow, with one GitHub log zip per run
(`run-<id>.zip`), and `index.txt`, which lists the workflow, run id and start
time of every run. The workflow files themselves are in git history.

| Workflow | Runs | First run | Last run |
|---|---|---|---|
| `delegate-memory-probe` | 6 | 2026-09-23 | 2026-09-23 |
| `dependency-rss` | 6 | 2026-09-25 | 2026-09-26 |
| `extension-runtime-pass1` | 9 | 2026-09-22 | 2026-09-22 |
| `fsync-measure` | 1 | 2026-09-30 | 2026-09-30 |
| `landlock-probe` | 3 | 2026-09-27 | 2026-09-27 |
| `probe-130` | 3 | 2026-09-29 | 2026-09-30 |
| `probe-792` | 1 | 2026-10-06 | 2026-10-06 |
| `probe-90` | 2 | 2026-09-29 | 2026-09-29 |
| `probe-bench` | 2 | 2026-10-03 | 2026-10-03 |
| `probe-env427` | 2 | 2026-10-03 | 2026-10-03 |
| `probe` | 4 | 2026-09-26 | 2026-09-26 |
| `tmp-578-cold` | 2 | 2026-10-07 | 2026-10-07 |
| `tmp-dep-rss` | 1 | 2026-10-08 | 2026-10-08 |
