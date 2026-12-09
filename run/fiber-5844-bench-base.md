# Task 1: baseline and attribution

The base release run is over the `paging` RSS budget. `ContextFold`'s serialized result content dominates the folded fields, so task 1 confirms the plan's cause.

## Measurement

- Base: `68d75826431b40188bd74add85a31a5a66d3e24d`
- Box: `roundhouse-7010-plus-1`, Intel i7-13700T
- Release RSS samples (`paging_rss_kib`): 17,816; 18,572; 18,640; 18,260; 18,644 KiB
- Median: 18,572 KiB, 980 KiB over the unchanged 17,592 KiB budget
- Main-only failed release run at the base: [run 48260883529](https://github.com/aakshintala/fiber/actions/runs/48260883529), failed job [148169445472](https://github.com/aakshintala/fiber/actions/runs/48260883529/job/148169445472)

The release proof used `scripts/release-size`, then the benchmark example with the release-built Fiber binary and paging jig:

```sh
scripts/release-size
cargo build -p bench --example bench
target/debug/examples/bench --fiber <release-built-fiber> --out <bench-output.json> --only all --runs 5 --paging <release-built-paging-jig>
cargo xtask bench-report --head <bench-output.json> --doc docs/performance.md --event push --comment <bench-comment.md>
```

The recorded harness invocation was `target/debug/examples/bench --fiber <release/head/fiber> --out <bench/head.json> --only all --runs 5 --paging <release/head/paging>`. Its paging timings, retained for comparison with the head run, were:

| Metric | Runs |
| --- | --- |
| `paging_open_ms` | 524.70, 155.57, 346.63, 205.56, 327.62 |
| `paging_load_ms` | 5.00, 1.38, 2.67, 2.15, 2.74 |
| `paging_append_ms` | 1.53, 0.96, 1.96, 2.04, 2.25 |
| `paging_jump_ms` | 9.18, 3.01, 3.95, 2.79, 3.93 |
| `paging_search_ms` | 949.71, 730.11, 1,467.29, 1,030.17, 1,476.33 |
| `paging_width_ms` | 22.54, 24.37, 47.05, 31.47, 44.32 |

The full command transcript is `run/fiber-5844-bench-base.log`. The JSON output used for the field attribution remains in the temporary benchmark directory; its values are also recorded below.

## Folded field sizes

The task-1 characterization folded every generated event from the scale-1 `paging_session` through `ContextFold` and measured serialized field bytes.

| Folded data | Bytes |
| --- | ---: |
| `results_history.content` | 3,235,447 |
| `largest.content` duplicate | 45,135 |
| All other fields, including that duplicate | 133,632 |
| Text counted by the fold | 3,206,260 |

Result content is about 96% of these measured bytes and about 24 times the remaining fields. This confirms the planned residency cause.

The bench reports 1,051 calls in `paging_counts`. The fold has 1,081 completed tool-call events because it also folds the generator's trailing running turn: `paging_session.rs::running_turn` emits 30 tool-call completions after the ten completed turns. The characterization therefore expects 1,081 events; it does not change the benchmark's 1,051-call count.

## Report limitation

`cargo xtask bench-report` exited 1 in the Fiber session. Its self-check first reported that a `status-git` thread exited during an idle window. Session and TUI workloads then failed with `from_session`, including: `A connection from inside a session cannot send \`prompt\` to session ...`. The paging RSS samples and timings were collected before this report step and remain valid. No environment workaround or repeat was attempted.

## Task-1 tests

- `cargo nextest run -p tui -E 'test(context_view::tests::paging_baseline_field_bytes_show_result_content_dominating)' --no-capture` — 1 passed; field sizes printed in `run/fiber-5844-task1-characterization.log`.
- `cargo nextest list -p tui -E 'test(context_view::tests::a_completed_compaction_clears_tool_results_and_the_largest_list)'` — one selector listed in `run/fiber-5844-task1-list.log`.
- `cargo nextest run -p tui -E 'test(context_view::tests::a_completed_compaction_clears_tool_results_and_the_largest_list)'` — 1 passed in `run/fiber-5844-task1-gate.log`.
