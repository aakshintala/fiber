# Trial: does moving code out of `main` make builds faster?

Ticket t-2650, measured on 2026-12-27 and 2026-12-28. The design this tests is
[`docs/main-split.md`](../../docs/main-split.md), step 2.

**Result: the bar is not met.** After a one-line source edit in the moved code
the median test build went from 7.27 s to 14.34 s, 97% slower. The bar was 20%
faster. Recommendation: stop, and do not do steps 2 to 7 for build speed.

| Case (one-line edit, or none) | Base median s | Trial median s | Trial against base |
| --- | ---: | ---: | --- |
| Source in the moved code | 7.27 | 14.34 | 97% slower |
| Unit test in the moved code | 5.94 | 2.85 | 52% faster |
| Source elsewhere in `crates/main/src` | 6.95 | 6.25 | 10% faster |
| Clean test build | 667.16 | 767.36 | 15% slower, within the noise |

The bar: the median test build after an edit in the moved code is at least 20%
faster, and the clean one no more than 5% slower. The source edit fails the
first. The clean medians fail the second, but the three clean pairs were -2%,
+23% and -18%, so this trial cannot show a clean-build difference either way.

## Why a source edit got slower

On base, the edit rebuilds 2 units: `fiber` and its unit-test program. On the
trial it rebuilds 24: the new package, `fiber`, `fiber-keeper`, their test
programs, an example, and all 16 test programs under `crates/main/tests/`.
Cargo rebuilds a package's integration tests when a library it depends on
changes. Code inside the `fiber` binary is not a library, so an edit there does
not rebuild them. Every step that moves code into a library below `main` has
this effect.

## Method

- One Linux x86_64 host, 28 logical CPUs, 30 GiB, each build inside a yard
  build slot, with other lanes' builds running beside it.
- Cargo 1.99.1, cargo-nextest 0.9.152, `mold`, 4 build jobs, incremental on, no
  compiler wrapper.
- Base: `9a5aafea1`. Trial: the same commit plus the move. Each had its own
  target directory, kept between measurements.
- Command, the same for both: `cargo nextest run --no-run --workspace
  --cargo-quiet --timings`, timed from start to exit.
- Three pairs per case. Base ran first in rounds 1 and 3, trial first in
  round 2. Clean builds followed `cargo clean`.
- Edits changed a string literal: in `tui_extensions.rs`, in
  `tui_extensions_tests.rs`, and in `session_command.rs` for "elsewhere".
- The moved tests passed on the trial before timing:
  `cargo nextest run -p terminal-extensions` (126 passed) and
  `cargo nextest run -p main --test extension_host -E 'test(tui_extensions::)'`
  (20 passed).

## Every timing

Seconds, with the host's one-minute load average when the build started.

| Case | Round | Base s (load) | Trial s (load) |
| --- | ---: | ---: | ---: |
| Moved source | 1 | 7.59 (21.60) | 14.34 (21.63) |
| Moved source | 2 | 6.89 (15.13) | 13.61 (15.09) |
| Moved source | 3 | 7.27 (14.88) | 16.58 (18.25) |
| Moved unit test | 1 | 5.61 (23.20) | 1.90 (21.33) |
| Moved unit test | 2 | 5.94 (14.34) | 2.87 (14.72) |
| Moved unit test | 3 | 8.10 (24.18) | 2.85 (23.37) |
| Elsewhere | 1 | 5.33 (21.33) | 4.40 (20.75) |
| Elsewhere | 2 | 6.95 (14.12) | 6.25 (14.39) |
| Elsewhere | 3 | 7.20 (22.70) | 6.42 (22.06) |
| Clean | 1 | 785.21 (21.10) | 767.36 (11.45) |
| Clean | 2 | 667.16 (23.33) | 822.96 (8.48) |
| Clean | 3 | 653.24 (11.50) | 533.67 (17.22) |

Not counted: the first build of the base target directory (828.30 s, load
19.32, a clean build outside a pair), the trial's matching no-op (1.26 s), and
one base source-edit build (6.33 s, load 16.72) whose trial half did not run
because the edit script matched the wrong line.

The clean builds of one pair ran up to two hours apart while waiting for build
slots, under different loads. The background job driving the measurements was
stopped once at its two-hour limit; the remaining builds were then started in
shorter jobs.

## What the move needed beyond moving files

The move itself is `tui_extensions.rs`, `tui_vm_thread.rs`, `tui_vm_thread/` and
their two test files. No test body changed. Also needed:

- `crates/terminal-extensions/Cargo.toml`, with dependencies `config`,
  `contract`, `extensions`, `serde_json`, `support`, `tui` and the fakes for
  tests.
- A `lib.rs` declaring the two modules and re-exporting `Loader`.
- `Loader` and `Loader::new` made public, each with a doc comment (the
  `missing_docs` lint fails the build without one).
- In `main.rs`, two `mod` lines removed and one path changed.
- The workspace member, `main`'s dependency, a release `opt-level = "s"`
  override and the `Cargo.lock` entry.

Merging it would also need what the trial did not do: a row in the
architecture's call rules and in `xtask`'s `crate-edges` rule, and
`terminal-extensions` in the `tui-isolation` allow-list and `docs/ci.md`. Lint
did not run on the trial. The trial is the local branch
`trial/t-2650-terminal-extensions`; it is not merged.

## Rebuilding `main`'s test programs after an edit elsewhere

Base tree only, after a one-line edit in `crates/tui/src/attention.rs`, the same
command three times.

| Run | (a) Build total s | (b) 16 test programs, summed s | (b) Time only they were compiling s |
| ---: | ---: | ---: | ---: |
| 1 | 23.54 | 19.95 | 0.0 |
| 2 | 23.72 | 18.54 | 0.0 |
| 3 | 22.52 | 18.58 | 0.0 |

(a) is the command's elapsed time. (b) comes from the timings report: the
durations of the units for the 16 test programs under `crates/main/tests/`, and
the time covered by them and by no other unit. The `tui` unit-test program took
about 22 s and overlapped all of them, so on this host, with 4 jobs, moving them
could have saved no elapsed time on this edit. This says nothing about an edit
in a package whose own tests compile faster, or about a host with fewer free
CPUs.

## Replay of the design's step 8b

Run from the repository root with `python3 -I`. It reads local git only and
prints `340 43 added min 77.42... pilot min 296.77... total s/merge 66.03...`.
It assumes today's crates stand in for the packages not yet split out, and that
any change to `crates/main/src` runs everything.

```python
import csv, io, re, subprocess, tomllib
from collections import Counter
def git(*a): return subprocess.check_output(["git",*a],text=True)
head="1cf468573f125cc77de796f8d711fb06ca140412"; data="3408ae79503a6649292d8d613fa1281f9c01ee3d"
areas="commands delegation extension_host hub_daemon providers screen_looks screens session_turns tool_calls".split()
w=Counter()
for r in csv.DictReader(io.StringIO(git("show",data+":test-seconds.csv"))):
    b=r["binary"]
    if b=="main" or b.startswith("main::"): w[b.split("::",1)[-1]]+=float(r["mean_seconds"])
A={"bin/fiber","bin/fiber-keeper","timings","reviewer_disabled","loop_job_cancel","state_permissions"}
deps={}
for p in git("ls-tree","--name-only",head,"crates/").split():
    m=tomllib.loads(git("show",f"{head}:{p}/Cargo.toml"))
    deps[p[7:]]={v["path"].split("/")[-1] for v in m.get("dependencies",{}).values() if isinstance(v,dict) and "path" in v}
def closure(s):
    s=set(s); todo=list(s)
    while todo:
        for d in deps.get(todo.pop(),()):
            if d not in s: s.add(d); todo.append(d)
    return s
core={"contract","support","config","log","loop","main"}
T={"tui","picture","doors"}; M={"provider","routing","@providers"}
S={"extensions","mcp","tools","jobs","worktree","@extensions"}; C={"cli","hub"}
ALL=T|M|S|C
fam={"commands":ALL,"delegation":M|S|{"doors","hub","cli"},"extension_host":ALL,
 "hub_daemon":{"hub","doors","cli","tui"}|M|S,"providers":ALL,"screens":ALL,"screen_looks":ALL,
 "session_turns":S|M|{"hub","doors","cli","tui"},"tool_calls":ALL,"hub_service.rs":{"cli","hub","doors","support","main"}}
# Core production changes select every area; other rows add their packages' dependencies.
reach={}
for a,f in fam.items():
    reach[a]=closure({x for x in f if not x.startswith("@")})|{x for x in f if x.startswith("@")}
weight=lambda a:w[a[:-3] if a.endswith(".rs") else a]
total=sum(w.values()); always=sum(w[a] for a in A)
ordinary=[a for a in fam]
shas=[l.split(" ",1)[0] for l in git("log","--first-parent","--format=%H %s","--since=2026-12-13T00:00:00Z",head).splitlines() if re.search(r"\(#\d+\)$",l)]
def classify(paths):
    changed=set(); own=set()
    for p in paths:
        if p.endswith(".md") or p.startswith(("docs/","research/")): continue
        m=re.match(r"crates/main/tests/([^/]+)",p)
        if m:
            if m[1] in fam: own.add(m[1]); continue
            return None
        m=re.match(r"crates/([^/]+)/(src|tests)/",p)
        if m and m[1]!="main" and m[1] in deps:
            if m[2]=="src": changed.add(m[1])
            continue
        m=re.match(r"(providers|extensions)/",p)
        if m: changed.add("@"+m[1]); continue
        return None
    return changed,own
added=0; n=0; base18=0
for s in shas:
    paths=git("diff-tree","--no-commit-id","--name-only","-r",s+"^",s).splitlines()
    c=classify(paths)
    if c is None: continue
    changed,own=c
    if not changed:
        if own and own<=set(areas): base18+=total-always-sum(w[a] for a in own)
        continue
    # main is selected only when a changed input reaches it
    if not any(x.startswith("@") or x in closure({"main"}) for x in changed): continue
    if changed&core: continue
    sel=set(own)|{a for a in fam if changed&reach[a]}
    rest=total-always-sum(weight(a) for a in fam)
    saved=sum(weight(a) for a in fam if a not in sel)
    if saved>0: added+=saved; n+=1
print(len(shas),n,"added min",added/60,"pilot min",base18/60,"total s/merge",(added+base18)/len(shas))
```
