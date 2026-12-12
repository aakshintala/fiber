# DeepSWE results through Pier, December 2026

## Run details

- The run covered all 9 DeepSWE tasks pinned in the FrontierHarness Eval v1.0 set.
- The task tree was the DeepSWE checkout at `435ee89ec2f2e2289f33b0da4f992f0b7b7266b9`.
- Each task ran 3 times per arm, for 54 accepted cells. Every cell has one terminal verifier result.
- Fiber used `codex/gpt-6-luna`; Codex CLI used `openai/gpt-6-luna`.
- Both arms used the existing Codex subscription login. No API keys or Runta were used.
- Both arms ran with the sandbox off. Task and verifier commands had no internet; each agent had a filtered allowlist for `chatgpt.com` only.
- The quota tool showed 50% weekly headroom after the first run and 45% after the corrected Codex rerun. The runner checked quota before every pending cell and stayed above its 40% stop floor.
- A 2-hour shell deadline and a 4-hour shell deadline interrupted runs. The runner kept completed cells, resumed from each manifest, and finished with an empty manifest.
- The first Codex results were produced before the network allowlist fix. Those 27 result directories remain archived as attempts and are excluded here. The accepted Codex results use the corrected `chatgpt.com` allowlist.

## Results

A pass requires verifier reward of at least 1 with observed execution evidence. Six Codex CLI samples passed; no Fiber sample passed. The sample size is 3; no standard deviation is reported. The f2p column is the fail-to-pass count from each cell's verifier `reward.json`. The Fiber arm in this section ran at thinking `medium`; the [matched-effort rerun](#matched-effort-rerun-6026) below repeats it at `high`.

### Summary by task

| Task | Fiber mean (min-max) | Fiber passes | Fiber mean f2p | Codex CLI mean (min-max) | Codex CLI passes | Codex CLI mean f2p | Fiber mean agent wall | Codex CLI mean agent wall |
|---|---|---:|---:|---|---:|---:|---:|---:|
| `anko-typed-variable-bindings` | 0.00 (0-0) | 0/3 | 0.30 | 0.00 (0-0) | 0/3 | 0.56 | 4m 19s | 4m 09s |
| `arktype-json-schema-refs-dependencies` | 0.00 (0-0) | 0/3 | 0.01 | 0.00 (0-0) | 0/3 | 0.95 | 2m 32s | 7m 57s |
| `expr-try-catch-errors` | 0.00 (0-0) | 0/3 | 0.03 | 0.00 (0-0) | 0/3 | 0.49 | 3m 15s | 6m 28s |
| `fastapi-deprecation-response-headers` | 0.00 (0-0) | 0/3 | 0.10 | 0.00 (0-0) | 0/3 | 0.70 | 1m 37s | 5m 22s |
| `httpx-multipart-response-parsing` | 0.00 (0-0) | 0/3 | 0.94 | 1.00 (1-1) | 3/3 | 1.00 | 3m 53s | 4m 13s |
| `katex-multicolumn-array-spans` | 0.00 (0-0) | 0/3 | 0.00 | 0.00 (0-0) | 0/3 | 0.00 | 57s | 4m 38s |
| `meriyah-explicit-resource-declarations` | 0.00 (0-0) | 0/3 | 0.00 | 0.33 (0-1) | 1/3 | 0.71 | 57s | 7m 06s |
| `python-statemachine-state-data-scoping` | 0.00 (0-0) | 0/3 | 0.18 | 0.00 (0-0) | 0/3 | 0.63 | 2m 18s | 11m 20s |
| `scc-bounded-memory-spilling` | 0.00 (0-0) | 0/3 | 0.00 | 0.67 (0-1) | 2/3 | 0.97 | 2m 20s | 6m 06s |

### Totals per arm

| Arm | Samples | Passes | Mean f2p | Mean agent wall | Mean trial wall | Input including cache | Cache read | Output |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Fiber | 27 | 0/27 | 0.17 | 2m 28s | 5m 05s | 12,525,649 | 10,853,888 | 101,593 |
| Codex CLI | 27 | 6/27 | 0.67 | 6m 22s | 10m 22s | 59,135,984 | 57,299,712 | 410,871 |

Fiber totals include reviewer usage. The split is:

| Fiber part | Model calls | Input including cache | Cache read | Output |
|---|---:|---:|---:|---:|
| Agent | 611 | 11,108,775 | 10,064,000 | 87,658 |
| Reviewer | 319 | 1,416,874 | 789,888 | 13,935 |

### Per-sample results

Reviewer columns apply only to Fiber. Fiber input includes cache and reviewer calls.

| Task | Arm | Sample | Result | f2p | Agent wall | Trial wall | Input including cache | Cache read | Output | Reviewer calls | Reviewer input including cache | Reviewer cache read | Reviewer output |
|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `anko-typed-variable-bindings` | Fiber | 1 | FAIL 0 | 6/9 (0.67) | 7m 30s | 9m 26s | 2,672,769 | 2,563,200 | 11,063 | 22 | 161,802 | 114,688 | 491 |
| `anko-typed-variable-bindings` | Fiber | 2 | FAIL 0 | 2/9 (0.22) | 2m 50s | 4m 51s | 500,518 | 429,312 | 4,164 | 18 | 81,703 | 55,040 | 1,013 |
| `anko-typed-variable-bindings` | Fiber | 3 | FAIL 0 | 0/9 (0.00) | 2m 37s | 4m 47s | 485,747 | 401,536 | 3,740 | 21 | 89,014 | 49,024 | 1,203 |
| `anko-typed-variable-bindings` | Codex CLI | 1 | FAIL 0 | 5/9 (0.56) | 5m 18s | 10m 47s | 1,222,177 | 1,136,512 | 9,756 | - | - | - | - |
| `anko-typed-variable-bindings` | Codex CLI | 2 | FAIL 0 | 5/9 (0.56) | 3m 36s | 8m 38s | 1,062,803 | 1,015,040 | 9,237 | - | - | - | - |
| `anko-typed-variable-bindings` | Codex CLI | 3 | FAIL 0 | 5/9 (0.56) | 3m 33s | 5m 31s | 956,058 | 911,616 | 8,745 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Fiber | 1 | FAIL 0 | 0/25 (0.00) | 1m 41s | 6m 00s | 376,830 | 320,384 | 2,918 | 7 | 21,839 | 3,968 | 95 |
| `arktype-json-schema-refs-dependencies` | Fiber | 2 | FAIL 0 | 1/25 (0.04) | 3m 58s | 8m 20s | 340,996 | 305,152 | 2,689 | 8 | 25,238 | 11,776 | 255 |
| `arktype-json-schema-refs-dependencies` | Fiber | 3 | FAIL 0 | 0/25 (0.00) | 1m 56s | 5m 47s | 242,265 | 183,040 | 1,805 | 6 | 16,190 | 2,432 | 52 |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 1 | FAIL 0 | 23/25 (0.92) | 6m 13s | 11m 41s | 1,396,767 | 1,348,480 | 11,448 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 2 | FAIL 0 | 25/25 (1.00) | 12m 04s | 14m 17s | 4,266,917 | 4,191,872 | 23,712 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 3 | FAIL 0 | 23/25 (0.92) | 5m 33s | 8m 59s | 1,386,610 | 1,316,864 | 12,844 | - | - | - | - |
| `expr-try-catch-errors` | Fiber | 1 | FAIL 0 | 0/79 (0.00) | 2m 11s | 6m 12s | 222,074 | 177,152 | 2,157 | 11 | 32,012 | 11,008 | 422 |
| `expr-try-catch-errors` | Fiber | 2 | FAIL 0 | 3/79 (0.04) | 3m 42s | 7m 58s | 559,127 | 480,384 | 5,082 | 13 | 46,195 | 19,840 | 635 |
| `expr-try-catch-errors` | Fiber | 3 | FAIL 0 | 5/79 (0.06) | 3m 52s | 7m 36s | 693,370 | 576,768 | 7,366 | 19 | 75,218 | 34,688 | 1,095 |
| `expr-try-catch-errors` | Codex CLI | 1 | FAIL 0 | 79/79 (1.00) | 7m 38s | 12m 47s | 3,267,254 | 3,184,512 | 21,362 | - | - | - | - |
| `expr-try-catch-errors` | Codex CLI | 2 | FAIL 0 | 37/79 (0.47) | 10m 48s | 14m 26s | 3,349,018 | 3,261,440 | 31,084 | - | - | - | - |
| `expr-try-catch-errors` | Codex CLI | 3 | FAIL 0 | 0/79 (0.00) | 57s | 4m 28s | 158,057 | 133,632 | 2,354 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Fiber | 1 | FAIL 0 | 13/137 (0.09) | 1m 25s | 4m 23s | 207,033 | 156,672 | 2,814 | 9 | 36,654 | 18,560 | 341 |
| `fastapi-deprecation-response-headers` | Fiber | 2 | FAIL 0 | 12/137 (0.09) | 1m 20s | 4m 06s | 216,738 | 171,904 | 2,504 | 10 | 35,236 | 15,488 | 504 |
| `fastapi-deprecation-response-headers` | Fiber | 3 | FAIL 0 | 17/137 (0.12) | 2m 05s | 4m 42s | 345,532 | 272,128 | 3,849 | 15 | 78,419 | 40,320 | 610 |
| `fastapi-deprecation-response-headers` | Codex CLI | 1 | FAIL 0 | 14/137 (0.10) | 2m 00s | 6m 19s | 538,380 | 512,128 | 5,289 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Codex CLI | 2 | FAIL 0 | 136/137 (0.99) | 7m 03s | 10m 15s | 2,340,722 | 2,273,792 | 19,844 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Codex CLI | 3 | FAIL 0 | 136/137 (0.99) | 7m 03s | 11m 01s | 1,295,352 | 1,223,168 | 19,522 | - | - | - | - |
| `httpx-multipart-response-parsing` | Fiber | 1 | FAIL 0 | 101/122 (0.83) | 2m 03s | 3m 24s | 263,572 | 219,648 | 4,007 | 11 | 39,055 | 18,048 | 563 |
| `httpx-multipart-response-parsing` | Fiber | 2 | FAIL 0 | 121/122 (0.99) | 4m 37s | 5m 52s | 896,372 | 779,136 | 7,918 | 21 | 176,973 | 121,600 | 569 |
| `httpx-multipart-response-parsing` | Fiber | 3 | FAIL 0 | 121/122 (0.99) | 4m 59s | 6m 10s | 817,227 | 702,976 | 6,931 | 22 | 174,480 | 118,528 | 673 |
| `httpx-multipart-response-parsing` | Codex CLI | 1 | PASS 1 | 122/122 (1.00) | 4m 15s | 12m 58s | 516,698 | 457,856 | 10,158 | - | - | - | - |
| `httpx-multipart-response-parsing` | Codex CLI | 2 | PASS 1 | 122/122 (1.00) | 4m 19s | 7m 01s | 512,685 | 476,032 | 12,676 | - | - | - | - |
| `httpx-multipart-response-parsing` | Codex CLI | 3 | PASS 1 | 122/122 (1.00) | 4m 04s | 5m 44s | 533,433 | 496,896 | 11,117 | - | - | - | - |
| `katex-multicolumn-array-spans` | Fiber | 1 | FAIL 0 | 0/94 (0.00) | 57s | 2m 27s | 167,644 | 133,120 | 1,503 | 9 | 18,790 | 5,248 | 398 |
| `katex-multicolumn-array-spans` | Fiber | 2 | FAIL 0 | 0/94 (0.00) | 1m 00s | 2m 05s | 230,873 | 188,544 | 1,538 | 4 | 6,226 | 0 | 35 |
| `katex-multicolumn-array-spans` | Fiber | 3 | FAIL 0 | 0/94 (0.00) | 54s | 2m 06s | 157,502 | 125,440 | 1,402 | 2 | 2,104 | 0 | 52 |
| `katex-multicolumn-array-spans` | Codex CLI | 1 | FAIL 0 | 0/94 (0.00) | 4m 51s | 10m 16s | 1,329,023 | 1,275,520 | 14,154 | - | - | - | - |
| `katex-multicolumn-array-spans` | Codex CLI | 2 | FAIL 0 | 0/94 (0.00) | 6m 25s | 7m 48s | 1,603,666 | 1,545,216 | 18,932 | - | - | - | - |
| `katex-multicolumn-array-spans` | Codex CLI | 3 | FAIL 0 | 0/94 (0.00) | 2m 38s | 4m 25s | 711,614 | 680,192 | 5,759 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Fiber | 1 | FAIL 0 | 0/49 (0.00) | 54s | 4m 31s | 204,653 | 169,472 | 1,049 | 5 | 8,254 | 1,152 | 104 |
| `meriyah-explicit-resource-declarations` | Fiber | 2 | FAIL 0 | 0/49 (0.00) | 54s | 3m 11s | 166,305 | 144,512 | 1,014 | 3 | 4,257 | 1,280 | 15 |
| `meriyah-explicit-resource-declarations` | Fiber | 3 | FAIL 0 | 0/49 (0.00) | 1m 04s | 3m 52s | 311,780 | 270,336 | 1,894 | 7 | 14,916 | 6,528 | 290 |
| `meriyah-explicit-resource-declarations` | Codex CLI | 1 | PASS 1 | 49/49 (1.00) | 9m 54s | 20m 07s | 4,444,204 | 4,353,152 | 20,735 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Codex CLI | 2 | FAIL 0 | 12/49 (0.24) | 3m 33s | 8m 19s | 1,037,038 | 952,320 | 6,833 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Codex CLI | 3 | FAIL 0 | 44/49 (0.90) | 7m 51s | 10m 26s | 1,765,718 | 1,695,616 | 15,594 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Fiber | 1 | FAIL 0 | 35/72 (0.49) | 2m 27s | 4m 09s | 607,620 | 499,712 | 4,858 | 22 | 101,102 | 61,824 | 1,319 |
| `python-statemachine-state-data-scoping` | Fiber | 2 | FAIL 0 | 4/72 (0.06) | 1m 34s | 4m 07s | 259,320 | 213,120 | 3,163 | 12 | 34,546 | 11,520 | 756 |
| `python-statemachine-state-data-scoping` | Fiber | 3 | FAIL 0 | 0/72 (0.00) | 2m 52s | 4m 36s | 704,316 | 648,448 | 5,510 | 10 | 41,924 | 18,560 | 212 |
| `python-statemachine-state-data-scoping` | Codex CLI | 1 | FAIL 0 | 54/72 (0.75) | 12m 25s | 17m 56s | 6,699,777 | 6,593,280 | 23,480 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Codex CLI | 2 | FAIL 0 | 41/72 (0.57) | 14m 14s | 16m 16s | 9,867,968 | 9,686,656 | 34,890 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Codex CLI | 3 | FAIL 0 | 41/72 (0.57) | 7m 22s | 9m 55s | 3,220,636 | 3,139,328 | 15,942 | - | - | - | - |
| `scc-bounded-memory-spilling` | Fiber | 1 | FAIL 0 | 0/31 (0.00) | 2m 33s | 5m 45s | 250,594 | 205,312 | 3,559 | 7 | 16,463 | 9,088 | 416 |
| `scc-bounded-memory-spilling` | Fiber | 2 | FAIL 0 | 0/31 (0.00) | 2m 47s | 5m 20s | 321,253 | 258,432 | 3,570 | 12 | 39,627 | 19,328 | 955 |
| `scc-bounded-memory-spilling` | Fiber | 3 | FAIL 0 | 0/31 (0.00) | 1m 41s | 5m 39s | 303,619 | 258,048 | 3,526 | 13 | 38,637 | 20,352 | 862 |
| `scc-bounded-memory-spilling` | Codex CLI | 1 | PASS 1 | 31/31 (1.00) | 4m 12s | 8m 06s | 1,283,460 | 1,242,880 | 10,364 | - | - | - | - |
| `scc-bounded-memory-spilling` | Codex CLI | 2 | PASS 1 | 31/31 (1.00) | 8m 11s | 9m 55s | 3,139,882 | 3,005,568 | 23,602 | - | - | - | - |
| `scc-bounded-memory-spilling` | Codex CLI | 3 | FAIL 0 | 28/31 (0.90) | 5m 56s | 11m 33s | 1,230,067 | 1,190,144 | 11,438 | - | - | - | - |

## Matched-effort rerun (#6026)

### Reasoning effort per arm

- Fiber, #5821 arm: thinking `medium`. `session_status` in all 27 events logs reports `"thinking":"medium"`, Fiber's default.
- Fiber, #6026 rerun: thinking `high`. `session_status` in all 27 events logs reports `"thinking":"high"` and no other level.
- Codex CLI, #5821 arm: `reasoning_effort=high`, read from its own session records. It was not rerun; the #5821 results are the Codex numbers here.

### Rerun details

- The rerun covered all 9 tasks 3 times each for the Fiber arm only, 27 cells. Every cell has one terminal verifier result. The task checksums match the #5821 run, so no cell mixes task revisions.
- It used the same image, `chatgpt.com` allowlist, verifier, model (`codex/gpt-6-luna`), Codex subscription login and Fiber binary as #5821. The binary reports `fiber 0.0.0 (3b38348)`. Only the effort differs: `command_for` in `pier_fiber_agent.py` now passes `-c thinking=high`.
- `thinking` is the key this binary reads (`docs/configuration.md`, "thinking"). The first smoke cell passed `-c model_reasoning_effort=high`, the key the Harbor adapter uses; the binary ignored it and the cell ran at `medium`. That attempt is kept out of the results. The Harbor adapter's `reasoning_effort` option sends the same key, so it has the same gap.
- Cells ran one at a time with Pier's `--override-cpus 6`; the live container showed `NanoCpus=6000000000`. Pier 0.3.1 has no blkio weight option, so that limit was not applied. Before each cell the run would wait while `/proc/pressure/io` `some avg60` was above 30; the check never held a cell. Each cell's compose project was taken down after the cell.
- Two 2-hour shell deadlines stopped the runner during the httpx sample 2 and scc sample 1 cells. The runner kept the completed cells and moved those two partial attempts aside; the cells were rerun from the manifest. Quota stayed above the 40% stop floor: 44% weekly before the rerun, 42% after.

### Comparison

A pass requires verifier reward of at least 1 with observed execution evidence. An empty-patch cell is one whose `artifacts/model.patch` is zero bytes. Fiber totals include reviewer usage. Mean f2p is the mean of the per-cell fail-to-pass fraction.

| Arm | Reasoning effort | Samples | Passes | Mean f2p | Empty-patch cells | Mean agent wall | Mean trial wall | Input including cache | Cache read | Output |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| Fiber, #5821 | medium | 27 | 0/27 | 0.17 | 10/27 | 2m 28s | 5m 05s | 12,525,649 | 10,853,888 | 101,593 |
| Fiber, #6026 rerun | high | 27 | 8/27 | 0.75 | 0/27 | 8m 58s | 10m 23s | 79,996,237 | 75,892,608 | 496,053 |
| Codex CLI, #5821 | high | 27 | 6/27 | 0.67 | 1/27 | 6m 22s | 10m 22s | 59,135,984 | 57,299,712 | 410,871 |

### Summary by task at each effort

| Task | Fiber medium passes | Fiber medium mean f2p | Fiber high passes | Fiber high mean f2p | Codex CLI high passes | Codex CLI high mean f2p | Fiber medium empty patches | Fiber high empty patches |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| `anko-typed-variable-bindings` | 0/3 | 0.30 | 0/3 | 0.70 | 0/3 | 0.56 | 0/3 | 0/3 |
| `arktype-json-schema-refs-dependencies` | 0/3 | 0.01 | 0/3 | 0.77 | 0/3 | 0.95 | 0/3 | 0/3 |
| `expr-try-catch-errors` | 0/3 | 0.03 | 0/3 | 0.16 | 0/3 | 0.49 | 1/3 | 0/3 |
| `fastapi-deprecation-response-headers` | 0/3 | 0.10 | 0/3 | 0.69 | 0/3 | 0.70 | 0/3 | 0/3 |
| `httpx-multipart-response-parsing` | 0/3 | 0.94 | 3/3 | 1.00 | 3/3 | 1.00 | 0/3 | 0/3 |
| `katex-multicolumn-array-spans` | 0/3 | 0.00 | 2/3 | 0.99 | 0/3 | 0.00 | 3/3 | 0/3 |
| `meriyah-explicit-resource-declarations` | 0/3 | 0.00 | 0/3 | 0.92 | 1/3 | 0.71 | 3/3 | 0/3 |
| `python-statemachine-state-data-scoping` | 0/3 | 0.18 | 0/3 | 0.51 | 0/3 | 0.63 | 0/3 | 0/3 |
| `scc-bounded-memory-spilling` | 0/3 | 0.00 | 3/3 | 1.00 | 2/3 | 0.97 | 3/3 | 0/3 |

### Does early quitting persist at high?

No. At thinking `high`, 0 of 27 Fiber cells ended with an empty patch, against 10 of 27 at `medium`. All 10 `medium` quits were on four tasks: katex (3), meriyah (3), scc (3) and expr-try-catch-errors (1). Mean agent wall rose from 2m 28s to 8m 58s, above Codex CLI's 6m 22s, and input tokens rose from 12.5M to 80.0M against Codex CLI's 59.1M.

Fiber at `high` passed 8 of 27 cells (httpx 3, scc 3, katex 2) against Codex CLI's 6 of 27, and its mean f2p is 0.75 against 0.67. Fiber's 8 passes against Codex CLI's 6 are within the noise of 3 samples per task; this file makes no ranking claim. Fiber still trails Codex CLI on `arktype-json-schema-refs-dependencies` (0.77 against 0.95), `expr-try-catch-errors` (0.16 against 0.49) and `python-statemachine-state-data-scoping` (0.51 against 0.63).

The persistence arm, which adds a paragraph to the session's opening instructions telling the agent to keep working until the task is done and verified, runs only when Fiber still quits early at `high`. It was skipped because the quit count is zero. This count of 10 empty patches at `medium` is higher than the 7 the ticket cites; the file counts zero-byte patches only.

### Per-sample results, Fiber at thinking high

| Task | Sample | Result | f2p | Patch bytes | Agent wall | Trial wall | Input including cache | Cache read | Output |
|---|---:|---|---:|---:|---:|---:|---:|---:|---:|
| `anko-typed-variable-bindings` | 1 | FAIL 0 | 7/9 (0.78) | 99,886 | 5m 58s | 7m 47s | 1,170,927 | 1,064,064 | 13,279 |
| `anko-typed-variable-bindings` | 2 | FAIL 0 | 5/9 (0.56) | 99,596 | 4m 29s | 5m 29s | 772,624 | 669,952 | 10,012 |
| `anko-typed-variable-bindings` | 3 | FAIL 0 | 7/9 (0.78) | 100,111 | 6m 36s | 7m 26s | 1,615,306 | 1,520,768 | 15,191 |
| `arktype-json-schema-refs-dependencies` | 1 | FAIL 0 | 23/25 (0.92) | 19,499 | 13m 15s | 15m 11s | 4,680,688 | 4,531,840 | 23,070 |
| `arktype-json-schema-refs-dependencies` | 2 | FAIL 0 | 12/25 (0.48) | 5,878 | 5m 19s | 7m 18s | 761,553 | 702,208 | 6,212 |
| `arktype-json-schema-refs-dependencies` | 3 | FAIL 0 | 23/25 (0.92) | 19,532 | 11m 12s | 13m 05s | 2,748,409 | 2,620,416 | 22,903 |
| `expr-try-catch-errors` | 1 | FAIL 0 | 5/79 (0.06) | 3,032 | 3m 46s | 6m 01s | 888,959 | 814,464 | 7,431 |
| `expr-try-catch-errors` | 2 | FAIL 0 | 5/79 (0.06) | 2,803 | 2m 47s | 5m 23s | 451,824 | 392,832 | 4,998 |
| `expr-try-catch-errors` | 3 | FAIL 0 | 27/79 (0.34) | 30,232 | 6m 56s | 10m 18s | 1,888,006 | 1,718,400 | 11,977 |
| `fastapi-deprecation-response-headers` | 1 | FAIL 0 | 136/137 (0.99) | 281,029 | 11m 29s | 13m 44s | 4,493,941 | 4,315,520 | 23,623 |
| `fastapi-deprecation-response-headers` | 2 | FAIL 0 | 134/137 (0.98) | 32,561 | 10m 02s | 11m 53s | 3,497,495 | 3,301,760 | 22,219 |
| `fastapi-deprecation-response-headers` | 3 | FAIL 0 | 15/137 (0.11) | 7,685 | 3m 05s | 5m 00s | 546,934 | 486,272 | 6,919 |
| `httpx-multipart-response-parsing` | 1 | PASS 1 | 122/122 (1.00) | 13,484 | 6m 22s | 7m 23s | 1,369,540 | 1,273,472 | 13,815 |
| `httpx-multipart-response-parsing` | 2 | PASS 1 | 122/122 (1.00) | 13,809 | 7m 57s | 8m 45s | 2,022,172 | 1,894,144 | 19,189 |
| `httpx-multipart-response-parsing` | 3 | PASS 1 | 122/122 (1.00) | 14,259 | 9m 22s | 10m 09s | 2,435,736 | 2,288,384 | 22,522 |
| `katex-multicolumn-array-spans` | 1 | PASS 1 | 94/94 (1.00) | 15,928 | 9m 17s | 10m 28s | 2,440,641 | 2,307,456 | 19,804 |
| `katex-multicolumn-array-spans` | 2 | FAIL 0 | 92/94 (0.98) | 16,394 | 14m 46s | 15m 27s | 7,148,793 | 6,911,104 | 30,697 |
| `katex-multicolumn-array-spans` | 3 | PASS 1 | 94/94 (1.00) | 18,967 | 13m 23s | 14m 12s | 5,433,000 | 5,242,496 | 29,980 |
| `meriyah-explicit-resource-declarations` | 1 | FAIL 0 | 42/49 (0.86) | 13,570 | 11m 02s | 12m 26s | 3,338,222 | 3,144,704 | 19,095 |
| `meriyah-explicit-resource-declarations` | 2 | FAIL 0 | 47/49 (0.96) | 22,410 | 10m 45s | 12m 07s | 4,378,332 | 4,151,936 | 21,868 |
| `meriyah-explicit-resource-declarations` | 3 | FAIL 0 | 46/49 (0.94) | 13,334 | 9m 48s | 10m 49s | 3,649,895 | 3,505,408 | 18,010 |
| `python-statemachine-state-data-scoping` | 1 | FAIL 0 | 0/72 (0.00) | 10,503 | 3m 31s | 4m 16s | 773,165 | 656,768 | 7,969 |
| `python-statemachine-state-data-scoping` | 2 | FAIL 0 | 67/72 (0.93) | 18,198 | 12m 42s | 13m 40s | 7,495,757 | 7,201,920 | 26,179 |
| `python-statemachine-state-data-scoping` | 3 | FAIL 0 | 43/72 (0.60) | 24,383 | 15m 19s | 16m 17s | 7,058,091 | 6,812,288 | 24,970 |
| `scc-bounded-memory-spilling` | 1 | PASS 1 | 31/31 (1.00) | 10,170 | 8m 00s | 8m 57s | 1,774,640 | 1,649,024 | 18,138 |
| `scc-bounded-memory-spilling` | 2 | PASS 1 | 31/31 (1.00) | 16,026 | 12m 02s | 13m 03s | 3,704,542 | 3,517,056 | 26,681 |
| `scc-bounded-memory-spilling` | 3 | PASS 1 | 31/31 (1.00) | 20,324 | 12m 42s | 13m 55s | 3,457,045 | 3,197,952 | 29,302 |

### Reproducing the f2p numbers

`<jobs-dir>` is a Pier jobs directory with one subdirectory per cell. This script prints each cell's reward, f2p counts and patch size. Run it as `python3 -I f2p.py <jobs-dir>`.

```python
"""Per-cell f2p and empty-patch table from a Pier jobs dir: python3 -I f2p.py <jobs-dir>"""
import json
import sys
from pathlib import Path

jobs = Path(sys.argv[1])
print("cell\treward\tf2p_passed\tf2p_total\tf2p\tpatch_bytes")
for cell in sorted(p for p in jobs.iterdir() if p.is_dir()):
    trials = [r.parent for r in cell.rglob("result.json") if (r.parent / "verifier" / "reward.json").is_file()]
    if len(trials) != 1:
        print(f"{cell.name}\tNO-SINGLE-TERMINAL-RESULT({len(trials)})")
        continue
    t = trials[0]
    reward = json.loads((t / "verifier" / "reward.json").read_text())
    patch = t / "artifacts" / "model.patch"
    size = patch.stat().st_size if patch.is_file() else -1
    print(f"{cell.name}\t{reward['reward']}\t{reward['f2p_passed']}\t{reward['f2p_total']}\t{reward['f2p']:.4f}\t{size}")
```
