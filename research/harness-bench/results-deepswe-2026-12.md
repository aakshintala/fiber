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

A pass requires verifier reward of at least 1 with observed execution evidence. Six Codex CLI samples passed; no Fiber sample passed. The sample size is 3; no standard deviation is reported.

### Summary by task

| Task | Fiber mean (min-max) | Fiber passes | Codex CLI mean (min-max) | Codex CLI passes | Fiber mean agent wall | Codex CLI mean agent wall |
|---|---|---:|---|---:|---:|---:|
| `anko-typed-variable-bindings` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 4m 19s | 4m 09s |
| `arktype-json-schema-refs-dependencies` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 2m 32s | 7m 57s |
| `expr-try-catch-errors` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 3m 15s | 6m 28s |
| `fastapi-deprecation-response-headers` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 1m 37s | 5m 22s |
| `httpx-multipart-response-parsing` | 0.00 (0-0) | 0/3 | 1.00 (1-1) | 3/3 | 3m 53s | 4m 13s |
| `katex-multicolumn-array-spans` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 57s | 4m 38s |
| `meriyah-explicit-resource-declarations` | 0.00 (0-0) | 0/3 | 0.33 (0-1) | 1/3 | 57s | 7m 06s |
| `python-statemachine-state-data-scoping` | 0.00 (0-0) | 0/3 | 0.00 (0-0) | 0/3 | 2m 18s | 11m 20s |
| `scc-bounded-memory-spilling` | 0.00 (0-0) | 0/3 | 0.67 (0-1) | 2/3 | 2m 20s | 6m 06s |

### Totals per arm

| Arm | Samples | Passes | Mean agent wall | Mean trial wall | Input including cache | Cache read | Output |
|---|---:|---:|---:|---:|---:|---:|---:|
| Fiber | 27 | 0/27 | 2m 28s | 5m 05s | 12,525,649 | 10,853,888 | 101,593 |
| Codex CLI | 27 | 6/27 | 6m 22s | 10m 22s | 59,135,984 | 57,299,712 | 410,871 |

Fiber totals include reviewer usage. The split is:

| Fiber part | Model calls | Input including cache | Cache read | Output |
|---|---:|---:|---:|---:|
| Agent | 611 | 11,108,775 | 10,064,000 | 87,658 |
| Reviewer | 319 | 1,416,874 | 789,888 | 13,935 |

### Per-sample results

Reviewer columns apply only to Fiber. Fiber input includes cache and reviewer calls.

| Task | Arm | Sample | Result | Agent wall | Trial wall | Input including cache | Cache read | Output | Reviewer calls | Reviewer input including cache | Reviewer cache read | Reviewer output |
|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| `anko-typed-variable-bindings` | Fiber | 1 | FAIL 0 | 7m 30s | 9m 26s | 2,672,769 | 2,563,200 | 11,063 | 22 | 161,802 | 114,688 | 491 |
| `anko-typed-variable-bindings` | Fiber | 2 | FAIL 0 | 2m 50s | 4m 51s | 500,518 | 429,312 | 4,164 | 18 | 81,703 | 55,040 | 1,013 |
| `anko-typed-variable-bindings` | Fiber | 3 | FAIL 0 | 2m 37s | 4m 47s | 485,747 | 401,536 | 3,740 | 21 | 89,014 | 49,024 | 1,203 |
| `anko-typed-variable-bindings` | Codex CLI | 1 | FAIL 0 | 5m 18s | 10m 47s | 1,222,177 | 1,136,512 | 9,756 | - | - | - | - |
| `anko-typed-variable-bindings` | Codex CLI | 2 | FAIL 0 | 3m 36s | 8m 38s | 1,062,803 | 1,015,040 | 9,237 | - | - | - | - |
| `anko-typed-variable-bindings` | Codex CLI | 3 | FAIL 0 | 3m 33s | 5m 31s | 956,058 | 911,616 | 8,745 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Fiber | 1 | FAIL 0 | 1m 41s | 6m 00s | 376,830 | 320,384 | 2,918 | 7 | 21,839 | 3,968 | 95 |
| `arktype-json-schema-refs-dependencies` | Fiber | 2 | FAIL 0 | 3m 58s | 8m 20s | 340,996 | 305,152 | 2,689 | 8 | 25,238 | 11,776 | 255 |
| `arktype-json-schema-refs-dependencies` | Fiber | 3 | FAIL 0 | 1m 56s | 5m 47s | 242,265 | 183,040 | 1,805 | 6 | 16,190 | 2,432 | 52 |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 1 | FAIL 0 | 6m 13s | 11m 41s | 1,396,767 | 1,348,480 | 11,448 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 2 | FAIL 0 | 12m 04s | 14m 17s | 4,266,917 | 4,191,872 | 23,712 | - | - | - | - |
| `arktype-json-schema-refs-dependencies` | Codex CLI | 3 | FAIL 0 | 5m 33s | 8m 59s | 1,386,610 | 1,316,864 | 12,844 | - | - | - | - |
| `expr-try-catch-errors` | Fiber | 1 | FAIL 0 | 2m 11s | 6m 12s | 222,074 | 177,152 | 2,157 | 11 | 32,012 | 11,008 | 422 |
| `expr-try-catch-errors` | Fiber | 2 | FAIL 0 | 3m 42s | 7m 58s | 559,127 | 480,384 | 5,082 | 13 | 46,195 | 19,840 | 635 |
| `expr-try-catch-errors` | Fiber | 3 | FAIL 0 | 3m 52s | 7m 36s | 693,370 | 576,768 | 7,366 | 19 | 75,218 | 34,688 | 1,095 |
| `expr-try-catch-errors` | Codex CLI | 1 | FAIL 0 | 7m 38s | 12m 47s | 3,267,254 | 3,184,512 | 21,362 | - | - | - | - |
| `expr-try-catch-errors` | Codex CLI | 2 | FAIL 0 | 10m 48s | 14m 26s | 3,349,018 | 3,261,440 | 31,084 | - | - | - | - |
| `expr-try-catch-errors` | Codex CLI | 3 | FAIL 0 | 57s | 4m 28s | 158,057 | 133,632 | 2,354 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Fiber | 1 | FAIL 0 | 1m 25s | 4m 23s | 207,033 | 156,672 | 2,814 | 9 | 36,654 | 18,560 | 341 |
| `fastapi-deprecation-response-headers` | Fiber | 2 | FAIL 0 | 1m 20s | 4m 06s | 216,738 | 171,904 | 2,504 | 10 | 35,236 | 15,488 | 504 |
| `fastapi-deprecation-response-headers` | Fiber | 3 | FAIL 0 | 2m 05s | 4m 42s | 345,532 | 272,128 | 3,849 | 15 | 78,419 | 40,320 | 610 |
| `fastapi-deprecation-response-headers` | Codex CLI | 1 | FAIL 0 | 2m 00s | 6m 19s | 538,380 | 512,128 | 5,289 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Codex CLI | 2 | FAIL 0 | 7m 03s | 10m 15s | 2,340,722 | 2,273,792 | 19,844 | - | - | - | - |
| `fastapi-deprecation-response-headers` | Codex CLI | 3 | FAIL 0 | 7m 03s | 11m 01s | 1,295,352 | 1,223,168 | 19,522 | - | - | - | - |
| `httpx-multipart-response-parsing` | Fiber | 1 | FAIL 0 | 2m 03s | 3m 24s | 263,572 | 219,648 | 4,007 | 11 | 39,055 | 18,048 | 563 |
| `httpx-multipart-response-parsing` | Fiber | 2 | FAIL 0 | 4m 37s | 5m 52s | 896,372 | 779,136 | 7,918 | 21 | 176,973 | 121,600 | 569 |
| `httpx-multipart-response-parsing` | Fiber | 3 | FAIL 0 | 4m 59s | 6m 10s | 817,227 | 702,976 | 6,931 | 22 | 174,480 | 118,528 | 673 |
| `httpx-multipart-response-parsing` | Codex CLI | 1 | PASS 1 | 4m 15s | 12m 58s | 516,698 | 457,856 | 10,158 | - | - | - | - |
| `httpx-multipart-response-parsing` | Codex CLI | 2 | PASS 1 | 4m 19s | 7m 01s | 512,685 | 476,032 | 12,676 | - | - | - | - |
| `httpx-multipart-response-parsing` | Codex CLI | 3 | PASS 1 | 4m 04s | 5m 44s | 533,433 | 496,896 | 11,117 | - | - | - | - |
| `katex-multicolumn-array-spans` | Fiber | 1 | FAIL 0 | 57s | 2m 27s | 167,644 | 133,120 | 1,503 | 9 | 18,790 | 5,248 | 398 |
| `katex-multicolumn-array-spans` | Fiber | 2 | FAIL 0 | 1m 00s | 2m 05s | 230,873 | 188,544 | 1,538 | 4 | 6,226 | 0 | 35 |
| `katex-multicolumn-array-spans` | Fiber | 3 | FAIL 0 | 54s | 2m 06s | 157,502 | 125,440 | 1,402 | 2 | 2,104 | 0 | 52 |
| `katex-multicolumn-array-spans` | Codex CLI | 1 | FAIL 0 | 4m 51s | 10m 16s | 1,329,023 | 1,275,520 | 14,154 | - | - | - | - |
| `katex-multicolumn-array-spans` | Codex CLI | 2 | FAIL 0 | 6m 25s | 7m 48s | 1,603,666 | 1,545,216 | 18,932 | - | - | - | - |
| `katex-multicolumn-array-spans` | Codex CLI | 3 | FAIL 0 | 2m 38s | 4m 25s | 711,614 | 680,192 | 5,759 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Fiber | 1 | FAIL 0 | 54s | 4m 31s | 204,653 | 169,472 | 1,049 | 5 | 8,254 | 1,152 | 104 |
| `meriyah-explicit-resource-declarations` | Fiber | 2 | FAIL 0 | 54s | 3m 11s | 166,305 | 144,512 | 1,014 | 3 | 4,257 | 1,280 | 15 |
| `meriyah-explicit-resource-declarations` | Fiber | 3 | FAIL 0 | 1m 04s | 3m 52s | 311,780 | 270,336 | 1,894 | 7 | 14,916 | 6,528 | 290 |
| `meriyah-explicit-resource-declarations` | Codex CLI | 1 | PASS 1 | 9m 54s | 20m 07s | 4,444,204 | 4,353,152 | 20,735 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Codex CLI | 2 | FAIL 0 | 3m 33s | 8m 19s | 1,037,038 | 952,320 | 6,833 | - | - | - | - |
| `meriyah-explicit-resource-declarations` | Codex CLI | 3 | FAIL 0 | 7m 51s | 10m 26s | 1,765,718 | 1,695,616 | 15,594 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Fiber | 1 | FAIL 0 | 2m 27s | 4m 09s | 607,620 | 499,712 | 4,858 | 22 | 101,102 | 61,824 | 1,319 |
| `python-statemachine-state-data-scoping` | Fiber | 2 | FAIL 0 | 1m 34s | 4m 07s | 259,320 | 213,120 | 3,163 | 12 | 34,546 | 11,520 | 756 |
| `python-statemachine-state-data-scoping` | Fiber | 3 | FAIL 0 | 2m 52s | 4m 36s | 704,316 | 648,448 | 5,510 | 10 | 41,924 | 18,560 | 212 |
| `python-statemachine-state-data-scoping` | Codex CLI | 1 | FAIL 0 | 12m 25s | 17m 56s | 6,699,777 | 6,593,280 | 23,480 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Codex CLI | 2 | FAIL 0 | 14m 14s | 16m 16s | 9,867,968 | 9,686,656 | 34,890 | - | - | - | - |
| `python-statemachine-state-data-scoping` | Codex CLI | 3 | FAIL 0 | 7m 22s | 9m 55s | 3,220,636 | 3,139,328 | 15,942 | - | - | - | - |
| `scc-bounded-memory-spilling` | Fiber | 1 | FAIL 0 | 2m 33s | 5m 45s | 250,594 | 205,312 | 3,559 | 7 | 16,463 | 9,088 | 416 |
| `scc-bounded-memory-spilling` | Fiber | 2 | FAIL 0 | 2m 47s | 5m 20s | 321,253 | 258,432 | 3,570 | 12 | 39,627 | 19,328 | 955 |
| `scc-bounded-memory-spilling` | Fiber | 3 | FAIL 0 | 1m 41s | 5m 39s | 303,619 | 258,048 | 3,526 | 13 | 38,637 | 20,352 | 862 |
| `scc-bounded-memory-spilling` | Codex CLI | 1 | PASS 1 | 4m 12s | 8m 06s | 1,283,460 | 1,242,880 | 10,364 | - | - | - | - |
| `scc-bounded-memory-spilling` | Codex CLI | 2 | PASS 1 | 8m 11s | 9m 55s | 3,139,882 | 3,005,568 | 23,602 | - | - | - | - |
| `scc-bounded-memory-spilling` | Codex CLI | 3 | FAIL 0 | 5m 56s | 11m 33s | 1,230,067 | 1,190,144 | 11,438 | - | - | - | - |
