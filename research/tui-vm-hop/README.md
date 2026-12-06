# TUI VM thread hop

Answers [#5274](https://github.com/aakshintala/fiber/issues/5274): how much
latency a TUI callback adds when the Lua VM runs on its own thread.

## Method

Measured on this Linux host on 2026-12-06. The comparison uses the same small
Lua renderer in two VMs: one called directly through `TuiVm`, the other through
`VmThread`. The renderer returns `builtin(input, width)`, so every call includes
a request round trip and one built-in back-call. The built-in returns one line
with a default span. No timeout fires.

The measurement used the optimized Rust test binary. It warmed each path with
200 calls, then took five fresh-process runs. Each run measured 500 isolated
calls one at a time and nine batches of 1,000 back-to-back calls, alternating
which path ran first per batch. The direct and worker values are the medians
of their five run medians. For each run, the hop delta is the worker median
minus the direct median; the table reports the median of those five deltas.
It includes request delivery, the `Started` message, the `NeedBuiltin` request
and reply, and the `Done` reply. It also includes scheduling the worker
thread.

The scratch harness timed calls to the private wrapper directly. It was
removed after the measurement rather than kept as a benchmark target.

## Results

| Call pattern | Direct `TuiVm` | Worker `VmThread` | Added hop |
|---|---:|---:|---:|
| Isolated call (500 samples per run) | 7.8 µs | 23.7 µs | 18.4 µs |
| Back-to-back (nine 1,000-call batches per run) | 5.0 µs/call | 17.0 µs/call | 12.5 µs/call |

Across the five runs, isolated-call hop deltas ranged from 9.1 to 22.1 µs; the
back-to-back deltas ranged from 8.8 to 14.3 µs. The isolated figures vary more
with scheduling. The back-to-back result is the steadier estimate for repeated
callbacks. These timings are specific to this host; they are not a budget for
other Linux machines or macOS.

## Host

Ubuntu 26.10, Linux `7.3.0-11-generic`, x86_64, Intel Core i7-13700T (24 logical
CPUs reported), rustc 1.99.1 (`58cf8f9c3`, 2026-10-13). The benchmark used the
release profile. It measures one renderer call and one built-in back-call, not
a full frame or a real extension's work.
