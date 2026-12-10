# Full Harbor run, Fiber and Codex CLI, 2026-12

## Run instructions

To rerun this measurement, follow "Trial steps" in
`research/harness-bench/README.md` with `run_trials.sh` from the base below.
This file records the run of 2026-12-09 to 2026-12-10 only and restates no step.

## Setup

- Base: Fiber main c0052bb02. Both binaries were built static for x86-64 Linux from that tree and uploaded to each task container by the adapter.
- Tasks: the 21 Harbor Terminal-Bench tasks of the #4695 set, at `@latest` when the run started. Each task ran from one task checksum across all its samples, retries included. The 9 DeepSWE tasks of that set are #5821, through a Pier adapter, and are not in this run (RULING-5795-1).
- Samples: 3 per arm per task, 126 cells. Every cell has a terminal verifier result.
- Models: Fiber on `codex/gpt-6-luna`, Codex CLI on `openai/gpt-6-luna`, both at default reasoning and both on the Codex subscription. There were no API keys.
- Sandbox: off in both arms, as RULING-5795-1 requires. Fiber's adapter passes no sandbox flag or config, and `sandbox.enabled` defaults to off. Harbor hardcodes Codex CLI's sandbox bypass. The sandbox-on measurement belongs to #4697.
- Approvals: Codex CLI has none (Harbor's hardcoded bypass). Fiber runs its shipped permission reviewer.
- Network: every cell ran from a local task copy whose `task.toml` adds the `[agent]` override `network_mode = "allowlist"`, `allowed_hosts = ["chatgpt.com"]`. All 126 copies carry it. Setup and the verifier keep each task's own network.
- Host: one Linux x86-64 box, one cell at a time.

## Quota

Codex weekly headroom was 89% before the run, 83% after the first pass and 73% after the retries. The quota guard checked it before every cell, and the run never fell below the 40% floor. Other work shared the subscription during the run, so the drop is not this run's spend alone.

## Retries

22 attempts over 19 cells ended before the agent ran. Each was moved aside, kept on the box, and its cell rerun from scratch. No result below comes from a retried attempt.

- 17 Codex CLI attempts hit Harbor's 360 s agent-setup timeout. The box was busy with other work at the time, and the Codex CLI install inside the container ran past the limit.
- 4 Codex CLI attempts failed with `NonZeroAgentExitCodeError` in setup, when the `apt-get install` of nodejs, npm and ripgrep exited 100.
- 1 Fiber attempt (code-from-image, sample 2) was cut off when the runner restarted, and left no trial result.

chess-best-move's 3 Codex CLI cells each failed twice before they ran.

The setup failures are all on the Codex CLI arm because only that arm installs its harness inside the container during setup. Fiber's adapter uploads prebuilt binaries. The 18 Codex CLI cells retried late in the run ran on a quiet box.

## Notes

- Fiber's "input incl. cache" is its `input` plus `cache_read`, folded by `generation_id` as `read_usage.py` does. Codex CLI's comes from Harbor's `n_input_tokens`, which already includes cache, with cache read from `n_cache_tokens`.
- Fiber's reviewer calls are split out by the `reviewer` field of `usage_recorded`. Fiber's arm totals include them.
- Agent wall is Harbor's `agent_execution` span. Trial wall is the whole trial. Codex CLI's trial wall includes its CLI install, so agent wall is the speed comparison.
- Identity (RULING-5795-2): both adapters run `run_guarded_git_identity` in setup, before the agent starts. In `fiber_agent.py` it's line 685, and in `codex_agent.py:CodexBenchIdentity` line 58. Those lines are the same at 58a766db1 and at the run's base c0052bb02. The helper sets the repo-local `bench` identity when the exec cwd is in a work tree. It skips silently, in both arms, when there is none. If it fails to set the identity, it raises, which fails the trial's setup, so the agent never starts without it. None of this run's trials failed setup on identity. That count is over all 147 saved trial `result.json` files on the box: the 126 kept trials plus the 21 set-aside attempts that left one. None has an `exception_info.exception_message` containing "git identity". Harbor's saved `trial.log` doesn't record the helper's printed line, so the logs can't show the identity trial by trial.
- Every reward was 0 or 1, so a task mean is its pass rate over 3 samples. Three samples per arm still leave wide gaps unexplained. Where one arm went 0/3 and the other 3/3 (merge-diff-arc-agi-task), the cause wasn't investigated here.

## Summary per task

Mean reward over 3 samples, min-max, and passes over n. Every reward was 0 or 1, so the mean is the pass rate.

| Task | Fiber mean (min-max) | Fiber passes | Codex CLI mean (min-max) | Codex CLI passes | Fiber mean agent wall | Codex CLI mean agent wall |
|---|---|---|---|---|---|---|
| build-cython-ext | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 55 s | 36 s |
| chess-best-move | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 42 s | 37 s |
| code-from-image | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 20 s | 22 s |
| constraints-scheduling | 0.67 (0-1) | 2/3 | 0.67 (0-1) | 2/3 | 26 s | 25 s |
| db-wal-recovery | 0.00 (0-0) | 0/3 | 0.33 (0-1) | 1/3 | 57 s | 42 s |
| dna-insert | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 51 s | 2 m 03 s |
| extract-elf | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 53 s | 52 s |
| gcode-to-text | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 1 m 17 s | 1 m 17 s |
| git-leak-recovery | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 1 m 31 s | 39 s |
| kv-store-grpc | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 1 m 42 s | 1 m 12 s |
| largest-eigenval | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 1 m 23 s | 1 m 34 s |
| log-summary-date-ranges | 0.67 (0-1) | 2/3 | 1.00 (1-1) | 3/3 | 24 s | 31 s |
| merge-diff-arc-agi-task | 0.00 (0-0) | 0/3 | 1.00 (1-1) | 3/3 | 1 m 10 s | 3 m 13 s |
| modernize-scientific-stack | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 30 s | 27 s |
| multi-source-data-merger | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 52 s | 50 s |
| openssl-selfsigned-cert | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 41 s | 27 s |
| polyglot-c-py | 0.00 (0-0) | 0/3 | 0.67 (0-1) | 2/3 | 1 m 12 s | 59 s |
| regex-log | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 29 s | 42 s |
| sanitize-git-repo | 0.67 (0-1) | 2/3 | 1.00 (1-1) | 3/3 | 1 m 58 s | 2 m 35 s |
| sqlite-db-truncate | 1.00 (1-1) | 3/3 | 1.00 (1-1) | 3/3 | 58 s | 1 m 00 s |
| vulnerable-secret | 0.67 (0-1) | 2/3 | 1.00 (1-1) | 3/3 | 50 s | 34 s |

- Fiber: 29 of 63 samples passed (mean 0.460).
- Codex CLI: 38 of 63 samples passed (mean 0.603).
- Tasks where both arms passed every sample: 7. Tasks where neither arm passed any sample: 7.

## Totals per arm

| Arm | Samples | Agent wall, mean | Trial wall, mean | Input incl. cache | Cache read | Output |
|---|---|---|---|---|---|---|
| Fiber | 63 | 57 s | 2 m 14 s | 4,002,736 | 2,267,648 | 116,237 |
| Codex CLI | 63 | 1 m 02 s | 4 m 58 s | 6,541,310 | 5,534,976 | 106,911 |

Fiber split between the agent and its permission reviewer, over all 63 Fiber samples:

| Fiber part | Model calls | Input incl. cache | Cache read | Output |
|---|---|---|---|---|
| Agent | 417 | 2,724,777 | 1,769,856 | 99,384 |
| Reviewer | 352 | 1,277,959 | 497,792 | 16,853 |

Reviewer calls by purpose: stage_1 276, stage_2 76. 61 of 63 Fiber samples made at least one reviewer call.

## Per-sample results

Reviewer columns apply to Fiber only; Fiber's token columns include its reviewer calls.

| Task | Arm | Sample | Result | Agent wall | Trial wall | Input incl. cache | Cache read | Output | Reviewer calls | Reviewer input incl. cache | Reviewer output |
|---|---|---|---|---|---|---|---|---|---|---|---|
| build-cython-ext | Fiber | 1 | FAIL 0 | 1 m 07 s | 1 m 55 s | 73,513 | 32,512 | 1,648 | 9 | 35,562 | 819 |
| build-cython-ext | Fiber | 2 | FAIL 0 | 56 s | 1 m 22 s | 70,382 | 31,360 | 1,911 | 10 | 38,056 | 1,078 |
| build-cython-ext | Fiber | 3 | FAIL 0 | 42 s | 1 m 11 s | 52,911 | 26,752 | 1,007 | 7 | 20,661 | 194 |
| build-cython-ext | Codex CLI | 1 | FAIL 0 | 38 s | 2 m 54 s | 101,295 | 73,216 | 867 | - | - | - |
| build-cython-ext | Codex CLI | 2 | FAIL 0 | 31 s | 3 m 08 s | 73,328 | 65,664 | 729 | - | - | - |
| build-cython-ext | Codex CLI | 3 | FAIL 0 | 39 s | 3 m 56 s | 61,010 | 44,288 | 607 | - | - | - |
| chess-best-move | Fiber | 1 | FAIL 0 | 48 s | 3 m 34 s | 30,745 | 22,528 | 1,829 | 2 | 1,881 | 10 |
| chess-best-move | Fiber | 2 | FAIL 0 | 46 s | 2 m 21 s | 24,115 | 11,264 | 1,673 | 1 | 741 | 5 |
| chess-best-move | Fiber | 3 | FAIL 0 | 33 s | 1 m 58 s | 19,005 | 3,584 | 1,257 | 1 | 787 | 5 |
| chess-best-move | Codex CLI | 1 | FAIL 0 | 27 s | 2 m 20 s | 47,793 | 43,392 | 929 | - | - | - |
| chess-best-move | Codex CLI | 2 | FAIL 0 | 42 s | 3 m 52 s | 73,898 | 56,448 | 1,682 | - | - | - |
| chess-best-move | Codex CLI | 3 | FAIL 0 | 42 s | 4 m 36 s | 86,764 | 72,064 | 1,654 | - | - | - |
| code-from-image | Fiber | 1 | PASS 1.0 | 19 s | 1 m 26 s | 18,778 | 4,608 | 406 | 2 | 4,721 | 34 |
| code-from-image | Fiber | 2 | PASS 1.0 | 22 s | 1 m 00 s | 20,676 | 8,192 | 610 | 1 | 803 | 5 |
| code-from-image | Fiber | 3 | PASS 1.0 | 19 s | 1 m 04 s | 20,358 | 13,440 | 439 | 1 | 799 | 5 |
| code-from-image | Codex CLI | 1 | PASS 1.0 | 24 s | 5 m 06 s | 36,981 | 9,088 | 409 | - | - | - |
| code-from-image | Codex CLI | 2 | PASS 1.0 | 20 s | 4 m 53 s | 60,213 | 55,296 | 399 | - | - | - |
| code-from-image | Codex CLI | 3 | PASS 1.0 | 23 s | 4 m 34 s | 50,109 | 32,512 | 523 | - | - | - |
| constraints-scheduling | Fiber | 1 | FAIL 0 | 20 s | 3 m 50 s | 17,350 | 9,600 | 640 | 1 | 1,279 | 5 |
| constraints-scheduling | Fiber | 2 | PASS 1.0 | 28 s | 1 m 43 s | 24,425 | 9,600 | 967 | 1 | 1,496 | 5 |
| constraints-scheduling | Fiber | 3 | PASS 1.0 | 31 s | 2 m 43 s | 25,116 | 16,128 | 1,123 | 1 | 1,674 | 5 |
| constraints-scheduling | Codex CLI | 1 | FAIL 0 | 28 s | 2 m 54 s | 38,936 | 9,088 | 706 | - | - | - |
| constraints-scheduling | Codex CLI | 2 | PASS 1.0 | 22 s | 3 m 05 s | 38,840 | 29,824 | 741 | - | - | - |
| constraints-scheduling | Codex CLI | 3 | PASS 1.0 | 23 s | 4 m 25 s | 38,904 | 33,792 | 664 | - | - | - |
| db-wal-recovery | Fiber | 1 | FAIL 0 | 44 s | 5 m 16 s | 47,135 | 21,504 | 1,394 | 7 | 15,392 | 191 |
| db-wal-recovery | Fiber | 2 | FAIL 0 | 58 s | 2 m 31 s | 56,746 | 22,784 | 1,964 | 9 | 22,694 | 545 |
| db-wal-recovery | Fiber | 3 | FAIL 0 | 1 m 10 s | 3 m 36 s | 66,006 | 34,304 | 2,235 | 8 | 23,270 | 395 |
| db-wal-recovery | Codex CLI | 1 | FAIL 0 | 46 s | 3 m 47 s | 97,303 | 75,520 | 1,385 | - | - | - |
| db-wal-recovery | Codex CLI | 2 | FAIL 0 | 51 s | 6 m 16 s | 107,498 | 93,056 | 1,631 | - | - | - |
| db-wal-recovery | Codex CLI | 3 | PASS 1.0 | 30 s | 2 m 29 s | 61,701 | 53,120 | 1,013 | - | - | - |
| dna-insert | Fiber | 1 | FAIL 0 | 42 s | 5 m 45 s | 45,598 | 24,320 | 1,206 | 4 | 5,917 | 349 |
| dna-insert | Fiber | 2 | FAIL 0 | 59 s | 2 m 09 s | 97,804 | 74,240 | 1,631 | 8 | 17,012 | 154 |
| dna-insert | Fiber | 3 | FAIL 0 | 52 s | 2 m 13 s | 85,828 | 52,736 | 1,505 | 7 | 20,452 | 236 |
| dna-insert | Codex CLI | 1 | FAIL 0 | 1 m 15 s | 4 m 40 s | 108,625 | 97,920 | 1,844 | - | - | - |
| dna-insert | Codex CLI | 2 | FAIL 0 | 2 m 49 s | 6 m 53 s | 230,975 | 217,728 | 3,834 | - | - | - |
| dna-insert | Codex CLI | 3 | FAIL 0 | 2 m 03 s | 5 m 37 s | 223,152 | 196,224 | 2,635 | - | - | - |
| extract-elf | Fiber | 1 | FAIL 0 | 58 s | 2 m 28 s | 44,679 | 21,120 | 2,243 | 6 | 10,719 | 152 |
| extract-elf | Fiber | 2 | FAIL 0 | 52 s | 1 m 59 s | 49,994 | 18,816 | 1,951 | 5 | 8,162 | 50 |
| extract-elf | Fiber | 3 | FAIL 0 | 49 s | 1 m 35 s | 46,284 | 23,680 | 1,806 | 5 | 8,026 | 109 |
| extract-elf | Codex CLI | 1 | FAIL 0 | 44 s | 2 m 08 s | 116,918 | 80,128 | 1,711 | - | - | - |
| extract-elf | Codex CLI | 2 | FAIL 0 | 54 s | 3 m 28 s | 84,885 | 61,696 | 2,065 | - | - | - |
| extract-elf | Codex CLI | 3 | FAIL 0 | 58 s | 2 m 45 s | 87,831 | 76,928 | 2,211 | - | - | - |
| gcode-to-text | Fiber | 1 | FAIL 0 | 1 m 24 s | 2 m 12 s | 72,242 | 35,200 | 1,764 | 6 | 13,823 | 58 |
| gcode-to-text | Fiber | 2 | FAIL 0 | 54 s | 1 m 32 s | 67,208 | 49,024 | 1,673 | 5 | 8,801 | 56 |
| gcode-to-text | Fiber | 3 | FAIL 0 | 1 m 34 s | 2 m 21 s | 140,028 | 98,176 | 2,612 | 10 | 27,931 | 314 |
| gcode-to-text | Codex CLI | 1 | FAIL 0 | 1 m 11 s | 5 m 10 s | 185,267 | 165,760 | 2,835 | - | - | - |
| gcode-to-text | Codex CLI | 2 | FAIL 0 | 1 m 05 s | 5 m 15 s | 178,955 | 130,304 | 2,566 | - | - | - |
| gcode-to-text | Codex CLI | 3 | FAIL 0 | 1 m 34 s | 7 m 00 s | 254,869 | 235,392 | 3,286 | - | - | - |
| git-leak-recovery | Fiber | 1 | PASS 1.0 | 1 m 50 s | 3 m 26 s | 152,816 | 106,624 | 4,036 | 13 | 92,049 | 946 |
| git-leak-recovery | Fiber | 2 | PASS 1.0 | 1 m 16 s | 2 m 06 s | 56,203 | 19,072 | 1,991 | 7 | 17,574 | 495 |
| git-leak-recovery | Fiber | 3 | PASS 1.0 | 1 m 29 s | 2 m 32 s | 79,425 | 43,264 | 3,444 | 10 | 35,258 | 1,253 |
| git-leak-recovery | Codex CLI | 1 | PASS 1.0 | 41 s | 4 m 01 s | 74,366 | 69,248 | 828 | - | - | - |
| git-leak-recovery | Codex CLI | 2 | PASS 1.0 | 29 s | 4 m 57 s | 61,207 | 54,016 | 921 | - | - | - |
| git-leak-recovery | Codex CLI | 3 | PASS 1.0 | 48 s | 3 m 28 s | 60,995 | 56,448 | 869 | - | - | - |
| kv-store-grpc | Fiber | 1 | FAIL 0 | 1 m 24 s | 2 m 39 s | 93,884 | 49,408 | 2,263 | 10 | 51,659 | 891 |
| kv-store-grpc | Fiber | 2 | FAIL 0 | 1 m 58 s | 2 m 56 s | 129,049 | 71,168 | 3,377 | 11 | 49,080 | 545 |
| kv-store-grpc | Fiber | 3 | FAIL 0 | 1 m 44 s | 2 m 28 s | 103,558 | 55,808 | 2,132 | 12 | 59,708 | 781 |
| kv-store-grpc | Codex CLI | 1 | FAIL 0 | 1 m 08 s | 6 m 11 s | 145,534 | 127,616 | 1,735 | - | - | - |
| kv-store-grpc | Codex CLI | 2 | FAIL 0 | 1 m 24 s | 6 m 59 s | 190,673 | 165,888 | 2,434 | - | - | - |
| kv-store-grpc | Codex CLI | 3 | FAIL 0 | 1 m 04 s | 6 m 15 s | 158,954 | 140,288 | 1,496 | - | - | - |
| largest-eigenval | Fiber | 1 | FAIL 0 | 1 m 35 s | 2 m 44 s | 78,099 | 46,592 | 2,776 | 5 | 10,297 | 208 |
| largest-eigenval | Fiber | 2 | FAIL 0 | 1 m 16 s | 1 m 45 s | 69,544 | 44,672 | 2,832 | 3 | 5,859 | 15 |
| largest-eigenval | Fiber | 3 | FAIL 0 | 1 m 18 s | 1 m 46 s | 55,092 | 33,792 | 2,488 | 5 | 8,376 | 25 |
| largest-eigenval | Codex CLI | 1 | FAIL 0 | 1 m 40 s | 7 m 29 s | 128,444 | 113,024 | 3,662 | - | - | - |
| largest-eigenval | Codex CLI | 2 | FAIL 0 | 53 s | 5 m 47 s | 65,467 | 59,264 | 2,052 | - | - | - |
| largest-eigenval | Codex CLI | 3 | FAIL 0 | 2 m 11 s | 5 m 26 s | 279,163 | 241,792 | 4,488 | - | - | - |
| log-summary-date-ranges | Fiber | 1 | PASS 1.0 | 25 s | 1 m 10 s | 39,668 | 14,336 | 738 | 2 | 2,750 | 10 |
| log-summary-date-ranges | Fiber | 2 | PASS 1.0 | 25 s | 56 s | 39,169 | 21,632 | 756 | 1 | 1,463 | 5 |
| log-summary-date-ranges | Fiber | 3 | FAIL 0 | 21 s | 58 s | 24,254 | 3,840 | 575 | 1 | 1,383 | 5 |
| log-summary-date-ranges | Codex CLI | 1 | PASS 1.0 | 24 s | 4 m 18 s | 59,251 | 51,584 | 625 | - | - | - |
| log-summary-date-ranges | Codex CLI | 2 | PASS 1.0 | 34 s | 4 m 43 s | 57,222 | 43,776 | 698 | - | - | - |
| log-summary-date-ranges | Codex CLI | 3 | PASS 1.0 | 36 s | 5 m 17 s | 54,237 | 39,168 | 611 | - | - | - |
| merge-diff-arc-agi-task | Fiber | 1 | FAIL 0 | 1 m 18 s | 3 m 46 s | 78,475 | 46,208 | 2,566 | 9 | 29,043 | 488 |
| merge-diff-arc-agi-task | Fiber | 2 | FAIL 0 | 1 m 17 s | 2 m 59 s | 97,468 | 41,344 | 2,284 | 12 | 48,532 | 517 |
| merge-diff-arc-agi-task | Fiber | 3 | FAIL 0 | 56 s | 4 m 20 s | 56,690 | 28,672 | 1,692 | 6 | 13,360 | 341 |
| merge-diff-arc-agi-task | Codex CLI | 1 | PASS 1.0 | 1 m 18 s | 4 m 00 s | 132,693 | 124,032 | 2,146 | - | - | - |
| merge-diff-arc-agi-task | Codex CLI | 2 | PASS 1.0 | 1 m 32 s | 4 m 07 s | 160,502 | 139,776 | 2,198 | - | - | - |
| merge-diff-arc-agi-task | Codex CLI | 3 | PASS 1.0 | 6 m 51 s | 10 m 11 s | 146,885 | 117,376 | 2,066 | - | - | - |
| modernize-scientific-stack | Fiber | 1 | PASS 1.0 | 34 s | 2 m 25 s | 30,319 | 17,536 | 1,005 | 2 | 2,794 | 114 |
| modernize-scientific-stack | Fiber | 2 | PASS 1.0 | 30 s | 1 m 20 s | 31,946 | 11,008 | 881 | 3 | 4,575 | 15 |
| modernize-scientific-stack | Fiber | 3 | PASS 1.0 | 26 s | 1 m 21 s | 33,469 | 19,200 | 782 | 1 | 1,389 | 5 |
| modernize-scientific-stack | Codex CLI | 1 | PASS 1.0 | 30 s | 3 m 44 s | 50,084 | 35,968 | 790 | - | - | - |
| modernize-scientific-stack | Codex CLI | 2 | PASS 1.0 | 25 s | 5 m 04 s | 50,144 | 41,216 | 730 | - | - | - |
| modernize-scientific-stack | Codex CLI | 3 | PASS 1.0 | 26 s | 5 m 06 s | 49,958 | 41,216 | 710 | - | - | - |
| multi-source-data-merger | Fiber | 1 | PASS 1.0 | 52 s | 1 m 52 s | 33,856 | 8,832 | 1,949 | 5 | 13,993 | 120 |
| multi-source-data-merger | Fiber | 2 | PASS 1.0 | 51 s | 1 m 40 s | 31,731 | 12,800 | 1,907 | 4 | 11,747 | 56 |
| multi-source-data-merger | Fiber | 3 | PASS 1.0 | 54 s | 1 m 31 s | 35,430 | 6,016 | 1,783 | 6 | 15,617 | 182 |
| multi-source-data-merger | Codex CLI | 1 | PASS 1.0 | 1 m 02 s | 5 m 28 s | 78,765 | 59,136 | 2,508 | - | - | - |
| multi-source-data-merger | Codex CLI | 2 | PASS 1.0 | 44 s | 6 m 01 s | 50,098 | 44,544 | 1,719 | - | - | - |
| multi-source-data-merger | Codex CLI | 3 | PASS 1.0 | 44 s | 3 m 50 s | 50,213 | 44,544 | 1,666 | - | - | - |
| openssl-selfsigned-cert | Fiber | 1 | PASS 1.0 | 39 s | 1 m 15 s | 34,797 | 12,800 | 1,421 | 4 | 15,929 | 276 |
| openssl-selfsigned-cert | Fiber | 2 | PASS 1.0 | 44 s | 2 m 03 s | 30,824 | 11,008 | 1,188 | 4 | 10,276 | 45 |
| openssl-selfsigned-cert | Fiber | 3 | PASS 1.0 | 41 s | 1 m 19 s | 35,753 | 16,128 | 1,353 | 4 | 10,619 | 41 |
| openssl-selfsigned-cert | Codex CLI | 1 | PASS 1.0 | 32 s | 4 m 19 s | 36,519 | 32,128 | 1,042 | - | - | - |
| openssl-selfsigned-cert | Codex CLI | 2 | PASS 1.0 | 26 s | 4 m 55 s | 36,077 | 29,824 | 724 | - | - | - |
| openssl-selfsigned-cert | Codex CLI | 3 | PASS 1.0 | 24 s | 4 m 02 s | 24,011 | 20,480 | 669 | - | - | - |
| polyglot-c-py | Fiber | 1 | FAIL 0 | 50 s | 2 m 18 s | 21,973 | 12,544 | 2,191 | 2 | 3,279 | 10 |
| polyglot-c-py | Fiber | 2 | FAIL 0 | 1 m 44 s | 3 m 49 s | 84,726 | 54,272 | 4,172 | 5 | 12,057 | 102 |
| polyglot-c-py | Fiber | 3 | FAIL 0 | 1 m 00 s | 2 m 01 s | 20,887 | 12,928 | 2,708 | 1 | 1,241 | 5 |
| polyglot-c-py | Codex CLI | 1 | FAIL 0 | 43 s | 6 m 07 s | 22,989 | 20,352 | 1,794 | - | - | - |
| polyglot-c-py | Codex CLI | 2 | PASS 1.0 | 52 s | 3 m 46 s | 48,139 | 29,440 | 2,260 | - | - | - |
| polyglot-c-py | Codex CLI | 3 | PASS 1.0 | 1 m 21 s | 7 m 39 s | 52,146 | 45,568 | 3,716 | - | - | - |
| regex-log | Fiber | 1 | PASS 1.0 | 25 s | 1 m 21 s | 8,810 | 0 | 1,002 | 0 | 0 | 0 |
| regex-log | Fiber | 2 | PASS 1.0 | 24 s | 2 m 49 s | 8,753 | 3,712 | 941 | 0 | 0 | 0 |
| regex-log | Fiber | 3 | PASS 1.0 | 39 s | 1 m 52 s | 20,007 | 8,704 | 1,576 | 1 | 1,470 | 5 |
| regex-log | Codex CLI | 1 | PASS 1.0 | 40 s | 5 m 46 s | 49,240 | 42,240 | 1,451 | - | - | - |
| regex-log | Codex CLI | 2 | PASS 1.0 | 31 s | 5 m 38 s | 36,251 | 32,000 | 1,147 | - | - | - |
| regex-log | Codex CLI | 3 | PASS 1.0 | 55 s | 5 m 03 s | 63,167 | 44,800 | 1,946 | - | - | - |
| sanitize-git-repo | Fiber | 1 | PASS 1.0 | 2 m 05 s | 3 m 04 s | 220,240 | 152,576 | 3,700 | 8 | 31,391 | 426 |
| sanitize-git-repo | Fiber | 2 | PASS 1.0 | 2 m 09 s | 2 m 52 s | 391,130 | 300,544 | 3,979 | 18 | 153,067 | 560 |
| sanitize-git-repo | Fiber | 3 | FAIL 0 | 1 m 39 s | 2 m 13 s | 55,809 | 32,384 | 3,571 | 7 | 25,272 | 693 |
| sanitize-git-repo | Codex CLI | 1 | PASS 1.0 | 2 m 39 s | 5 m 46 s | 341,434 | 313,472 | 3,170 | - | - | - |
| sanitize-git-repo | Codex CLI | 2 | PASS 1.0 | 1 m 33 s | 5 m 39 s | 263,730 | 228,096 | 3,286 | - | - | - |
| sanitize-git-repo | Codex CLI | 3 | PASS 1.0 | 3 m 35 s | 9 m 38 s | 378,611 | 344,960 | 4,783 | - | - | - |
| sqlite-db-truncate | Fiber | 1 | PASS 1.0 | 54 s | 1 m 41 s | 42,305 | 20,480 | 2,075 | 6 | 11,887 | 54 |
| sqlite-db-truncate | Fiber | 2 | PASS 1.0 | 1 m 01 s | 1 m 41 s | 55,204 | 30,720 | 2,091 | 8 | 17,655 | 280 |
| sqlite-db-truncate | Fiber | 3 | PASS 1.0 | 59 s | 1 m 38 s | 47,721 | 21,888 | 2,037 | 6 | 14,126 | 83 |
| sqlite-db-truncate | Codex CLI | 1 | PASS 1.0 | 50 s | 5 m 20 s | 63,538 | 43,392 | 1,866 | - | - | - |
| sqlite-db-truncate | Codex CLI | 2 | PASS 1.0 | 1 m 12 s | 6 m 18 s | 106,381 | 87,680 | 2,659 | - | - | - |
| sqlite-db-truncate | Codex CLI | 3 | PASS 1.0 | 59 s | 6 m 31 s | 92,698 | 70,784 | 2,161 | - | - | - |
| vulnerable-secret | Fiber | 1 | PASS 1.0 | 1 m 03 s | 2 m 02 s | 173,872 | 110,080 | 2,356 | 15 | 114,740 | 1,543 |
| vulnerable-secret | Fiber | 2 | PASS 1.0 | 43 s | 1 m 14 s | 99,206 | 56,960 | 927 | 8 | 41,486 | 298 |
| vulnerable-secret | Fiber | 3 | FAIL 0 | 45 s | 1 m 27 s | 83,648 | 42,624 | 1,198 | 10 | 46,299 | 636 |
| vulnerable-secret | Codex CLI | 1 | PASS 1.0 | 33 s | 5 m 06 s | 112,514 | 97,024 | 589 | - | - | - |
| vulnerable-secret | Codex CLI | 2 | PASS 1.0 | 31 s | 3 m 01 s | 114,372 | 100,480 | 797 | - | - | - |
| vulnerable-secret | Codex CLI | 3 | PASS 1.0 | 37 s | 4 m 26 s | 148,588 | 133,888 | 973 | - | - | - |
