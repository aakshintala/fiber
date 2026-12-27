# Build settings and the time of the test build

Measured on 27 December 2026 on one Linux x86_64 host (28 CPUs, Rust 1.99.1)
for ticket t-2323. The macOS follow-up is at the end of this page.

## Result

Only mold gained more than the noise. No setting in `Cargo.toml`,
`.cargo/config.toml` or a crate manifest is changed. mold is an environment
setting and is not turned on by anything in this repository (see "Turning mold
on").

## Method

- Command: `cargo test --workspace --no-run --timings`, at 4 build jobs
  (the build slot's limit), with `CARGO_INCREMENTAL=1`.
- Cold: an empty target directory. Once per setting.
- Incremental: a new public function added to `crates/loop/src/lib.rs`, then
  the same command. Three such builds and one after removing the function, so
  four figures per setting.
- Link: a wrapper set as the linker timed every `cc` link. "Link" below is the
  sum over all links, which run in parallel, so it is not wall time.
- Compile: the sum of every unit's duration in the timings report. It includes
  linking.
- The host also ran other builds. The one-minute load was 15 to 36, and it
  differs between settings, so wall times compare only roughly.

## Figures

| Setting | Cold wall s | Cold compile s | Cold link s | Incremental wall s, mean (range) | Incremental link s | Load | Kept |
|---|---|---|---|---|---|---|---|
| Today (LLD, `line-tables-only`) | 532 | 2116 | 70 | 26.1 (25.1 to 27.0) | 29.5 | 18 to 25 | |
| mold 2.42.0 | 707 | 2801 | 55 | 21.9 (20.6 to 23.6) | 17.0 | 20 to 36 | wins, not wired |
| No debug info for dependencies and build scripts | 466 | 1846 | 59 | 23.5 (22.9 to 24.1) | 25.6 | 15 to 19 | no |
| `split-debuginfo = "unpacked"` | 461 | 1816 | 53 | 26.3 (25.7 to 27.0) | 26.9 | 17 to 24 | no |

- mold: links take about 40% less time and the incremental build about 4 s
  less, although mold ran under the higher load. Its cold wall and compile
  figures are higher, most likely from that load; its cold link time is lower.
- Dependency debug info: the 2.6 s incremental gap was measured under lower
  load than today's figures, and the cold wall time matches
  `split-debuginfo`, which ran under a similar load and changed nothing
  incrementally. A gain is not shown. It would also lose file and line in
  dependency backtrace frames. The target directory was 22.6 GB against
  24.5 GB. Worth measuring again on a quiet host.
- `split-debuginfo`: no incremental gain.
- Today's settings were built cold only once, so the noise of a cold build is
  not known. The noise of an incremental build is about 2 s within one run.

## The ten slowest units, today's settings

Cold, in seconds: `tui` lib test 250.7, `extensions` lib test 95.8, `loop` lib
test 71.9, `hub` lib test 58.1, `fiber` bin test 57.0, `tools` lib test 43.9,
`cli` lib test 40.7, `tui` 36.6, `tui` (a second build of it) 36.3, `mcp` lib
test 30.7.

Incremental, in seconds: `loop` lib test 8.0, `fiber` bin test 7.3, `fiber`
bin 3.6, `screens` test 3.2, `hub_daemon` test 3.0, `loop` 2.9, `commands`
test 2.7, `extension_host` test 2.7, `providers` test 2.4, `session_turns`
test 2.3.

## Dependencies

- Unused: `doors` in `bench` and `similar` in `tui` are declared and named
  nowhere in the crate. Both crates are built for others, so removing the lines
  saves no build time. Not removed.
- Features: `proptest`'s defaults (`fork`, `timeout`) and `ratatui`'s
  defaults (the calendar widget, which brings `time`) add a few seconds of
  compile time out of 2116. Not tried as a build: below the noise.
- Duplicate versions (`syn` 2 and 3, `rand`, `getrandom`, `hashbrown`,
  `miniz_oxide`, `weezl`, `quick-error`): each comes from a third-party
  crate's own requirement, so no setting here removes one. The older `syn`
  costs about 2 s per build of it.

## Not tried

- Optimised dependencies (`opt-level` for `"*"`): the run did not get a build
  slot in time.
- A second cold build of today's settings.
- The whole test suite's run time under each linker.

## mold checks

With `-Clinker-features=-lld -Clink-arg=-fuse-ld=mold`, the binaries name mold
2.42.0, the 4209 tests of `loop` and `log` pass, and a backtrace in `loop`
keeps file and line.

## Turning mold on

For test and lint builds on a Linux x86_64 machine that has mold:

```
CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS="-Clinker-features=-lld -Clink-arg=-fuse-ld=mold"
```

It does not reach the musl release build. It does not go in
`.cargo/config.toml`, which would break a machine without mold.

Yard's build hosts set it: `check_env` under `[repos."aakshintala/fiber"]` in
Yard's `yard.toml`, for every build in a slot. GitHub does not set it.

- Every build that shares a target directory or cache must set the same value.
  Cargo rebuilds everything, dependencies included, when the flags change.
- On GitHub that means installing mold and setting the value in every Linux
  x86_64 job that restores the `ci-line-tables` cache, in `ci.yml` and also in
  `release.yml`, `loaded-runs.yml` and `build-timings.yml`.
- GitHub's runners have 4 CPUs and Ubuntu's older mold. Neither was measured,
  and installing mold costs each job some time, so a gain there is not shown.

## macOS follow-up

On 27 December 2026, on one shared Apple Silicon Mac with Rust 1.99.1,
`cargo test --workspace --no-run --timings` built the test targets from an
empty target, then after a one-line comment in `crates/loop/src/lib.rs`.
Each setting was varied alone, with a linker wrapper around `cc`. Compile is
the sum of Cargo timing unit durations, including linking; link is the sum of
wrapper times, measured to whole seconds, and is not wall time. The first
incremental link measurements are shown. Other work ran on the host.

| Setting | Cold wall / compile s | Incremental wall / compile / link s | Repeat cold wall s | Repeat incremental wall s | Kept |
|---|---:|---:|---:|---|---|
| Default Apple linker, unpacked debug info | 192.90 / 1713.2 | 16.64 / 139.1 / 33 | 182.99, 193.64 | 14.75–16.30 | yes |
| Apple classic linker | 192.48 / 1689.5 | 15.10 / 136.4 / 28 | 186.92 | 15.89–16.21 | no |
| `split-debuginfo = "off"` | 180.34 / 1578.9 | 14.35 / 129.4 / 37 | 176.88 | 14.01–15.65 | no |
| `split-debuginfo = "packed"` | 208.25 / 1887.6 | 26.82 / 226.6 / 34 | not repeated | not repeated | no |
| `split-debuginfo = "unpacked"` | 185.91 / 1630.9 | 15.10 / 137.7 / 39 | not repeated | not repeated | already default |
| Mach-O LLD supplied by Rust | failed to link | not measured | not measured | not measured | no |

The Rust-supplied LLD failed with undefined symbols when passed by full path;
`-fuse-ld=lld` was not accepted by the installed clang. A compatible `ld64.lld`
is worth trying if available; nothing was installed. The Linux ticket changed
no settings, so there are no changed settings to toggle here. Its mold result
was Linux-only (26.1 s versus 21.9 s incremental); mold was not available as a
macOS linker.

A second cold default run and the incremental repetitions show enough variation
that neither classic nor `off` establishes an incremental win. The `off` cold
build was faster in both samples, but the default's two repeat cold results
already differ by 10.65 s; a gain beyond noise is not established. The default,
classic, and `off` builds each passed all 2,368 loop library tests under
`cargo nextest run -p loop --lib --test-threads 4`; test execution was 30.655,
31.437, and 29.465 s respectively. Earlier `cargo test -p loop --lib` runs
failed 7–9 tests per setting, including default; those concurrent test runs
are not treated as a successful correctness check or a comparable test-time
measurement. Packed and unpacked did not receive a successful separate test
run. Release settings and the shipped build are unchanged.
