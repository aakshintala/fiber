# What a single model call costs through the hub

Going through the hub, with a process for each call, adds a median of 12.5 ms
to a call made alone, 14.9 ms at 10 at once and 25.9 ms at 50 at once. Making
the same call inside the program with Fiber's crates adds 3.9, 5.1 and 8.8 ms.
Each waiting call's process holds 2.8 MiB of private memory, 0.9 MiB of it the
audio file, and the hub grows by 0.8 MiB in all at 50 calls. Beside a call that
takes a second, the time is 1.3% to 2.6% at the median. It is more than noise:
every call through the hub took longer than the direct median, by at least
6 ms, while 95% of direct calls stayed within 2 ms of it. The worst of 1,800
calls made 50 at once took 148 ms longer.

Measured on 2026-12-25 for the Fiber2 draft's "A process for each single call"
and "Measuring what the hub adds to a call"
([`runtime.md`](https://github.com/aakshintala/fiber-v002-spec/blob/58179dbbe54f/working/runtime.md)).
It is a throwaway prototype. Fiber does not have single calls or transcription.

## The question

What does one model call, with no agent, cost in time and memory when it goes
through the hub and gets a process of its own?

## Setup

- Intel Core i7-14700, 28 threads, 30 GiB of memory. Ubuntu 26.10, Linux
  7.3.0-15-generic, x86_64. CPU governor `powersave`. Logs on XFS on an NVMe
  disk.
- Release builds with Rust 1.99.1, using Fiber's release profile.
- `prototype.patch` applies to `7f5c1396fdb4a5abf17770a5377e0c386d19a350`.
- The machine ran other builds throughout. The load average is in
  `results/load.csv`; over the three timing runs its one-minute figure was
  between 9.7 and 15.0 at each start and end.

One request is a POST of a 960,044-byte file, the size of 30 s of 16 kHz mono
16-bit WAV. A stand-in server on the same machine takes the whole file, waits
1,000 ms and returns a fixed sentence. It uses a thread per connection.
`ProviderServer` in `crates/fakes` was not used: its responder answers one
request at a time, so a fixed wait there would make 50 calls queue.

| Way | What happens |
|---|---|
| Direct | The measuring program sends the request with `ureq`. No Fiber code, no log. |
| Library | The measuring program calls the prototype's `single_call::run`: it creates a log, writes the request, sends it with `net::agent` and writes the result. |
| Hub | The program sends a `single_call` command to a running hub. The hub starts `fiber single-call`, which calls the same `single_call::run`, prints one line and exits. The hub passes that line back. |

Every way opens a new connection for each call. `single_call::run` uses the
`log` crate's own writer, with a new session id for each call. It fsyncs
before the request and after the result, as Fiber does around a model call.

All hub calls share one connection to the hub, opened before the clock starts,
as one program would. The three ways run in turn, and the one that goes first
changes each time. One call each way is made first and not counted.

## Time

Added time is the call's time less the median direct call in the same run at
the same number at once. Three runs of 12 rounds; a round has five calls made
alone, one burst of 10 and one of 50, each way. In ms.

| At once | Way | Calls | Median total | Added: median | Added: 95th | Added: range |
|---|---|---|---|---|---|---|
| 1 | direct | 180 | 1001.2 | 0.0 | 0.9 | -0.5 to 4.5 |
| 1 | library | 180 | 1005.1 | 3.9 | 23.3 | 1.4 to 50.7 |
| 1 | hub | 180 | 1013.7 | 12.5 | 25.9 | 6.1 to 36.6 |
| 10 | direct | 360 | 1001.6 | 0.0 | 1.9 | -1.0 to 5.0 |
| 10 | library | 360 | 1006.7 | 5.1 | 31.7 | 1.6 to 38.4 |
| 10 | hub | 360 | 1016.5 | 14.9 | 29.5 | 6.2 to 36.0 |
| 50 | direct | 1800 | 1002.0 | 0.0 | 1.8 | -1.6 to 15.7 |
| 50 | library | 1800 | 1010.8 | 8.8 | 25.0 | 1.9 to 39.0 |
| 50 | hub | 1800 | 1027.9 | 25.9 | 67.3 | 9.4 to 148.3 |

### Where the hub way's time goes

Median and 95th percentile, in ms. The medians of the steps do not add up to
the median of the whole.

| Step | 1 at once | 10 | 50 |
|---|---|---|---|
| Client to hub, with any queue there | 0.07 (0.11) | 1.35 (4.73) | 7.76 (38.62) |
| Start the process, to its `main` | 1.85 (3.17) | 1.62 (4.50) | 1.67 (4.76) |
| `main` to the call: panic hook, arguments | 0.49 (0.76) | 0.46 (0.70) | 0.51 (0.78) |
| Log: create it, with its fsyncs | 0.98 (5.30) | 1.42 (4.43) | 2.79 (8.17) |
| Log: the request, fsynced | 0.53 (0.97) | 1.03 (3.94) | 1.75 (6.97) |
| Call: read the audio file | 0.65 (0.89) | 0.60 (0.81) | 0.63 (1.03) |
| Call: build the HTTP client | 4.25 (7.76) | 5.25 (9.44) | 6.00 (15.92) |
| Call: send and receive, less the 1,000 ms wait | 1.01 (2.21) | 1.10 (2.50) | 1.29 (3.78) |
| Log: the result, fsynced | 1.31 (15.07) | 0.64 (16.86) | 0.57 (9.41) |
| Return: process to hub | 0.20 (0.38) | 0.18 (0.63) | 0.17 (0.33) |
| Return: hub to client | 0.11 (0.42) | 0.07 (0.65) | 0.07 (0.30) |

- **The largest step for a call made alone is building the HTTP client**, not
  starting the process. `net::config` loads the system's certificates once per
  process. A library pays that on its first call only (0.00 ms after that); a
  process per call pays it every time. These requests were plain HTTP and did
  not need the certificates, but a call to a real provider would.
- **At 50 at once, the queue at the hub is the largest step.** The prototype
  starts each process on the thread that reads the client's connection, so
  commands on one connection wait for the starts ahead of them.
- **The slow tail of the library way is the log**, and so is much of the hub
  way's below 50 at once: an fsync's 95th percentile reaches 15 to 20 ms on
  this busy disk.

The library way's steps are in `summarize.py`'s output.

### The hub's own start

20 runs, each with an empty Fiber home, in ms.

| From | To | Median | Range |
|---|---|---|---|
| Starting the hub | Its hello on the socket | 15.9 | 5.2 to 17.4 |
| Sending the first call | Its result, with no wait at the server | 47.1 | 41.9 to 55.2 |
| Sending the second call | The same | 9.0 | 7.0 to 11.1 |

The first call after a start also waits for the hub to read the login shell's
environment. These two calls sent a 1 KiB file.

## Memory

Read halfway through a 2,000 ms wait. Four repeats, each with a new hub that
had served one call. In KiB, median and range. RssAnon is private memory. PSS
counts a page shared by several processes as a share for each.

One call's process, with the 960,044-byte file:

| At once | Processes | RssAnon | RSS | PSS |
|---|---|---|---|---|
| 1 | 4 | 2,828 (2,824 to 2,828) | 10,262 (10,176 to 10,444) | 5,546 (5,527 to 5,696) |
| 10 | 40 | 2,824 (2,820 to 2,828) | 10,316 (10,088 to 10,500) | 3,358 (3,338 to 3,417) |
| 50 | 200 | 2,824 (2,820 to 2,828) | 10,286 (10,076 to 10,536) | 2,956 (2,943 to 2,999) |

With a 1 KiB file, RssAnon is 1,888 KiB (1,884 to 1,892) and RSS about
9,300 KiB. The rest of the RSS is mostly the `fiber` binary's own pages, which
the processes share.

**Peak RSS is about 10,300 KiB, and 10,536 KiB at most.** That is the highest
RSS seen while waiting. The kernel's own peak, `VmHWM`, read by each process
after its result was logged, was 8,988 to 10,356 KiB. It is often below the
RSS the same kind of process was seen holding, so it reads low and the higher
figure is given. A short peak after the wait and above it could be missed.

Growth in RssAnon of the one long-lived process, from just before the calls to
halfway through their wait, with the 960,044-byte file:

| At once | Hub | Program, direct | Program, library |
|---|---|---|---|
| 1 | 0 (0 to 0) | 1,200 (1,200 to 1,200) | 836 (836 to 836) |
| 10 | 140 (140 to 140) | 12,328 (12,328 to 12,328) | 12,000 (12,000 to 12,000) |
| 50 | 792 (788 to 792) | 61,612 (61,612 to 61,616) | 61,452 (61,452 to 61,452) |

The hub held 1,462 KiB of RssAnon before the calls. After 50 it settled at
2,104 KiB. The hub's growth at 50 is about 16 KiB a call, for a thread and a
pipe each.

At 50 at once that is about 139 MiB of private memory through the hub (50
processes and the hub's growth) and 60 MiB in a library: about 1.6 MiB more
for each call.

## What this shows and does not show

It shows the fixed cost of the hub and a process per call, on one busy Linux
machine, for the simplest build of each.

It does not show:

- **Real transcription.** Nothing here was sent to a provider.
- **The time to open a new connection to a real provider**, with DNS, TCP and
  TLS. A process per call cannot reuse a connection, so it would pay this each
  time. The connections here were to the same machine, without TLS.
- A quiet machine. The figures include other work's effect on the CPU and disk.
- macOS, or Linux on arm64.
- What tuning would save. Loading certificates only when needed, or starting
  processes off the connection's thread, was not tried.

## Measuring it again

From a clean checkout of the base commit that also has this directory. The
prototype adds `crates/single-call`, which the measuring program needs, so it
builds only with the patch applied. Its manifest is kept as
`measure/manifest.toml`, and `run.sh` copies it to `Cargo.toml`, so tools that
load every manifest in the repository still work without the patch.

```sh
git apply research/single-call-cost/prototype.patch
research/single-call-cost/run.sh /tmp/single-call
```

`run.sh` builds both programs, takes the measurements above and prints the
tables. It takes about 20 minutes after the builds. Give it a short path on a
real disk: the hub's socket path has a 107-byte limit, and the logs' fsyncs
count. On a shared build machine, run it inside `yard slot run --`.

`python3 research/single-call-cost/summarize.py` prints the tables from the
committed `results/`:

- `timing-1.csv` to `timing-3.csv`: one line per call, in microseconds from
  its start.
- `memory.csv`: one line per process, in KiB.
- `hub-start.csv`: one line per start of the hub.
- `load.csv`: the load average at the start and end of each run.
