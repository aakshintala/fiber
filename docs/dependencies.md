# Dependencies

Which crates Fiber depends on, which parts it writes itself, and what a crate
must pass to be admitted. This is what is true now, not a plan. It is settled
by
[Dependency policy: which crates, and what we write ourselves](https://github.com/aakshintala/fiber/issues/65);
that ticket's resolution holds the rationale and the rejected alternatives.

The crates are `docs/architecture.md`. Threads rather than an async runtime is
[ADR 0004](adr/0004-blocking-threads-no-async-runtime.md). Which CI jobs run
where is `docs/ci.md`. What Fiber
promises about memory is
`docs/performance.md`.

## Admitting a crate

Every direct dependency of every Fiber crate that comes from outside the
workspace is listed in the tables on this page, with what Fiber uses it for.
CI fails when a `Cargo.toml` names such a crate and it is not listed. Adding
one therefore means editing this page in the same pull request. Which
workspace crates may depend on which is set by `docs/architecture.md`, "The
call rules".

A crate is admitted when:

- its memory cost and the crates it adds are measured and recorded here (see
  "Measuring memory")
- it does not need an async runtime, which ADR 0004 rules out; rmcp, reqwest
  and sqlx fail on this alone
- its licence is on the allowed list and it has no open advisory (see "Supply
  chain")
- something Fiber has decided to build uses it
- it is maintained: an advisory marking it unmaintained is the test, so
  cargo-deny checks this with the rest
- the pull request that adds it says what Fiber would otherwise have to write

Fiber writes a thing itself when it is a small, fully specified format that
Fiber owns end to end, such as server-sent events or JSON-RPC. It also writes
one when the only crates for it fail the rules above.

The `tui` crate prefers an existing crate to writing its own. Its crates meet
every rule above, and their memory is measured and recorded, but memory is not
a reason to refuse one: the terminal is its own process
(`docs/architecture.md`), so nothing it admits reaches a session's memory.
The terminal's own budgets in `docs/performance.md` still bind. No
other Fiber crate depends on a crate admitted only for `tui`, and CI checks
each crate's dependency tree for it.

Crates used only by the image child (`docs/invocation.md`, "Processes") meet
every rule above, and their memory is measured and recorded, but memory is not
a reason to refuse one: the session never runs image code, so nothing they
admit reaches a session's memory.

Transitive crates are not listed. Each one's memory is counted in the direct
crate that pulls it in, and cargo-deny checks its licence and advisories.

`unsafe` Rust in a dependency is not counted or gated. The runtime table
records which crates carry C or assembly, because a crash there ends the
whole process, which
[ADR 0009](adr/0009-each-session-is-one-process.md) accepts. Rules for
Fiber's own `unsafe` code are `docs/code-quality.md`.

Binary size is recorded, not gated per crate. CI fails a stripped release
`fiber` binary of 30 MiB (31,457,280 bytes) or more, or a `fiber-keeper`
binary of 3,622,720 bytes or more. That cap is twice its measured size
(`docs/performance.md`); `scripts/release-size` checks both caps. Each cap is
a point to weigh, not a refusal: a change that would cross either cap, a crate
or Fiber's own code, is admitted when what it buys is worth its size, and the
pull request raises the relevant cap and says why. The change's binary size is
the evidence for that call.
Runtime memory is the hard limit: a crate that would take a process over a
budget in `docs/performance.md` is refused. Compile time is not a criterion: CI caches built
dependencies. On macOS arm64, serde, ureq, ratatui, rusqlite and mlua build from clean in 8
seconds, and adding ten candidates, syntect among them, takes it to 16.

## Measuring memory

`research/dependency-rss` measures each crate alone. A small program runs a
fixed workload shaped like Fiber's use of the crate, such as one HTTPS request
through the OS trust store for ureq, or raw mode on a pseudo-terminal for
crossterm. `run.sh` builds one binary per crate and reports the median of 5
runs, minus a program that does nothing. It also builds every runtime crate
together.

- Linux reports peak RSS. It counts the pages of the binary's own code that
  ran. That is why rusqlite, whose SQLite code is 1.7 MiB, costs about 2 MiB
  on Linux.
- macOS reports peak memory footprint, the figure Activity Monitor shows.
  macOS RSS also counts system framework pages shared with every other
  process. A crate that links `Security.framework` shows about 4.5 MiB of RSS
  before it runs a line of code, and about 0.6 MiB of footprint.

Each figure is the crate standalone. Crates that share dependencies cost less
together than the sum of their rows, so the table also has a row with all
runtime crates linked into one binary. Its workloads run one after another,
so that row is the peak of the busiest one on top of everything linked, not
the cost of all of them holding memory at once. The image child's crates are
not in that together binary: the session never runs image code.

Run the probe from a session with
`gh workflow run dependency-probe.yml --ref <branch>`, then
`gh run watch` and `gh run download <run-id>`. The workflow
(`.github/workflows/dependency-probe.yml`) runs `run.sh` on `ubuntu-24.04`,
`ubuntu-24.04-arm` and `macos-26` (macOS arm64), and uploads each table as the
artifact `dependency-rss-<runner>`. A runner's figures differ from run to
run by the noise floor below. The workflow's one input, `probe`, is a choice:
`dependency-rss` (the default) or `session-search`, which runs
`research/session-search/run.sh`, the timings of the session search scan, with
`-f probe=session-search`. It uploads `session-search-<runner>`; only the Linux
runners report cold-cache rows.

A new crate gets a workload in the probe and a row here, measured on Linux
x86_64, Linux arm64 and macOS arm64. A crate already in the tree through another
crate, with the same features, that becomes a direct dependency adds no code:
its row carries the figures it already has, or says "no change, already in
the tree through <crate>", in place of a new measurement. A crate is measured again when its major
version changes, or when a change to its features could plausibly move a
session's memory by 200 KiB or more, the noise floor below. A new dependency
in `Cargo.lock`, a subsystem or embedded data are reasons to measure; a
feature that exposes a few more functions over code already compiled in is
not. When the PR does not measure, it says in one line why the change is
under that floor, and the row stands. What a running session holds, broken down by Fiber's own
crates, belongs to the memory budget (`docs/performance.md`).

Dev-dependencies are compiled only into tests and jigs (`docs/testing.md`,
"Jigs"). They never reach the shipped binary, so they have no memory row.

## Runtime dependencies

Measured on September 25, 2026 with rustc 1.98.1. Linux is GitHub's
`ubuntu-24.04` and `ubuntu-24.04-arm` runners, and macOS is GitHub's macOS arm64 runner (`macos-26`), measured on
October 8, 2026 with rustc 1.99.0.
Memory is in KiB over a program that does nothing. Differences under 200 KiB
are run-to-run noise and show as ~0. Crates is the number of crates in the
crate's own tree. Binary is the stripped Linux x86_64 release binary with
only that crate, in KiB; the empty program is 323 KiB.

| Crate | Used for | Linux x86_64 | Linux arm64 | macOS arm64 | Crates | Binary |
|---|---|---:|---:|---:|---:|---:|
| serde, serde_json | the log, the event stream, every wire format | ~0 | ~0 | ~0 | 11 | 418 |
| ureq, rustls-platform-verifier, rustls-native-certs | HTTP over TLS, trusting the OS certificate store and, on Linux, telling an empty system store from a full one | 3,356 | 3,076 | 2,048 | 31 | 2,545 |
| rustls, webpki-roots | the hub client's TLS; no change, already in the tree through ureq, with the same features | no change | no change | no change | no change | no change |
| ratatui | drawing the terminal UI | 1,084 | 1,344 | 1,376 | 41 | 469 |
| crossterm | terminal input, raw mode and output | ~0 | 256 | ~0 | 28 | 443 |
| mlua | the extension runtime, Lua 5.4 vendored | 912 | 704 | ~0 | 23 | 785 |
| tree-sitter, tree-sitter-bash | the shell tool's command recogniser: it parses a command and allows only listed node kinds, so anything else fails closed to `executes` | 1,324 | 1,412 | ~0 | 10 | 1,746 |
| clap | the command line | 452 | 448 | ~0 | 17 | 782 |
| clap_complete | the dynamic shell completion registered by `fiber completion`; Fiber pins `=4.6.11` and enables `unstable-dynamic` (`docs/invocation.md`, "Commands and flags") | 1,064 | 1,080 | 1,248 | 20 | 968 |
| thiserror | error types in library crates | ~0 | ~0 | ~0 | 6 | 325 |
| signal-hook | SIGTERM, SIGINT and SIGHUP | ~0 | ~0 | ~0 | 4 | 352 |
| ring | SHA-256, for PKCE, extension binary checksums, the content hash a repository's approvals pin, and an MCP tool's cut-short name; HMAC-SHA256, for `host.hmac_sha256`; credential fingerprints in the fake provider server; the hub's websocket handshake (SHA-1) and device-token hashes; the hub client's websocket handshake (SHA-1); secure random pairing codes and device tokens | ~0 | ~0 | ~0 | 8 | 341 |
| base64 | PKCE, attachments sent to providers, images a client pastes, the terminal's copy through OSC 52 (`docs/tui.md`, "Selection and copy"), the files the hub's `read_file` answers with, the hub client's websocket key, a proxy's credentials, and shell output on the keeper's control connection (`docs/tools.md`, "The keeper") | ~0 | ~0 | ~0 | 1 | 328 |
| rustix | the shell tool's pseudo-terminal, new session and process group, and reading a key without echo; `host.exec`'s process groups; signalling MCP servers; killing a credential command at its timeout, or on shutdown; signalling a Fiber delegate's process group; the terminal's clipboard read: its process group, its pipe's poll and waiting for its exit; and the test fakes' process and process-group probes; and the process-group guard and the stoppable read's poll in `support`; doctor's non-blocking credential open and descriptor check; the hub client's non-blocking connect and handshake poll in `doors` and `session_list`'s and `session_message`'s non-blocking connects to session sockets; the hub sessions-stop bounded socket, flag, address, connect, error and poll calls; the loop's no-follow, non-blocking output-file open and descriptor check; and `log`'s identity-safe session-directory removal; held-root repository file opens through no-follow `openat` walks; and the sandbox's descriptor-relative protected-path snapshot and restore | ~0 | ~0 | ~0 | 4 | 330 |
| libc | macOS: the peak physical footprint for a `resources` line (`docs/state.md`, "What each part holds"); the socket peer process id and the `proc_pidinfo(PROC_PIDT_SHORTBSDINFO)` parent/effective-uid and `sysctl KERN_PROCARGS2` argv queries behind `support::peer` (`docs/permissions.md`, "Sessions on the sockets"); and the process-group leader's start time via `sysctl KERN_PROC_PID` in `support::group`. Linux: raw `write` for the shell tool's pre-exec errors, the `EPERM`, `EINVAL` and `EIO` errno values, and syscall numbers for its seccomp filter (`docs/sandbox.md`, "On Linux") | n/a | n/a | ~0 | 2 | n/a |
| ignore, grep-searcher, grep-regex, grep-matcher | the search behind the shell's `grep` and `find` (`docs/tools.md`, "Search"), `session_search`'s scan (`docs/tools.md`, "Searching past sessions"), and the terminal's `@` path search (`docs/tui.md`, "Rules") | 2,656 | 2,480 | 1,904 | 25 | 2,886 |
| similar | an edit's diff in `details` (`docs/tools.md`, "edit"), the lines a `write` added and removed (`docs/tools.md`, "write"), an instruction file's diff (`docs/system-prompt.md`, "When something changes"), a repository's changed code against its approved copy (`docs/extensions.md`, "Code a repository ships"), and the terminal's diff of the reviewer notes before they are saved (`docs/tui.md`, "Rules") | ~0 | 380 | ~0 | 1 | 389 |
| html5ever | `web_fetch`'s tokenizer, without its tree builder | 808 | 960 | 480 | 19 | 1,058 |
| encoding_rs | `web_fetch`'s decoding by the declared character set | 224 | 332 | 272 | 5 | 490 |
| pulldown-cmark | the terminal's markdown in replies (`docs/tui.md`, "Look") | 428 | 384 | ~0 | 4 | 724 |
| flate2 | decompressing the release's docs and extensions archives (`docs/releasing.md`, "Installing"), the test fakes' release archives, and `web_fetch`'s gzip and deflate response bodies | 560 | 640 | 592 | 6 | 403 |
| jiff | the terminal's local time of day under a prompt bubble and on steering (`docs/tui.md`, "Turns"), a standing rule's `added` time in `/rules`, and the date in a session's opening message (`docs/system-prompt.md`), with daylight saving and `TZ`, which `std` lacks | 536 | 640 | 384 | 2 | 692 |
| qrcode | the terminal QR code for `hub pair`; default features off | 160 | 256 | 336 | 1 | 360 |
| landlock | the shell tool's Linux Landlock policy: read/write grants at spawn, ABI floor 2 | 152 | 128 | n/a | 10 | 391 |
| seccompiler | the shell tool's Linux seccomp filter denying sockets and `io_uring_setup` | 160 | 116 | n/a | 2 | 399 |
| all of the above together | | 9,072 | 8,124 | 5,249 | 157 | 8,346 |
| image, fast_image_resize | the image child; png, jpeg, gif and webp only (`docs/model-routing.md`, "Image limits") | 68,076 | 67,604 | 67,825 | 32 | 5,234 |
| lopdf | the image child: counting a PDF's pages and cutting a page range (`docs/tools.md`, "read") | 908 | 704 | 336 | 66 | 1,320 |
| dhat | heap profiles behind the opt-in `dhat-heap` build; never in a shipped build | not measured | not measured | not measured | not measured | not measured |

Notes:

- qrcode 0.14 has its default features off, so it adds no transitive crates.
  Fiber uses its QR encoder and `Dense1x2` terminal renderer rather than
  writing a QR encoder with Reed-Solomon correction, masks and version selection
  (about 700 lines). The qrcode and together rows were measured in
  [probe run 38194637421](https://github.com/aakshintala/fiber/actions/runs/38194637421).

- ureq's figure is one live HTTPS request to example.com, through the OS
  trust store and the custom connector that keeps the socket for
  cancellation (`docs/architecture.md`, "Cancellation"). ring, which rustls
  uses for cryptography, carries C and assembly. aws-lc-rs, the alternative
  provider, adds 6 crates and 663 KiB for nothing Fiber needs.
- rustls-native-certs: no change, already in the tree through rustls-platform-verifier on Linux, with the same (no) features.
- rustls, webpki-roots, base64 and ring in `net`: no change, already in the tree through ureq (ring through rustls), with the same features.
- mlua carries Lua's C source.
- ratatui's figure is its two 200 by 50 screen buffers. Any full-screen
  terminal UI holds a screen model of that size.
- thiserror, ring, rustix and libc are already in the tree through other
  crates (rustls, crossterm and mlua), so listing them directly adds no
  crate. `libc` is direct on macOS for `resources` and `support::peer`, and
  on Linux for the shell sandbox's pre-exec error reporting and seccomp
  filter. Linux's `resources` reader uses `/proc/self/status` plus `/proc/self/io` instead.
- Random ids come from the standard library's `RandomState`, which the
  operating system seeds, so no crate mints them. Secret random values, the PKCE verifier, pairing codes and device tokens,
  come from ring.
- serde_json's `preserve_order` feature is never enabled
  (`docs/prompt-cache.md`).
- The search row is ripgrep's walker (`ignore`), its search loop
  (`grep-searcher`), its regex adapter (`grep-regex`, which brings
  `regex`) and the matcher trait that gives each match's span for `-o`
  (`grep-matcher`, already in the tree through the other two), measured together walking the probe's own tree and searching every
  file. Alone, `regex` measured 1,780 KiB and `ignore` 1,392 KiB on Linux
  x86_64; about 440 KiB of `regex`'s binary is Unicode tables. The search and
  similar rows were measured on September 26, 2026.
- The html5ever and encoding_rs rows were measured on macOS on
  October 5, 2026, and on Linux on October 6, 2026.
- html5ever's figure is a generated 64 KiB page through the tokenizer alone,
  counting tokens in the sink, as the converter does without a tree.
- encoding_rs's figure is decoding a 64 KiB windows-1252 page by its declared
  character set.
- pulldown-cmark's figure is parsing a 2 KiB reply of headings, emphasis,
  lists and code blocks.
- flate2 is already in the tree through `png`, with the same `rust_backend`
  (`miniz_oxide`, pure Rust), so listing it directly adds no crate. `tui`
  lists it directly for the compressed `ContextFold` result store, and `tools`
  lists it directly for `web_fetch`'s gzip and deflate response decoding. No
  other backend is enabled. Its figure is gzipping a 4 MiB ustar-like stream in
  process, a block at a time, then streaming it from memory through the
  decoder; the compressing side is the fixtures', not Fiber's. It was measured
  on macOS on October 7, 2026, with rustc 1.99.0, where its stripped binary is
  397 KiB against the empty program's 315 KiB. The together row was measured
  before flate2 was listed.
- The clap_complete figures are the static-generation workload with
  `unstable-dynamic` enabled: it generates the bash, zsh and fish scripts
  for a command shaped like the clap row's. It includes clap: on macOS it is
  1,168 KiB over the clap row from the same run, and its binary 179 KiB
  larger. The workload never runs the dynamic engine: only
  `fiber completion` generates a script, and only a Tab request runs the
  engine, so a session never executes this code and the figure is the linked
  cost. The clap_complete and together rows were measured in
  [probe run 43608603531](https://github.com/aakshintala/fiber/actions/runs/43608603531)
  ([Linux x86_64](https://github.com/aakshintala/fiber/actions/runs/43608603531/artifacts/14119488730),
  [Linux arm64](https://github.com/aakshintala/fiber/actions/runs/43608603531/artifacts/14118579081),
  [macOS arm64](https://github.com/aakshintala/fiber/actions/runs/43608603531/artifacts/14119735751)),
  rustc 1.99.1. The together row was re-measured in the same run with the
  feature on, so its other crates' figures moved with the run.
- jiff is built with default features off and only `std`, `tz-system` and `tzdb-zoneinfo`: it reads `/etc/localtime`, `TZ` and the system's zoneinfo database, and bundles no database. `time`, already in the tree through ratatui-widgets, is not used: its local-offset lookup does not work in a multithreaded process. jiff's figure is reading the system zone and formatting 1,000 times of day. The jiff and together rows were measured on October 8, 2026, on the runners above (run 37809842530); the together row was measured again with jiff linked, so its other crates' figures moved with the run.
- landlock's figure is building the ABI-2 ruleset shaped like the shell tool's prepare() and applying it in a re-executed child; seccompiler's is compiling the socket-denying filter shaped like the shell tool's compile step and applying it in a re-executed child. The landlock, seccompiler and together rows were measured in [probe run 40499728352](https://github.com/aakshintala/fiber/actions/runs/40499728352) ([Linux x86_64](https://github.com/aakshintala/fiber/actions/runs/40499728352/artifacts/12732239406), [Linux arm64](https://github.com/aakshintala/fiber/actions/runs/40499728352/artifacts/12733290160), [macOS arm64](https://github.com/aakshintala/fiber/actions/runs/40499728352/artifacts/12732254451)), rustc 1.99.1. On macOS arm64 both rows report they do not build on Darwin arm64, recorded as n/a. The together row was re-measured in the same run with both crates linked on Linux, so its other crates' figures moved with the run.
- `web_fetch` converts a page with html5ever's tokenizer feeding Fiber's own
  single-pass writer (`crates/tools/src/web_fetch/markdown.rs`), not with a
  parser that builds the page's document tree. The smallest maintained crate
  that converts HTML to markdown on its own, htmd 0.5.5, passes `cargo deny`
  with this repository's `deny.toml` but pulls 30 crates (html5ever,
  markup5ever_rcdom, xml5ever, string_cache, phf and their dependencies) and
  builds a DOM of the page. It is the tree that costs: htmd's tree
  (markup5ever_rcdom) is what cost 232 MB. Peak memory footprint on macOS
  arm64, from `/usr/bin/time -l` on a generated page, against the 24 MiB busy
  session budget (`docs/performance.md`):

  | Page | htmd | Fiber's converter |
  |---|---|---|
  | 1 MiB | 24.9 MB | 3.5 MB |
  | 10 MiB (the download cap) | 232.2 MB | 23.0 MB |

  Fiber's converter figures are html5ever's tokenizer feeding the writer,
  with the page held in memory, measured on October 5, 2026.
- lopdf 0.45 is built with default features off, without rayon or chrono. It is a
  pure-Rust parser of about 45 crates in its tree. Its memory is the image child's,
  measured in probe run 37985797833; the session never runs PDF code, so the "all of the
  above together" row does not include it. Its peak over the empty baseline, on
  scanned-document-like PDFs of one full-page raw image per page generated by
  `research/dependency-rss/gen` and cut to a 20-page request, measured in probe runs
  38005429785 (KiB):

  | PDF | pages | Linux x86_64 | Linux arm64 | macOS arm64 |
  |---|---|---|---|---|
  | 52.2 MiB | 100 | 108,120 | 108,040 | 122,593 |
  | 62.6 MiB | 120 | 129,684 | 129,680 | 144,897 |
  | 100.0 MiB, the cap | 191 | 206,744 | 206,776 | 222,577 |
  | 3.5 MiB, 200 small objects a page in compressed object streams | 100 | 71,668 | 71,700 | 80,513 |

  For raw image streams the peak is about 2.1 times the file size: 206,744 KiB
  on Linux x86_64 and 222,577 KiB on macOS arm64 for the 100.0 MiB fixture
  above. The cap (`docs/tools.md`, "read") is a file-size limit, not a memory
  bound. A PDF of many small objects peaks by object count, not file size:
  71,668 KiB for 3.5 MiB. No real scanned PDF was available to the probe, so
  the fixtures are generated; lopdf keeps image streams undecoded, so their
  content does not change the peak.
  Object and cross-reference streams, the only streams decoded while loading,
  are each capped at 64 MiB of decompressed output, separate from the file cap.
- The image row is `image` 0.25 with default features off and only the png,
  jpeg, gif and webp codecs, plus `fast_image_resize` 6 with its `image`
  feature, Lanczos3. It is pure Rust and passes cargo-deny. Memory is the
  image child's, measured on September 29, 2026
  (`research/image-limits/README.md`); the session never runs image code, so
  the "all of the above together" row does not include it. An 81-megapixel
  PNG, which the 50-megapixel cap refuses, peaks at 308,372 KiB in the probe on Linux x86_64. A header-only read with
  `image` costs 4,184 KiB in the probe, which is why the child and not the session
  reads the header. `image` alone is not used: its own resize builds a
  full-width f32 buffer and doubles memory and time (157,120 KiB against 72,352 KiB
  peak, 201 ms against 107 ms per 12 MP photo, macOS). Separate crates
  (zune-jpeg, png, gif, image-webp, fast_image_resize, jpeg-encoder) are not
  used: jpeg-encoder's licence includes IJG, which is not on the allowed
  list.
- dhat profiles the heap behind the opt-in `dhat-heap` build only; it is
  never in a shipped build, so its figures read "not measured" and it adds
  nothing to the "all of the above together" row.

### Root certificates

Fiber trusts the operating system's certificate store, through
rustls-platform-verifier, so a certificate installed by a company that
inspects TLS works as it does in curl or a browser. On Linux the verifier reads
only the system store. When that store is empty, as in a minimal container
without `ca-certificates`, Fiber falls back to Mozilla's root list, which is
compiled in through ureq. Empty means the platform's certificate loader
returned no certificates. A test runs Fiber against an empty store and checks
it connects through the fallback.

### Proxies

Every HTTP request Fiber makes goes through a proxy when the environment names
one, as curl does: model calls, `host.http`, an extension's prepare step,
`web_fetch` and a remote MCP server. Fiber reads the variables ureq reads, in this order, and uses the
first one set: `ALL_PROXY`, `HTTPS_PROXY`, `HTTP_PROXY`, each in upper or
lower case. `NO_PROXY` (or `no_proxy`) lists the hosts that bypass it, as exact
names, `*.` or `.` suffixes, or `*` for every host. There is no configuration
key: these variables are the platform's, not Fiber's.

The proxy is an HTTP proxy, reached with `CONNECT`, so TLS runs end to end
through it and the certificate rules above still apply. A `socks5://` proxy is
not supported, because ureq's SOCKS support is not compiled in. An
extension's git fetch runs the system `git`, which reads the same variables
itself.

## Programs Fiber runs

Fiber needs no program installed beyond the operating system's own, with three
exceptions:

- The shell tool runs `/bin/bash`, or `sh` where bash does not exist
  (`docs/tools.md`, "Shell").
- Reading a PDF renders its pages with poppler's `pdftoppm`, once, as the PDF
  enters, whatever the session's protocol, so a later model switch has them. It is
  optional: without it, `read` still returns the PDF, the result says the pages could
  not be rendered and names the package, and a protocol that needs the pages gets that
  sentence in their place (`docs/tools.md`, "read").
- Installing, updating or fetching an extension runs the system `git`, so a
  person's SSH keys and credential helpers apply (`docs/extensions.md`,
  "Names"). Without it the command fails with `usage` and says to install git
  (`docs/errors.md`). Creating and removing the git worktrees sessions run in
  runs it too (`docs/architecture.md`).

`grep` and `find` in the shell tool run Fiber's own search, not a system
program (`docs/tools.md`, "Search").

## Waiting on other decisions

These crates are the choice if the named decision needs one. Each is measured
already.

| Crate | Needed if | Linux x86_64 | Linux arm64 | macOS arm64 | Crates | Binary |
|---|---|---:|---:|---:|---:|---:|
| rusqlite, SQLite bundled | Fiber keeps a derived database, such as an index for session search; today listing and searching sessions read the logs (`docs/state.md`, `docs/tools.md` "Searching past sessions") | 2,236 | 1,984 | ~0 | 14 | 2,268 |

rusqlite carries SQLite's C source.

When #3027's Linux sandbox policy landed, the crates are `landlock` and
`seccompiler`, Linux only; no srt, no bubblewrap. The floor is Landlock ABI
2 (Linux 5.19); below it the sandbox reports unavailable and calls are
reviewed. Their rows above, and the re-measured together row, record
[probe run 40499728352](https://github.com/aakshintala/fiber/actions/runs/40499728352)
(October 27, 2026, rustc 1.99.1) on `ubuntu-24.04`, `ubuntu-24.04-arm` and
`macos-26`. On macOS arm64 both crates report they do not build on Darwin
arm64, recorded as n/a.

## Written ourselves

| What | Why not a crate |
|---|---|
| Server-sent events parsing | a line protocol of a few dozen lines |
| AWS event-stream framing and its CRC-32 | a fixed binary prelude, typed headers and two checksums, about 200 lines with a 256-entry CRC table; crc32fast, already in the tree through flate2, would add a direct dependency for that one table |
| MCP's JSON-RPC and both transports | rmcp needs tokio |
| Checking tool arguments against their input schema | see below |
| BM25 for `tool_search` | one scoring formula over a few hundred short documents |
| Comparing extension version tags | a `v1.4.0` tag is three numbers compared in order |
| The OAuth callback listener | one request on a `std::net::TcpListener` |
| Percent-encoding OAuth URLs and parsing the callback query | a fixed format from RFC 3986, a few dozen lines |
| File locking | `std::fs::File::lock`, stable since Rust 1.89 |
| Timestamps | the log's `ts` is milliseconds since the epoch, from `std::time` |
| Syntax highlighting in the terminal | see below |
| The hub's websocket server | RFC 6455's server side for text messages; tungstenite's blocking socket has one owner, and the hub writes to a connection from several threads |
| The hub client's websocket | RFC 6455's client side for text messages; tungstenite's blocking socket has one owner, and the client reads and writes a connection from two threads |
| A `SKILL.md` header's YAML | four keys (`name`, `description`, `argument-hint`, `disable-model-invocation`) in plain, quoted or block scalars, or a flow collection that is checked for syntax and kept as its trimmed source text; a YAML crate parses the whole language to read them |

The hub's websocket server peaks at 2,704 KiB of macOS footprint with no
client and 4,144 KiB with 10 authenticated websocket clients: the hub's
own `resources` at `diagnostics.level` `debug` on SIGTERM, measured on
macOS arm64 on October 11, 2026. Each client holds its reader, serve and
pump threads with small buffers, so further clients scale the same way.

Tool arguments are checked against a subset of JSON Schema: `type`,
`properties`, `required`, `additionalProperties`, `enum`, `items`, `minimum`,
`maximum`, `minLength`, `maxLength`, `minItems`, `maxItems`, `anyOf` and
`$ref`. A `$ref` is followed only within
the same schema, such as `#/$defs/name` or `#/definitions/name`; one that
points elsewhere, or leads back to itself, fails the check with a message
saying so. A built-in tool's schema uses only the
subset, and a test fails if one does not. In an extension's or an MCP
server's schema, a keyword outside the subset is skipped, not failed, so a
server whose schema uses one still works. Checking those schemas is best
effort. The jsonschema
crate covers the whole specification, but it costs 14,808 KiB on Linux x86_64
and brings 79 crates, more than every runtime crate together.

The terminal highlights code blocks with its own lexer
(`crates/tui/src/highlight.rs`): each language's keywords, strings, comments,
numbers, types, constants, function names and operators, from a table per
language. The obvious crate, syntect,
costs 8,704 KiB on Linux x86_64 just to load its syntax definitions. It has 44
crates, and cargo-deny fails it out of the box on two unmaintained crates,
yaml-rust and bincode. arborium 2.18, tree-sitter grammars behind a feature
per language, passes cargo-deny with 33 crates, but the grammars for the 18
languages the terminal highlights add 25,500 KiB to the stripped binary on
macOS arm64, about 9,500 KiB of it SQL's and 5,300 KiB C++'s. Each grammar
costs memory the first time a block in its language is highlighted, and
highlighting more blocks adds almost nothing: on Linux x86_64, one Rust block
adds 7,636 KiB and 100 blocks 7,524 KiB, one SQL block 25,780 KiB, one block
in each of Rust, Python and JavaScript 8,480 KiB, and one in each of the 18
languages 44,252 KiB, against the terminal's idle budget of 20,088 KiB in
`docs/performance.md` (October 13, 2026, `research/shell-parser-cost/`). tree-sitter-highlight with the same grammar
crates compiles the same parse tables.

The lexer's tables are static data, so a reply with no code loads nothing for
it. Through the `draw` jig, a reply with one code block in each of Rust,
Python and JavaScript draws in 1.9 ms and peaks at 1,632 KiB of footprint,
against 1.6 ms and 1,344 KiB for the same reply without the blocks: the whole
process, macOS arm64, October 6, 2026.

tree-sitter-bash parses every command into a syntax tree; the recogniser
accepts only node kinds on its list, and an `ERROR` or `MISSING` node, like
any kind not listed, makes the call declare `executes`, as `docs/tools.md`
requires. Parsing a ten-command set takes about 0.06 ms. brush-parser, the
other full bash parser, costs 420 KiB on Linux x86_64 but brings 68 crates.
Both measured October 13, 2026 (`research/shell-parser-cost/`).

Fiber uses the system allocator, musl's in the release binary. Speed that
allocation costs is won by allocating less, not by another allocator: one
kept several times more memory after work for its speed
(`research/allocator/README.md`), and the memory budgets
(`docs/performance.md`) come first. Another allocator is considered only once
allocating less has reached its limit.

## Tests and development tools

Dev-dependencies are listed here, and CI checks them like any other
dependency.

| Crate or tool | Kind | Used for |
|---|---|---|
| insta | dev-dependency | whole-screen and value snapshots (`docs/testing.md`) |
| vt100 | dev-dependency | rebuilding a terminal screen as a grid: the pseudo-terminal in the binary-level terminal tests, and Crossterm output in `crates/tui`'s screen tests (`docs/testing.md`, "Screens"): 0.16.2 (MIT, test-only; its new transitive crate is `vte`) |
| proptest | dev-dependency | property tests that shrink and replay a failing case by seed |
| cargo-nextest | tool | running tests, one process each |
| cargo-mutants | tool | the mutation check on every pull request |
| cargo-deny | tool | licences, advisories and crate sources |
| actionlint | tool | linting `.github/workflows/*.yml` when a pull request changes one (`docs/ci.md`); CI downloads the pinned release |
| cargo-about | tool | the release's third-party notices file |
| zsh, fish | tool | the completion tests load `fiber completion`'s scripts in each shell (`docs/testing.md`, "Running tests"); bash is on every runner already, and macOS ships zsh. CI installs zsh and fish on Linux and fish on macOS |
| dash, shellcheck | tool | the install-script test runs `install.sh` under `/bin/dash` (macOS ships it; it is Ubuntu's `/bin/sh`); `scripts/check` runs shellcheck on Linux, and CI downloads the pinned 0.11.0 release and checks its SHA-256 instead of relying on the runner image |
| rustls | dev-dependency | the local TLS server the `net` root-certificate tests connect to; already in the tree through ureq |
| xtask | tool | the workspace's own CI helper, `cargo xtask`: selection, the `CI` verdict and the gate's checks (`docs/ci.md`), and `cargo xtask models-dev`, which regenerates the first-party model lists (`docs/model-routing.md`), and `cargo xtask site`, which builds the docs site (`docs/ci.md`, "The user docs site"). It uses serde_json, proc-macro2, pulldown-cmark, skrifa, tiny-skia, grep-matcher and grep-regex; the matcher crates enforce the added-comment lint (`docs/code-quality.md`, "Comments"). `fakes` is used in its tests, and no Fiber crate depends on it |
| curl | tool | `cargo xtask models-dev` fetches models.dev with it; its test reads a `file://` URL. macOS and GitHub's runners ship it |
| proc-macro2 | xtask dependency | tokenising Rust source for the `unsafe` table check (`docs/code-quality.md`, "`unsafe`") |
| pulldown-cmark | xtask dependency | reading Markdown for the docs check and rendering the docs site (`docs/ci.md`, "The docs check" and "The user docs site"); the terminal's use is in the runtime table |
| grep-matcher, grep-regex | xtask dependencies | literal case-insensitive word-boundary matching for `narrating-comments` (`docs/code-quality.md`, "Comments") |
| skrifa | xtask dependency | reading JetBrains Mono's outlines for the logo's mask (`cargo xtask logo-mask`) |
| tiny-skia | xtask dependency | rasterising those outlines into the logo's mask (`cargo xtask logo-mask`) |

## Supply chain

- `Cargo.lock` is committed. Fiber is a binary, and a release must build from
  exactly the versions that were tested.
- cargo-deny runs in CI and checks licences, advisories and that every crate
  comes from crates.io.
- Allowed licences: MIT, Apache-2.0, Apache-2.0 WITH LLVM-exception,
  BSD-2-Clause, BSD-3-Clause, ISC, Zlib, BSL-1.0, Unicode-3.0,
  CDLA-Permissive-2.0, Unlicense, CC0-1.0, MIT-0 and MPL-2.0. Copyleft
  licences that reach beyond the file, such as GPL, LGPL and AGPL, are not
  allowed. A crate offered under several licences passes if one of them is
  on the list.
- Every release ships a notices file with the licence text and copyright
  notice of every crate compiled into the binary. cargo-about generates it
  from `Cargo.lock` with the root `about.toml`, whose accepted list carries
  the same set of licences as `deny.toml`, and CI fails if it cannot. The
  pull-request `scripts/check` run generates the same file, so a licence
  the config rejects fails the pull request, not the release.
- An advisory fails a pull request that changes `Cargo.lock`, the daily
  advisory run and a release (`docs/ci.md`), including one that marks a crate
  unmaintained.
  An exception names the advisory, the path that pulls the crate in and the
  condition for removing the exception.

## Toolchain

Fiber has no separate minimum supported Rust version. It is a binary, not a
library, so the toolchain CI pins is the only version Fiber supports.

Comparisons with other tools, and the owner's usage, behind this area's rules: [research/reference-comparisons/README.md](../research/reference-comparisons/README.md#from-docsdependenciesmd).
